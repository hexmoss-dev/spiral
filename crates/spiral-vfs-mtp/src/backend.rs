use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use spiral_vfs_fuse::{
    BackendCapabilities, BackendEvent, DirEntry, EventSender, FsStats, NodeAttr, OpenHandle,
    ReadHandle, RemoteId, SetAttr, SpoolConfig, SpoolFile, Timestamp, VfsBackend, VfsError,
    VfsResult, WriteHandle, validate_entry_name,
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tracing::{debug, warn};

use crate::node::{
    NodeId, assign_storage_names, file_attr, object_attr, parent_node_id, pending_attr, root_attr,
    storage_attr,
};
use crate::queue::SessionQueue;
use crate::session::{MtpEvent, MtpEventSource, MtpObject, MtpStorage, UploadSpec};

pub const DEFAULT_TRANSFER_CHUNK_BYTES: u32 = 2 * 1024 * 1024;
const STATFS_BLOCK_SIZE: u32 = 4096;
const MTP_MAX_NAME_LEN: u32 = 254;
const MAX_ALIAS_HOPS: usize = 16;
const EVENT_ERROR_BACKOFF: Duration = Duration::from_millis(500);
const MAX_CONSECUTIVE_EVENT_ERRORS: u8 = 5;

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

struct UploadAbortGuard<'a> {
    queue: &'a SessionQueue,
    upload_id: Option<u64>,
}

impl<'a> UploadAbortGuard<'a> {
    fn new(queue: &'a SessionQueue, upload_id: u64) -> Self {
        Self {
            queue,
            upload_id: Some(upload_id),
        }
    }

    fn disarm(&mut self) -> u64 {
        self.upload_id
            .take()
            .expect("upload guard already disarmed")
    }
}

