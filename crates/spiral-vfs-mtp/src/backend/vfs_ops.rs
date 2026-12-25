use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use spiral_vfs_fuse::{
    BackendCapabilities, DirEntry, FsStats, NodeAttr, OpenHandle, ReadHandle, RemoteId, SetAttr,
    SpoolFile, VfsBackend, VfsError, VfsResult, WriteHandle, validate_entry_name,
};
use tokio::sync::Mutex as AsyncMutex;

use super::transfer::{apply_open_write_setattr, register_created_write};
use super::{MTP_MAX_NAME_LEN, MtpBackend, ReadState, WriteState};
use crate::node::{NodeId, object_attr, pending_attr, root_attr, storage_attr};

const STATFS_BLOCK_SIZE: u32 = 4096;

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
