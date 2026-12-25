use std::fs::File;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use bytes::{Bytes, BytesMut};
use spiral_vfs_fuse::{
    BackendEvent, NodeAttr, RemoteId, SetAttr, SpoolFile, Timestamp, VfsError, VfsResult,
    WriteHandle,
};
use tokio::sync::Mutex as AsyncMutex;
use tracing::warn;

use super::{
    BackendState, FlushSnapshot, MTP_MAX_NAME_LEN, MtpBackend, PendingEntry, WriteState,
    write_matches_node,
};
use crate::node::{NodeId, file_attr, object_attr, parent_node_id, pending_attr};
use crate::queue::SessionQueue;
use crate::session::{MtpObject, UploadSpec};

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

impl MtpBackend {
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

    pub(super) async fn read_remote_chunked(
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

    pub(super) async fn populate_spool(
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

    pub(super) async fn commit_write_handle(&self, handle: WriteHandle) -> VfsResult<()> {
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

    pub(super) async fn truncate_closed_object(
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

    pub(super) async fn prepare_rename_locations(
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

    pub(super) async fn park_or_clear_rename_target(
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
    pub(super) async fn execute_rename_steps(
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

pub(super) fn apply_open_write_setattr(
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

pub(super) fn register_created_write(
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
