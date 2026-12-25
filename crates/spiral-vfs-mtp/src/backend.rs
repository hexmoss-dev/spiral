mod events;
mod transfer;
mod vfs_ops;

use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use spiral_vfs_fuse::{
    EventSender, ReadHandle, RemoteId, SpoolConfig, SpoolFile, Timestamp, VfsError, VfsResult,
    WriteHandle, validate_entry_name,
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tracing::warn;

use crate::node::{NodeId, assign_storage_names};
use crate::queue::SessionQueue;
use crate::session::{MtpEventSource, MtpObject, MtpStorage};

pub const DEFAULT_TRANSFER_CHUNK_BYTES: u32 = 2 * 1024 * 1024;
const MTP_MAX_NAME_LEN: u32 = 254;
const MAX_ALIAS_HOPS: usize = 16;

struct ReadState {
    original_id: NodeId,
    storage_id: u32,
    handle: Option<u32>,
}

struct WriteState {
    original_id: NodeId,
    storage_id: u32,
    parent_handle: Option<u32>,
    filename: String,
    existing_handle: Option<u32>,
    modified: Option<Timestamp>,
    spool: SpoolFile,
    dirty: bool,
    generation: u64,
    flush_lock: Arc<AsyncMutex<()>>,
}

struct PendingEntry {
    storage_id: u32,
    parent_handle: Option<u32>,
    filename: String,
    size: u64,
    modified: Timestamp,
}

struct FlushSnapshot {
    original_id: NodeId,
    storage_id: u32,
    parent_handle: Option<u32>,
    filename: String,
    existing_handle: Option<u32>,
    size: u64,
    modified: Option<Timestamp>,
    file: File,
    generation: u64,
}

struct BackendState {
    storages: Option<Vec<(String, MtpStorage)>>,
    object_parents: HashMap<u32, (u32, u32)>,
    aliases: HashMap<NodeId, NodeId>,
    next_handle: u64,
    next_pending: u64,
    reads: HashMap<ReadHandle, ReadState>,
    writes: HashMap<WriteHandle, WriteState>,
    pending_entries: HashMap<u64, PendingEntry>,
}

impl BackendState {
    fn new(initial_storages: Option<Vec<MtpStorage>>) -> Self {
        Self {
            storages: initial_storages.map(|items| assign_storage_names(&items)),
            object_parents: HashMap::new(),
            aliases: HashMap::new(),
            next_handle: 1,
            next_pending: 1,
            reads: HashMap::new(),
            writes: HashMap::new(),
            pending_entries: HashMap::new(),
        }
    }

    fn resolve_node(&self, mut node: NodeId) -> NodeId {
        for _ in 0..MAX_ALIAS_HOPS {
            let Some(&mapped) = self.aliases.get(&node) else {
                break;
            };
            if mapped == node {
                break;
            }
            node = mapped;
        }
        node
    }

    fn insert_alias(&mut self, from: NodeId, to: NodeId) {
        if from != to {
            self.aliases.insert(from, to);
        }
    }

    fn alloc_handle(&mut self) -> u64 {
        let id = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1);
        id
    }

    fn alloc_pending(&mut self) -> u64 {
        let id = self.next_pending;
        self.next_pending = self.next_pending.wrapping_add(1);
        id
    }

    fn active_write_mut(&mut self, target: NodeId) -> Option<&mut WriteState> {
        self.writes
            .values_mut()
            .find(|entry| write_matches_node(entry, target))
    }

    fn active_write(&self, target: NodeId) -> Option<&WriteState> {
        self.writes
            .values()
            .find(|entry| write_matches_node(entry, target))
    }

    fn find_pending(
        &self,
        storage_id: u32,
        parent_handle: Option<u32>,
        name: &str,
    ) -> Option<(u64, &PendingEntry)> {
        self.pending_entries
            .iter()
            .find(|(_, entry)| {
                entry.storage_id == storage_id
                    && entry.parent_handle == parent_handle
                    && entry.filename == name
            })
            .map(|(&token, entry)| (token, entry))
    }

    fn prune_storage(&mut self, storage_id: u32) {
        self.storages = None;
        self.object_parents
            .retain(|_, (entry_storage, _)| *entry_storage != storage_id);
        self.aliases.retain(|from, to| {
            !node_on_storage(*from, storage_id) && !node_on_storage(*to, storage_id)
        });
    }

    fn prune_handle(&mut self, storage_id: u32, handle: u32) {
        self.object_parents.remove(&handle);
        let removed = NodeId::Object { storage_id, handle };
        self.aliases
            .retain(|from, to| *from != removed && *to != removed);
    }
}