impl Drop for UploadAbortGuard<'_> {
    fn drop(&mut self) {
        if let Some(upload_id) = self.upload_id.take() {
            self.queue.try_abort_upload(upload_id);
        }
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
            tokio::spawn(event_loop(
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

    async fn read_checked_chunk(
        &self,
        storage_id: u32,
        handle: u32,
        offset: u64,
        slice_len: u32,
    ) -> VfsResult<Bytes> {
        let chunk = self
            .queue
            .read_partial(storage_id, handle, offset, slice_len)
            .await?;
        let limit = usize::try_from(slice_len).unwrap_or(usize::MAX);
        if chunk.len() > limit {
            return Err(VfsError::Io(format!(
                "MTP read returned {} bytes for requested {slice_len}-byte slice",
                chunk.len()
            )));
        }
        Ok(chunk)
    }

    async fn read_remote_chunked(
        &self,
        storage_id: u32,
        handle: u32,
        offset: u64,
        size: u32,
    ) -> VfsResult<Bytes> {
        if size == 0 {
            return Ok(Bytes::new());
        }
        if size <= self.chunk_bytes {
            return self
                .read_checked_chunk(storage_id, handle, offset, size)
                .await;
        }
        let mut buffer = BytesMut::with_capacity(usize::try_from(size).unwrap_or(0));
        let mut cursor = offset;
        let mut remaining = size;
        while remaining > 0 {
            let slice_len = remaining.min(self.chunk_bytes);
            let chunk = self
                .read_checked_chunk(storage_id, handle, cursor, slice_len)
                .await?;
            let got = u32::try_from(chunk.len()).expect("checked chunk length fits u32");
            buffer.extend_from_slice(&chunk);
            if got < slice_len {
                break;
            }
            cursor = cursor.saturating_add(u64::from(got));
            remaining -= got;
        }
        Ok(buffer.freeze())
    }

    async fn populate_spool(
        &self,
        spool: &mut SpoolFile,
        storage_id: u32,
        handle: u32,
        total_bytes: u64,
    ) -> VfsResult<()> {
        let mut cursor = 0_u64;
        while cursor < total_bytes {
            let remaining = total_bytes - cursor;
            let slice_len = u32::try_from(remaining)
                .map_or(self.chunk_bytes, |left| left.min(self.chunk_bytes));
            let chunk = self
                .read_checked_chunk(storage_id, handle, cursor, slice_len)
                .await?;
            if chunk.is_empty() {
                break;
            }
            spool.write_at(cursor, &chunk)?;
            cursor = cursor.saturating_add(u64::try_from(chunk.len()).unwrap_or(0));
        }
        Ok(())
    }

    async fn commit_write_handle(&self, handle: WriteHandle) -> VfsResult<()> {
        let flush_lock = {
            let state = self.lock_state()?;
            Arc::clone(
                &state
                    .writes
                    .get(&handle)
                    .ok_or_else(|| VfsError::InvalidInput("unknown MTP write handle".to_owned()))?
                    .flush_lock,
            )
        };
        let _guard = flush_lock.lock().await;
        let Some(snapshot) = self.snapshot_write_handle(handle)? else {
            return Ok(());
        };
        let created_handle = if let Some(old_handle) = snapshot.existing_handle {
            self.replace_existing_object(&snapshot, old_handle, Some(handle))
                .await?
        } else {
            upload_snapshot(&self.queue, &snapshot, self.chunk_bytes).await?
        };
        self.record_committed_upload(handle, &snapshot, created_handle)?;
        self.emit_upload_invalidations(&snapshot);
        Ok(())
    }

    async fn replace_existing_object(
        &self,
        snapshot: &FlushSnapshot,
        old_handle: u32,
        write_handle: Option<WriteHandle>,
    ) -> VfsResult<u32> {
        let caps = self.queue.capabilities();
        if !caps.can_delete {
            return Err(VfsError::Unsupported);
        }
        if !caps.can_rename {
            self.queue
                .delete_object(snapshot.storage_id, old_handle)
                .await?;
            self.detach_old_handle(snapshot.storage_id, old_handle, write_handle)?;
            return upload_snapshot(&self.queue, snapshot, self.chunk_bytes).await;
        }
        let staged_name = unique_mtp_temp_name(&snapshot.filename);
        let staged_handle =
            upload_snapshot_named(&self.queue, snapshot, &staged_name, self.chunk_bytes).await?;
        if let Err(err) = self
            .queue
            .delete_object(snapshot.storage_id, old_handle)
            .await
        {
            let _ = self
                .queue
                .delete_object(snapshot.storage_id, staged_handle)
                .await;
            return Err(err);
        }
        self.detach_old_handle(snapshot.storage_id, old_handle, write_handle)?;
        self.queue
            .rename_object(
                snapshot.storage_id,
                staged_handle,
                snapshot.filename.clone(),
            )
            .await?;
        Ok(staged_handle)
    }

    fn detach_old_handle(
        &self,
        storage_id: u32,
        old_handle: u32,
        write_handle: Option<WriteHandle>,
    ) -> VfsResult<()> {
        let mut state = self.lock_state()?;
        if let Some(handle) = write_handle
            && let Some(entry) = state.writes.get_mut(&handle)
        {
            entry.existing_handle = None;
        }
        state.prune_handle(storage_id, old_handle);
        Ok(())
    }

    fn snapshot_write_handle(&self, handle: WriteHandle) -> VfsResult<Option<FlushSnapshot>> {
        let state = self.lock_state()?;
        let entry = state
            .writes
            .get(&handle)
            .ok_or_else(|| VfsError::InvalidInput("unknown MTP write handle".to_owned()))?;
        if !entry.dirty {
            return Ok(None);
        }
        Ok(Some(FlushSnapshot {
            original_id: entry.original_id,
            storage_id: entry.storage_id,
            parent_handle: entry.parent_handle,
            filename: entry.filename.clone(),
            existing_handle: entry.existing_handle,
            size: entry.spool.len(),
            modified: entry.modified,
            file: entry.spool.reader()?,
            generation: entry.generation,
        }))
    }

    fn record_committed_upload(
        &self,
        handle: WriteHandle,
        snapshot: &FlushSnapshot,
        created_handle: u32,
    ) -> VfsResult<()> {
        let mut state = self.lock_state()?;
        let target_node = NodeId::Object {
            storage_id: snapshot.storage_id,
            handle: created_handle,
        };
        if let Some(entry) = state.writes.get_mut(&handle) {
            entry.existing_handle = Some(created_handle);
            if entry.generation == snapshot.generation {
                entry.dirty = false;
            }
        }
        if let NodeId::Pending(token) = snapshot.original_id {
            state.pending_entries.remove(&token);
        }
        state.insert_alias(snapshot.original_id, target_node);
        if let Some(old_handle) = snapshot.existing_handle {
            state.insert_alias(
                NodeId::Object {
                    storage_id: snapshot.storage_id,
                    handle: old_handle,
                },
                target_node,
            );
        }
        let parent_raw = snapshot.parent_handle.unwrap_or(0);
        state
            .object_parents
            .insert(created_handle, (snapshot.storage_id, parent_raw));
        state.storages = None;
        Ok(())
    }

    fn emit_upload_invalidations(&self, snapshot: &FlushSnapshot) {
        let parent_node = parent_node_id(snapshot.storage_id, snapshot.parent_handle.unwrap_or(0));
        let _ = self.events.send(BackendEvent::InvalidateDir {
            id: parent_node.to_remote_id(),
        });
        let _ = self.events.send(BackendEvent::InvalidateInode {
            id: snapshot.original_id.to_remote_id(),
        });
        if let Some(old_handle) = snapshot.existing_handle {
            let _ = self.events.send(BackendEvent::InvalidateInode {
                id: NodeId::Object {
                    storage_id: snapshot.storage_id,
                    handle: old_handle,
                }
                .to_remote_id(),
            });
        }
    }

    async fn stage_truncated_snapshot(
        &self,
        original_id: NodeId,
        object: &MtpObject,
        target_len: u64,
        modified: Option<Timestamp>,
    ) -> VfsResult<FlushSnapshot> {
        let mut spool = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        let copy_len = object.size.min(target_len);
        if copy_len > 0 {
            self.populate_spool(&mut spool, object.storage_id, object.handle, copy_len)
                .await?;
        }
        spool.truncate(target_len)?;
        let parent_handle = (object.parent_handle != 0 && object.parent_handle != u32::MAX)
            .then_some(object.parent_handle);
        Ok(FlushSnapshot {
            original_id,
            storage_id: object.storage_id,
            parent_handle,
            filename: object.filename.clone(),
            existing_handle: Some(object.handle),
            size: target_len,
            modified: modified.or(Some(object.modified)),
            file: spool.reader()?,
            generation: 0,
        })
    }

    async fn truncate_closed_object(
        &self,
        original_id: NodeId,
        storage_id: u32,
        handle: u32,
        target_len: u64,
        modified: Option<Timestamp>,
    ) -> VfsResult<NodeAttr> {
        let caps = self.queue.capabilities();
        if !caps.can_upload || !caps.can_delete {
            return Err(VfsError::Unsupported);
        }
        self.ensure_storage_writable(storage_id).await?;
        let object = self.queue.object_info(storage_id, handle).await?;
        if object.is_dir {
            return Err(VfsError::IsDirectory);
        }
        let snapshot = self
            .stage_truncated_snapshot(original_id, &object, target_len, modified)
            .await?;
        let created_handle = self
            .replace_existing_object(&snapshot, handle, None)
            .await?;
        self.record_replaced_object(original_id, &object, created_handle)?;
        self.emit_upload_invalidations(&snapshot);
        let updated = self.queue.object_info(storage_id, created_handle).await?;
        Ok(object_attr(&updated, true))
    }

    async fn prepare_rename_locations(
        &self,
        old_parent: &RemoteId,
        old_name: &str,
        new_parent: &RemoteId,
        new_name: &str,
    ) -> VfsResult<(u32, Option<u32>, u32, Option<u32>)> {
        let (old_storage, old_dir) = self.writable_dir_coordinates(old_parent)?;
        let (new_storage, new_dir) = self.writable_dir_coordinates(new_parent)?;
        self.ensure_storage_writable(old_storage).await?;
        if new_storage != old_storage {
            self.ensure_storage_writable(new_storage).await?;
        }
        let needs_move = (old_storage, old_dir) != (new_storage, new_dir);
        let needs_rename = old_name != new_name;
        let caps = self.queue.capabilities();
        if (needs_move && !caps.can_move) || (needs_rename && !caps.can_rename) {
            return Err(VfsError::Unsupported);
        }
        Ok((old_storage, old_dir, new_storage, new_dir))
    }

    fn record_replaced_object(
        &self,
        original_id: NodeId,
        previous: &MtpObject,
        created_handle: u32,
    ) -> VfsResult<()> {
        let mut state = self.lock_state()?;
        let storage_id = previous.storage_id;
        let replaced = NodeId::Object {
            storage_id,
            handle: created_handle,
        };
        state.insert_alias(original_id, replaced);
        state.insert_alias(
            NodeId::Object {
                storage_id,
                handle: previous.handle,
            },
            replaced,
        );
        state
            .object_parents
            .insert(created_handle, (storage_id, previous.parent_handle));
        state.storages = None;
        Ok(())
    }

    fn record_moved_object(
        &self,
        old_storage: u32,
        handle: u32,
        new_storage: u32,
        new_dir: Option<u32>,
        filename: &str,
    ) -> VfsResult<()> {
        let mut state = self.lock_state()?;
        let previous = NodeId::Object {
            storage_id: old_storage,
            handle,
        };
        let moved = NodeId::Object {
            storage_id: new_storage,
            handle,
        };
        for entry in state.writes.values_mut() {
            if write_matches_node(entry, previous) {
                entry.storage_id = new_storage;
                entry.parent_handle = new_dir;
                filename.clone_into(&mut entry.filename);
            }
        }
        state.insert_alias(previous, moved);
        state
            .object_parents
            .insert(handle, (new_storage, new_dir.unwrap_or(0)));
        Ok(())
    }

    async fn validate_rename_target(
        &self,
        storage_id: u32,
        target: &MtpObject,
        src_is_dir: bool,
        noreplace: bool,
    ) -> VfsResult<()> {
        if noreplace {
            return Err(VfsError::AlreadyExists);
        }
        if src_is_dir != target.is_dir {
            return Err(if target.is_dir {
                VfsError::IsDirectory
            } else {
                VfsError::NotDirectory
            });
        }
        if !self.queue.capabilities().can_delete {
            return Err(VfsError::Unsupported);
        }
        if target.is_dir
            && !self
                .queue
                .list_objects(storage_id, Some(target.handle))
                .await?
                .is_empty()
        {
            return Err(VfsError::DirectoryNotEmpty);
        }
        Ok(())
    }

    async fn park_or_clear_rename_target(
        &self,
        storage_id: u32,
        target: &MtpObject,
        dst_name: &str,
        src_is_dir: bool,
        noreplace: bool,
    ) -> VfsResult<Option<u32>> {
        self.validate_rename_target(storage_id, target, src_is_dir, noreplace)
            .await?;
        if self.queue.capabilities().can_rename {
            let parked_name = unique_mtp_temp_name(dst_name);
            self.queue
                .rename_object(storage_id, target.handle, parked_name)
                .await?;
            return Ok(Some(target.handle));
        }
        self.queue.delete_object(storage_id, target.handle).await?;
        self.lock_state()?.prune_handle(storage_id, target.handle);
        Ok(None)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "rename coordinates and parked target handle for atomic rollback"
    )]
    async fn execute_rename_steps(
        &self,
        source_handle: u32,
        old_storage: u32,
        old_dir: Option<u32>,
        src_name: &str,
        new_storage: u32,
        new_dir: Option<u32>,
        dst_name: &str,
        parked_target: Option<u32>,
    ) -> VfsResult<()> {
        let needs_move = (old_storage, old_dir) != (new_storage, new_dir);
        let needs_rename = src_name != dst_name;
        if needs_move {
            if let Err(err) = self
                .queue
                .move_object(old_storage, source_handle, new_storage, new_dir)
                .await
            {
                self.rollback_rename(None, parked_target.map(|h| (new_storage, h, dst_name)))
                    .await;
                return Err(err);
            }
            self.record_moved_object(old_storage, source_handle, new_storage, new_dir, src_name)?;
        }
        if needs_rename {
            if let Err(err) = self
                .queue
                .rename_object(new_storage, source_handle, dst_name.to_owned())
                .await
            {
                let moved = needs_move.then_some((
                    old_storage,
                    source_handle,
                    old_dir,
                    new_storage,
                    src_name,
                ));
                self.rollback_rename(moved, parked_target.map(|h| (new_storage, h, dst_name)))
                    .await;
                return Err(err);
            }
            self.record_moved_object(new_storage, source_handle, new_storage, new_dir, dst_name)?;
        }
        if let Some(parked_handle) = parked_target {
            if let Err(err) = self.queue.delete_object(new_storage, parked_handle).await {
                warn!(
                    storage_id = new_storage,
                    handle = parked_handle,
                    %err,
                    "failed to delete parked MTP rename target after commit"
                );
            }
            self.lock_state()?.prune_handle(new_storage, parked_handle);
        }
        Ok(())
    }

    async fn rollback_rename(
        &self,
        moved_source: Option<(u32, u32, Option<u32>, u32, &str)>,
        parked_target: Option<(u32, u32, &str)>,
    ) {
        if let Some((old_storage, handle, old_dir, new_storage, src_name)) = moved_source
            && self
                .queue
                .move_object(new_storage, handle, old_storage, old_dir)
                .await
                .is_ok()
        {
            let _ = self.record_moved_object(new_storage, handle, old_storage, old_dir, src_name);
        }
        if let Some((storage_id, handle, dst_name)) = parked_target {
            let _ = self
                .queue
                .rename_object(storage_id, handle, dst_name.to_owned())
                .await;
        }
    }
}

#[async_trait]
impl VfsBackend for MtpBackend {
    fn root_id(&self) -> RemoteId {
        NodeId::Root.to_remote_id()
    }

    fn capabilities(&self) -> BackendCapabilities {
        let caps = self.queue.capabilities();
        BackendCapabilities {
            can_copy_range: false,
            has_random_write: false,
            has_xattrs: false,
            is_read_only: !caps.can_upload
                && !caps.can_delete
                && !caps.can_create_folder
                && !caps.can_rename
                && !caps.can_move,
        }
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        let storages = self.load_storages().await?;
        let unit = u64::from(STATFS_BLOCK_SIZE);
        let total = storages.iter().fold(0_u64, |acc, (_, item)| {
            acc.saturating_add(item.total_capacity)
        });
        let free = storages
            .iter()
            .fold(0_u64, |acc, (_, item)| acc.saturating_add(item.free_space));
        Ok(FsStats {
            blocks: total / unit,
            bfree: free / unit,
            bavail: free / unit,
            files: 0,
            ffree: 0,
            bsize: STATFS_BLOCK_SIZE,
            namelen: MTP_MAX_NAME_LEN,
            frsize: STATFS_BLOCK_SIZE,
        })
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        let valid_name = validate_entry_name(name)?;
        let Some((storage_id, parent_handle)) = self.dir_coordinates(parent)? else {
            let storages = self.load_storages().await?;
            return storages
                .into_iter()
                .find_map(|(label, storage)| (label == valid_name).then(|| storage_attr(&storage)))
                .ok_or(VfsError::NotFound);
        };
        if let Some((token, size, modified)) = self
            .lock_state()?
            .find_pending(storage_id, parent_handle, valid_name)
            .map(|(token, entry)| (token, entry.size, entry.modified))
        {
            return Ok(pending_attr(token, size, modified));
        }
        let writable = self.storage_by_id(storage_id).await?.is_writable;
        let child = self
            .find_child(storage_id, parent_handle, valid_name)
            .await?
            .ok_or(VfsError::NotFound)?;
        Ok(object_attr(&child, writable))
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        let parsed = NodeId::from_remote_id(id)?;
        let resolved = {
            let state = self.lock_state()?;
            let resolved = state.resolve_node(parsed);
            if let NodeId::Pending(token) = resolved {
                let entry = state
                    .pending_entries
                    .get(&token)
                    .ok_or(VfsError::NotFound)?;
                return Ok(pending_attr(token, entry.size, entry.modified));
            }
            resolved
        };
        match resolved {
            NodeId::Root => Ok(root_attr()),
            NodeId::Storage(storage_id) => Ok(storage_attr(&self.storage_by_id(storage_id).await?)),
            NodeId::Object { storage_id, handle } => {
                let writable = self.storage_by_id(storage_id).await?.is_writable;
                let object = self.queue.object_info(storage_id, handle).await?;
                let mut attr = object_attr(&object, writable);
                if let Some(active) = self.lock_state()?.active_write(resolved)
                    && active.dirty
                {
                    attr.size = active.spool.len();
                }
                Ok(attr)
            }
            NodeId::Pending(_) => Err(VfsError::NotFound),
        }
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let Some((storage_id, parent_handle)) = self.dir_coordinates(id)? else {
            let storages = self.load_storages().await?;
            return Ok(storages
                .into_iter()
                .map(|(name, storage)| DirEntry {
                    name,
                    attr: storage_attr(&storage),
                })
                .collect());
        };
        let writable = self.storage_by_id(storage_id).await?.is_writable;
        let objects = self.list_valid_objects(storage_id, parent_handle).await?;
        let mut seen = HashSet::with_capacity(objects.len());
        let mut entries = Vec::with_capacity(objects.len());
        for object in objects {
            seen.insert(object.filename.clone());
            entries.push(DirEntry {
                name: object.filename.clone(),
                attr: object_attr(&object, writable),
            });
        }
        let state = self.lock_state()?;
        for (&token, pending) in &state.pending_entries {
            if pending.storage_id == storage_id
                && pending.parent_handle == parent_handle
                && !seen.contains(&pending.filename)
            {
                entries.push(DirEntry {
                    name: pending.filename.clone(),
                    attr: pending_attr(token, pending.size, pending.modified),
                });
            }
        }
        Ok(entries)
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let original_id = NodeId::from_remote_id(id)?;
        let resolved = self.lock_state()?.resolve_node(original_id);
        match resolved {
            NodeId::Root | NodeId::Storage(_) => Err(VfsError::IsDirectory),
            NodeId::Pending(token) => {
                let mut state = self.lock_state()?;
                let storage_id = state
                    .pending_entries
                    .get(&token)
                    .ok_or(VfsError::NotFound)?
                    .storage_id;
                let read_id = ReadHandle(state.alloc_handle());
                state.reads.insert(
                    read_id,
                    ReadState {
                        original_id,
                        storage_id,
                        handle: None,
                    },
                );
                Ok(read_id)
            }
            NodeId::Object { storage_id, handle } => {
                let object = self.queue.object_info(storage_id, handle).await?;
                if object.is_dir {
                    return Err(VfsError::IsDirectory);
                }
                let mut state = self.lock_state()?;
                let read_id = ReadHandle(state.alloc_handle());
                state.reads.insert(
                    read_id,
                    ReadState {
                        original_id,
                        storage_id,
                        handle: Some(handle),
                    },
                );
                Ok(read_id)
            }
        }
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        let (storage_id, object_handle) = {
            let state = self.lock_state()?;
            let reader = state
                .reads
                .get(&handle)
                .ok_or_else(|| VfsError::InvalidInput("unknown MTP read handle".to_owned()))?;
            let resolved = state.resolve_node(reader.original_id);
            if let Some(writer) = state.active_write(resolved)
                && writer.dirty
            {
                let want = usize::try_from(size).unwrap_or(usize::MAX);
                return writer.spool.read_at(offset, want).map(Bytes::from);
            }
            match resolved {
                NodeId::Object { storage_id, handle } => (storage_id, handle),
                _ => (reader.storage_id, reader.handle.ok_or(VfsError::NotFound)?),
            }
        };
        self.read_remote_chunked(storage_id, object_handle, offset, size)
            .await
    }

    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle> {
        let original_id = NodeId::from_remote_id(id)?;
        let resolved = self.lock_state()?.resolve_node(original_id);
        let (storage_id, handle) = match resolved {
            NodeId::Root => return Err(VfsError::ReadOnly),
            NodeId::Storage(_) => return Err(VfsError::IsDirectory),
            NodeId::Pending(_) => return Err(VfsError::NotFound),
            NodeId::Object { storage_id, handle } => (storage_id, handle),
        };
        if !self.queue.capabilities().can_upload {
            return Err(VfsError::Unsupported);
        }
        self.ensure_storage_writable(storage_id).await?;
        let object = self.queue.object_info(storage_id, handle).await?;
        if object.is_dir {
            return Err(VfsError::IsDirectory);
        }
        let truncate = (flags.cast_signed() & libc::O_TRUNC) != 0;
        let mut spool = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        if !truncate && object.size > 0 {
            self.populate_spool(&mut spool, storage_id, handle, object.size)
                .await?;
        }
        let parent_handle = (object.parent_handle != 0 && object.parent_handle != u32::MAX)
            .then_some(object.parent_handle);
        let mut state = self.lock_state()?;
        let write_id = WriteHandle(state.alloc_handle());
        state.writes.insert(
            write_id,
            WriteState {
                original_id,
                storage_id,
                parent_handle,
                filename: object.filename,
                existing_handle: Some(handle),
                modified: None,
                spool,
                dirty: truncate,
                generation: u64::from(truncate),
                flush_lock: Arc::new(AsyncMutex::new(())),
            },
        );
        Ok(write_id)
    }

    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32> {
        let mut state = self.lock_state()?;
        let entry = state
            .writes
            .get_mut(&handle)
            .ok_or_else(|| VfsError::InvalidInput("unknown MTP write handle".to_owned()))?;
        let written = entry.spool.write_at(offset, &data)?;
        entry.dirty = true;
        entry.generation = entry.generation.wrapping_add(1);
        let original_id = entry.original_id;
        let len = entry.spool.len();
        if let NodeId::Pending(token) = original_id
            && let Some(pending) = state.pending_entries.get_mut(&token)
        {
            pending.size = len;
        }
        u32::try_from(written)
            .map_err(|_| VfsError::InvalidInput("write length overflow".to_owned()))
    }

    async fn flush(&self, handle: WriteHandle) -> VfsResult<()> {
        self.commit_write_handle(handle).await
    }

    async fn fsync(&self, handle: WriteHandle, _datasync: bool) -> VfsResult<()> {
        self.commit_write_handle(handle).await
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        let mut state = self.lock_state()?;
        match handle {
            OpenHandle::Read(read_id) => {
                state.reads.remove(&read_id);
            }
            OpenHandle::Write(write_id) => {
                if let Some(removed) = state.writes.remove(&write_id)
                    && let NodeId::Pending(token) = removed.original_id
                {
                    state.pending_entries.remove(&token);
                }
            }
        }
        Ok(())
    }

    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        _mode: u32,
        flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)> {
        let valid_name = validate_entry_name(name)?;
        let (storage_id, parent_handle) = self.writable_dir_coordinates(parent)?;
        if !self.queue.capabilities().can_upload {
            return Err(VfsError::Unsupported);
        }
        self.ensure_storage_writable(storage_id).await?;
        let exclusive = (flags.cast_signed() & libc::O_EXCL) != 0;
        let truncate = (flags.cast_signed() & libc::O_TRUNC) != 0;
        if exclusive
            && self
                .lock_state()?
                .find_pending(storage_id, parent_handle, valid_name)
                .is_some()
        {
            return Err(VfsError::AlreadyExists);
        }
        let existing = self
            .find_child(storage_id, parent_handle, valid_name)
            .await?;
        let mut spool = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        let existing_handle = match existing {
            Some(_) if exclusive => return Err(VfsError::AlreadyExists),
            Some(entry) if entry.is_dir => return Err(VfsError::IsDirectory),
            Some(entry) => {
                if !truncate && entry.size > 0 {
                    self.populate_spool(&mut spool, storage_id, entry.handle, entry.size)
                        .await?;
                }
                Some(entry.handle)
            }
            None => None,
        };
        let mut state = self.lock_state()?;
        Ok(register_created_write(
            &mut state,
            storage_id,
            parent_handle,
            valid_name,
            existing_handle,
            spool,
        ))
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let original_id = NodeId::from_remote_id(id)?;
        let resolved = self.lock_state()?.resolve_node(original_id);
        if matches!(resolved, NodeId::Root | NodeId::Storage(_)) {
            return Err(VfsError::ReadOnly);
        }
        let open_updated = {
            let mut state = self.lock_state()?;
            apply_open_write_setattr(&mut state, resolved, attr)?
        };
        if let Some(updated) = open_updated {
            return Ok(updated);
        }
        if let Some(target_len) = attr.size {
            let NodeId::Object { storage_id, handle } = resolved else {
                return Err(VfsError::NotFound);
            };
            return self
                .truncate_closed_object(original_id, storage_id, handle, target_len, attr.mtime)
                .await;
        }
        if attr == SetAttr::default() {
            return self.getattr(id).await;
        }
        Err(VfsError::Unsupported)
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let valid_name = validate_entry_name(name)?;
        let (storage_id, parent_handle) = self.writable_dir_coordinates(parent)?;
        if !self.queue.capabilities().can_delete {
            return Err(VfsError::Unsupported);
        }
        self.ensure_storage_writable(storage_id).await?;
        let entry = self
            .find_child(storage_id, parent_handle, valid_name)
            .await?
            .ok_or(VfsError::NotFound)?;
        if entry.is_dir {
            return Err(VfsError::IsDirectory);
        }
        self.queue.delete_object(storage_id, entry.handle).await?;
        let mut state = self.lock_state()?;
        state.prune_handle(storage_id, entry.handle);
        state.storages = None;
        Ok(())
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, _mode: u32) -> VfsResult<NodeAttr> {
        let valid_name = validate_entry_name(name)?;
        let (storage_id, parent_handle) = self.writable_dir_coordinates(parent)?;
        if !self.queue.capabilities().can_create_folder {
            return Err(VfsError::Unsupported);
        }
        self.ensure_storage_writable(storage_id).await?;
        if self
            .find_child(storage_id, parent_handle, valid_name)
            .await?
            .is_some()
        {
            return Err(VfsError::AlreadyExists);
        }
        let handle = self
            .queue
            .create_folder(storage_id, parent_handle, valid_name.to_owned())
            .await?;
        let object = self.queue.object_info(storage_id, handle).await?;
        self.lock_state()?
            .object_parents
            .insert(handle, (storage_id, parent_handle.unwrap_or(0)));
        Ok(object_attr(&object, true))
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let valid_name = validate_entry_name(name)?;
        let (storage_id, parent_handle) = self.writable_dir_coordinates(parent)?;
        if !self.queue.capabilities().can_delete {
            return Err(VfsError::Unsupported);
        }
        self.ensure_storage_writable(storage_id).await?;
        let entry = self
            .find_child(storage_id, parent_handle, valid_name)
            .await?
            .ok_or(VfsError::NotFound)?;
        if !entry.is_dir {
            return Err(VfsError::NotDirectory);
        }
        // PTP DeleteObject deletes folders recursively on many responders, so enforce emptiness here.
        if !self
            .queue
            .list_objects(storage_id, Some(entry.handle))
            .await?
            .is_empty()
        {
            return Err(VfsError::DirectoryNotEmpty);
        }
        self.queue.delete_object(storage_id, entry.handle).await?;
        let mut state = self.lock_state()?;
        state.prune_handle(storage_id, entry.handle);
        state.storages = None;
        Ok(())
    }

    async fn rename(
        &self,
        old_parent: &RemoteId,
        old_name: &str,
        new_parent: &RemoteId,
        new_name: &str,
        flags: u32,
    ) -> VfsResult<()> {
        if flags & !libc::RENAME_NOREPLACE != 0 {
            return Err(VfsError::Unsupported);
        }
        let src_name = validate_entry_name(old_name)?;
        let dst_name = validate_entry_name(new_name)?;
        let (old_storage, old_dir, new_storage, new_dir) = self
            .prepare_rename_locations(old_parent, src_name, new_parent, dst_name)
            .await?;
        let source = self
            .find_child(old_storage, old_dir, src_name)
            .await?
            .ok_or(VfsError::NotFound)?;
        let needs_move = (old_storage, old_dir) != (new_storage, new_dir);
        let needs_rename = src_name != dst_name;
        if !needs_move && !needs_rename {
            return Ok(());
        }
        let parked_target =
            if let Some(target) = self.find_child(new_storage, new_dir, dst_name).await? {
                self.park_or_clear_rename_target(
                    new_storage,
                    &target,
                    dst_name,
                    source.is_dir,
                    flags != 0,
                )
                .await?
            } else {
                None
            };
        self.execute_rename_steps(
            source.handle,
            old_storage,
            old_dir,
            src_name,
            new_storage,
            new_dir,
            dst_name,
            parked_target,
        )
        .await
    }
}