pub struct MtpBackend {
    queue: SessionQueue,
    state: Arc<Mutex<BackendState>>,
    events: EventSender,
    spool_dir: PathBuf,
    spool_config: SpoolConfig,
    chunk_bytes: u32,
    shutdown: watch::Sender<bool>,
}

impl Drop for MtpBackend {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.queue.shutdown();
    }
}

impl MtpBackend {
    pub fn with_config<E: MtpEventSource>(
        queue: SessionQueue,
        event_source: Option<E>,
        events: EventSender,
        initial_storages: Option<Vec<MtpStorage>>,
        spool_dir: PathBuf,
        spool_config: SpoolConfig,
        chunk_bytes: u32,
    ) -> Self {
        let state = Arc::new(Mutex::new(BackendState::new(initial_storages)));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        if let Some(source) = event_source {
            tokio::spawn(events::event_loop(
                source,
                queue.clone(),
                Arc::clone(&state),
                events.clone(),
                shutdown_rx,
            ));
        }
        Self {
            queue,
            state,
            events,
            spool_dir,
            spool_config,
            chunk_bytes: chunk_bytes.max(1),
            shutdown: shutdown_tx,
        }
    }

    fn lock_state(&self) -> VfsResult<MutexGuard<'_, BackendState>> {
        self.state
            .lock()
            .map_err(|_| VfsError::Io("MTP backend state lock poisoned".to_owned()))
    }

    fn resolve_remote(&self, id: &RemoteId) -> VfsResult<NodeId> {
        let parsed = NodeId::from_remote_id(id)?;
        Ok(self.lock_state()?.resolve_node(parsed))
    }

    async fn load_storages(&self) -> VfsResult<Vec<(String, MtpStorage)>> {
        if let Some(cached) = self.lock_state()?.storages.clone() {
            return Ok(cached);
        }
        let fetched = self.queue.storages().await?;
        let named = assign_storage_names(&fetched);
        self.lock_state()?.storages = Some(named.clone());
        Ok(named)
    }

    async fn storage_by_id(&self, storage_id: u32) -> VfsResult<MtpStorage> {
        let storages = self.load_storages().await?;
        storages
            .into_iter()
            .find_map(|(_, storage)| (storage.id == storage_id).then_some(storage))
            .ok_or(VfsError::NotFound)
    }

    async fn ensure_storage_writable(&self, storage_id: u32) -> VfsResult<()> {
        if !self.storage_by_id(storage_id).await?.is_writable {
            return Err(VfsError::ReadOnly);
        }
        Ok(())
    }

    fn dir_coordinates(&self, id: &RemoteId) -> VfsResult<Option<(u32, Option<u32>)>> {
        match self.resolve_remote(id)? {
            NodeId::Root => Ok(None),
            NodeId::Storage(storage_id) => Ok(Some((storage_id, None))),
            NodeId::Object { storage_id, handle } => Ok(Some((storage_id, Some(handle)))),
            NodeId::Pending(_) => Err(VfsError::NotDirectory),
        }
    }

    fn writable_dir_coordinates(&self, id: &RemoteId) -> VfsResult<(u32, Option<u32>)> {
        self.dir_coordinates(id)?.ok_or(VfsError::ReadOnly)
    }

    async fn list_valid_objects(
        &self,
        storage_id: u32,
        parent_handle: Option<u32>,
    ) -> VfsResult<Vec<MtpObject>> {
        let objects = self.queue.list_objects(storage_id, parent_handle).await?;
        let mut state = self.lock_state()?;
        let mut valid = Vec::with_capacity(objects.len());
        for object in objects {
            if validate_entry_name(&object.filename).is_err() {
                warn!(
                    storage_id,
                    handle = object.handle,
                    name = ?object.filename,
                    "dropped MTP entry with invalid directory name"
                );
                continue;
            }
            state
                .object_parents
                .insert(object.handle, (object.storage_id, object.parent_handle));
            valid.push(object);
        }
        Ok(valid)
    }

    async fn find_child(
        &self,
        storage_id: u32,
        parent_handle: Option<u32>,
        name: &str,
    ) -> VfsResult<Option<MtpObject>> {
        let children = self.list_valid_objects(storage_id, parent_handle).await?;
        Ok(children.into_iter().find(|entry| entry.filename == name))
    }
}

fn write_matches_node(entry: &WriteState, target: NodeId) -> bool {
    entry.original_id == target
        || entry.existing_handle.is_some_and(|handle| {
            NodeId::Object {
                storage_id: entry.storage_id,
                handle,
            } == target
        })
}

const fn node_on_storage(node: NodeId, storage_id: u32) -> bool {
    match node {
        NodeId::Storage(id) | NodeId::Object { storage_id: id, .. } => id == storage_id,
        NodeId::Root | NodeId::Pending(_) => false,
    }
}