fn apply_open_write_setattr(
    state: &mut BackendState,
    resolved: NodeId,
    attr: SetAttr,
) -> VfsResult<Option<NodeAttr>> {
    if attr.mode.is_some() || attr.uid.is_some() || attr.gid.is_some() {
        return Err(VfsError::Unsupported);
    }
    let Some(entry) = state.active_write_mut(resolved) else {
        return Ok(None);
    };
    if let Some(target_len) = attr.size {
        entry.spool.truncate(target_len)?;
        entry.dirty = true;
        entry.generation = entry.generation.wrapping_add(1);
    }
    if let Some(mtime) = attr.mtime {
        entry.modified = Some(mtime);
    }
    let size = entry.spool.len();
    let modified = entry.modified.unwrap_or_default();
    let original_id = entry.original_id;
    if let NodeId::Pending(token) = original_id
        && let Some(pending) = state.pending_entries.get_mut(&token)
    {
        pending.size = size;
        pending.modified = modified;
    }
    let node_attr = match original_id {
        NodeId::Pending(token) => pending_attr(token, size, modified),
        other => file_attr(other, size, 0o644, modified, modified),
    };
    Ok(Some(node_attr))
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

fn register_created_write(
    state: &mut BackendState,
    storage_id: u32,
    parent_handle: Option<u32>,
    filename: &str,
    existing_handle: Option<u32>,
    spool: SpoolFile,
) -> (NodeAttr, WriteHandle) {
    let now = Timestamp::from(SystemTime::now());
    let len = spool.len();
    let write_id = WriteHandle(state.alloc_handle());
    let (original_id, attr) = if let Some(handle) = existing_handle {
        let id = NodeId::Object { storage_id, handle };
        (id, file_attr(id, len, 0o644, now, now))
    } else {
        let token = state.alloc_pending();
        state.pending_entries.insert(
            token,
            PendingEntry {
                storage_id,
                parent_handle,
                filename: filename.to_owned(),
                size: len,
                modified: now,
            },
        );
        (NodeId::Pending(token), pending_attr(token, len, now))
    };
    state.writes.insert(
        write_id,
        WriteState {
            original_id,
            storage_id,
            parent_handle,
            filename: filename.to_owned(),
            existing_handle,
            modified: None,
            spool,
            dirty: true,
            generation: 1,
            flush_lock: Arc::new(AsyncMutex::new(())),
        },
    );
    (attr, write_id)
}

fn unique_mtp_temp_name(filename: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let prefix = format!(
        ".spiral-tmp-{}-{}-",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let max_suffix = usize::try_from(MTP_MAX_NAME_LEN)
        .unwrap_or(254)
        .saturating_sub(prefix.len());
    let suffix: String = filename.chars().take(max_suffix).collect();
    format!("{prefix}{suffix}")
}

async fn upload_snapshot(
    queue: &SessionQueue,
    snapshot: &FlushSnapshot,
    chunk_bytes: u32,
) -> VfsResult<u32> {
    upload_snapshot_named(queue, snapshot, &snapshot.filename, chunk_bytes).await
}

async fn upload_snapshot_named(
    queue: &SessionQueue,
    snapshot: &FlushSnapshot,
    filename: &str,
    chunk_bytes: u32,
) -> VfsResult<u32> {
    let spec = UploadSpec {
        filename: filename.to_owned(),
        size: snapshot.size,
        modified: snapshot.modified,
    };
    if let Some(upload_id) = queue
        .upload_begin(
            snapshot.storage_id,
            snapshot.parent_handle,
            spec.clone(),
            chunk_bytes,
        )
        .await?
    {
        let mut guard = UploadAbortGuard::new(queue, upload_id);
        let mut reader = snapshot
            .file
            .try_clone()
            .map_err(|err| VfsError::from_io(&err))?;
        let mut remaining = snapshot.size;
        let max_slice = usize::try_from(chunk_bytes).unwrap_or(usize::MAX).max(1);
        while remaining > 0 {
            let target = usize::try_from(remaining).map_or(max_slice, |left| left.min(max_slice));
            let chunk = read_exact_slice(&mut reader, target)?;
            queue.upload_chunk(upload_id, chunk).await?;
            remaining -= u64::try_from(target).unwrap_or(0);
        }
        let finished_id = guard.disarm();
        return queue.upload_finish(finished_id).await;
    }
    let file = snapshot
        .file
        .try_clone()
        .map_err(|err| VfsError::from_io(&err))?;
    queue
        .upload_whole(
            snapshot.storage_id,
            snapshot.parent_handle,
            spec,
            file,
            chunk_bytes,
        )
        .await
}

fn read_exact_slice(reader: &mut File, len: usize) -> VfsResult<Bytes> {
    let mut buf = vec![0_u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|err| VfsError::from_io(&err))?;
    Ok(Bytes::from(buf))
}

async fn event_loop<E: MtpEventSource>(
    mut source: E,
    queue: SessionQueue,
    state: Arc<Mutex<BackendState>>,
    events: EventSender,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut consecutive_errors = 0_u8;
    loop {
        if *shutdown.borrow() {
            break;
        }
        let event = tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            () = events.closed() => break,
            next = source.next_event() => next,
        };
        match event {
            Ok(MtpEvent::DeviceReset) => {
                queue.trigger_disconnect("MTP device reset session");
                break;
            }
            Ok(device_event) => {
                consecutive_errors = 0;
                apply_mtp_event(device_event, &queue, &state, &events).await;
            }
            Err(VfsError::NoDevice) => {
                queue.trigger_disconnect("MTP USB device removed");
                break;
            }
            Err(VfsError::Unsupported) => {
                debug!("MTP device does not expose an interrupt event stream");
                break;
            }
            Err(VfsError::TimedOut | VfsError::Canceled) => {
                consecutive_errors = 0;
            }
            Err(err) => {
                consecutive_errors = consecutive_errors.saturating_add(1);
                warn!(%err, consecutive_errors, "MTP interrupt event read failed");
                if consecutive_errors >= MAX_CONSECUTIVE_EVENT_ERRORS {
                    break;
                }
                tokio::time::sleep(EVENT_ERROR_BACKOFF).await;
            }
        }
    }
}

async fn apply_mtp_event(
    event: MtpEvent,
    queue: &SessionQueue,
    state: &Mutex<BackendState>,
    events: &EventSender,
) {
    match event {
        MtpEvent::StoreAdded(storage_id) => apply_store_change(state, events, storage_id, false),
        MtpEvent::StoreRemoved(storage_id) => apply_store_change(state, events, storage_id, true),
        MtpEvent::StorageInfoChanged(storage_id) => {
            if let Ok(mut guard) = state.lock() {
                guard.storages = None;
            }
            let _ = events.send(BackendEvent::InvalidateInode {
                id: NodeId::Storage(storage_id).to_remote_id(),
            });
        }
        MtpEvent::ObjectAdded(handle) | MtpEvent::ObjectInfoChanged(handle) => {
            apply_object_updated(queue, state, events, handle).await;
        }
        MtpEvent::ObjectRemoved(handle) => apply_object_removed(state, events, handle),
        MtpEvent::DeviceReset => {}
    }
}

fn apply_store_change(
    state: &Mutex<BackendState>,
    events: &EventSender,
    storage_id: u32,
    removed: bool,
) {
    if let Ok(mut guard) = state.lock() {
        guard.prune_storage(storage_id);
    }
    let storage_node = NodeId::Storage(storage_id).to_remote_id();
    invalidate_root(events);
    if removed {
        let _ = events.send(BackendEvent::InvalidateInode {
            id: storage_node.clone(),
        });
    }
    let _ = events.send(BackendEvent::InvalidateDir { id: storage_node });
}

async fn apply_object_updated(
    queue: &SessionQueue,
    state: &Mutex<BackendState>,
    events: &EventSender,
    handle: u32,
) {
    match queue.object_info(0, handle).await {
        Ok(object) => {
            if let Ok(mut guard) = state.lock() {
                guard
                    .object_parents
                    .insert(handle, (object.storage_id, object.parent_handle));
            }
            invalidate_object_and_parent(events, object.storage_id, object.parent_handle, handle);
        }
        Err(VfsError::NoDevice) => {}
        Err(_) => invalidate_known_storages(state, events),
    }
}

fn apply_object_removed(state: &Mutex<BackendState>, events: &EventSender, handle: u32) {
    let known = state.lock().ok().and_then(|mut guard| {
        let found = guard.object_parents.remove(&handle);
        if let Some((storage_id, _)) = found {
            guard.prune_handle(storage_id, handle);
        }
        found
    });
    match known {
        Some((storage_id, parent_handle)) => {
            invalidate_object_and_parent(events, storage_id, parent_handle, handle);
        }
        None => invalidate_known_storages(state, events),
    }
}

fn invalidate_root(events: &EventSender) {
    let root = NodeId::Root.to_remote_id();
    let _ = events.send(BackendEvent::InvalidateDir { id: root.clone() });
    let _ = events.send(BackendEvent::InvalidateInode { id: root });
}

fn invalidate_object_and_parent(
    events: &EventSender,
    storage_id: u32,
    parent_handle: u32,
    handle: u32,
) {
    let _ = events.send(BackendEvent::InvalidateDir {
        id: parent_node_id(storage_id, parent_handle).to_remote_id(),
    });
    let _ = events.send(BackendEvent::InvalidateInode {
        id: NodeId::Object { storage_id, handle }.to_remote_id(),
    });
}

fn invalidate_known_storages(state: &Mutex<BackendState>, events: &EventSender) {
    let storage_ids: Vec<u32> = state
        .lock()
        .ok()
        .and_then(|guard| {
            guard
                .storages
                .as_ref()
                .map(|items| items.iter().map(|(_, storage)| storage.id).collect())
        })
        .unwrap_or_default();
    if storage_ids.is_empty() {
        invalidate_root(events);
        return;
    }
    for storage_id in storage_ids {
        let _ = events.send(BackendEvent::InvalidateDir {
            id: NodeId::Storage(storage_id).to_remote_id(),
        });
    }
}

const fn node_on_storage(node: NodeId, storage_id: u32) -> bool {
    match node {
        NodeId::Storage(id) | NodeId::Object { storage_id: id, .. } => id == storage_id,
        NodeId::Root | NodeId::Pending(_) => false,
    }
}
