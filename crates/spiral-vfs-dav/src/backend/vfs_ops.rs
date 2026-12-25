use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use bytes::Bytes;
use spiral_vfs_fuse::{
    BackendCapabilities, DirEntry, FsStats, NodeAttr, NodeKind, OpenHandle, ReadHandle, RemoteId,
    SetAttr, SpoolFile, Timestamp, VfsBackend, VfsError, VfsResult,
};
use tokio::sync::Mutex as AsyncMutex;

use super::transfer::{compute_range_end, fetch_range, propfind_resource, resource_to_attr};
use super::{DavBackend, ReadAheadBuffer, ReadState, WriteState};
use crate::client::{DavError, RequestBody, map_http_status};
use crate::path::join_rel_path;

const STAT_BLOCK_SIZE: u32 = 4096;
const STAT_NAME_MAX: u32 = 255;
const READ_AHEAD_BYTES: u64 = 256 * 1024;

#[async_trait]
impl VfsBackend for DavBackend {
    fn root_id(&self) -> RemoteId {
        RemoteId::root()
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            can_copy_range: true,
            has_random_write: false,
            has_xattrs: false,
            is_read_only: false,
        }
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        let root = self.stat_path("/").await?;
        let block = u64::from(STAT_BLOCK_SIZE);
        let bavail = root.quota_available.map_or(0, |avail| avail / block);
        let used_blocks = root.quota_used.map_or(0, |used| used.div_ceil(block));
        Ok(FsStats {
            blocks: used_blocks.saturating_add(bavail),
            bfree: bavail,
            bavail,
            files: 0,
            ffree: 0,
            bsize: STAT_BLOCK_SIZE,
            namelen: STAT_NAME_MAX,
            frsize: STAT_BLOCK_SIZE,
        })
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let resource = self.stat_path(&child_path).await?;
        let id = self.registry.id_for_path(&child_path)?;
        Ok(resource_to_attr(id, &resource))
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        if let Some(write_arc) = self.active_write_for_node(id)? {
            let state = write_arc.lock().await;
            let mut attr = state.base_attr.clone();
            if !state.backed_by_remote_copy {
                attr.size = state.spool.len();
            }
            return Ok(attr);
        }
        let path = self.registry.path_for_id(id)?;
        let resource = self.stat_path(&path).await?;
        Ok(resource_to_attr(id.clone(), &resource))
    }

    fn forget_node(&self, id: &RemoteId) {
        self.registry.forget_id(id);
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let dir_path = self.registry.path_for_id(id)?;
        let listing = propfind_resource(&self.client, &dir_path, 1, self.propfind_limit)
            .await
            .map_err(DavError::into_vfs)?;
        if listing.self_resource.kind != NodeKind::Directory {
            return Err(VfsError::NotDirectory);
        }
        let mut entries = Vec::with_capacity(listing.children.len());
        for (name, resource) in listing.children {
            let child_path = join_rel_path(&dir_path, &name)?;
            let child_id = self.registry.id_for_path(&child_path)?;
            entries.push(DirEntry {
                name,
                attr: resource_to_attr(child_id, &resource),
            });
        }
        Ok(entries)
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let known_size = if let Some(write_arc) = self.active_write_for_node(id)? {
            let state = write_arc.lock().await;
            Some(if state.backed_by_remote_copy {
                state.base_attr.size
            } else {
                state.spool.len()
            })
        } else {
            let path = self.registry.path_for_id(id)?;
            let resource = self.stat_path(&path).await?;
            if resource.kind == NodeKind::Directory {
                return Err(VfsError::IsDirectory);
            }
            Some(resource.size)
        };
        let mut handles = self.lock_handles()?;
        let handle = ReadHandle(handles.alloc_id()?);
        handles.reads.insert(
            handle,
            Arc::new(AsyncMutex::new(ReadState {
                node_id: id.clone(),
                known_size,
                cache: ReadAheadBuffer {
                    generation: self.current_write_generation(),
                    ..ReadAheadBuffer::default()
                },
            })),
        );
        Ok(handle)
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        let requested = usize::try_from(size).unwrap_or(usize::MAX);
        if requested == 0 {
            return Ok(Bytes::new());
        }
        let read_arc = self.read_state(handle)?;
        let mut read_state = read_arc.lock().await;
        if let Some(write_arc) = self.active_write_for_node(&read_state.node_id)? {
            let write_state = write_arc.lock().await;
            if !write_state.backed_by_remote_copy {
                return write_state
                    .spool
                    .read_at(offset, requested)
                    .map(Bytes::from);
            }
        }
        let generation = self.current_write_generation();
        if let Some(cached) = read_state.cache.slice(offset, requested, generation) {
            return Ok(cached);
        }
        if read_state.cache.generation != generation {
            read_state.known_size = None;
        }
        let path = self.registry.path_for_id(&read_state.node_id)?;
        let url = self.client.request_url(&path, false)?;
        let fetch_len = u64::from(size).max(READ_AHEAD_BYTES);
        let end = compute_range_end(offset, fetch_len, read_state.known_size);
        let fetched = self
            .client
            .run_blocking(move |client| fetch_range(client, &url, offset, end, fetch_len))
            .await
            .map_err(DavError::into_vfs)?;
        if let Some(total) = fetched.total_size {
            read_state.known_size = Some(total);
        }
        let returned_len = requested.min(fetched.data.len());
        let reply = Bytes::copy_from_slice(&fetched.data[..returned_len]);
        read_state.cache = ReadAheadBuffer {
            start: fetched.start,
            data: fetched.data,
            eof: fetched.eof,
            generation,
        };
        Ok(reply)
    }

    async fn open_write(
        &self,
        id: &RemoteId,
        flags: u32,
    ) -> VfsResult<spiral_vfs_fuse::WriteHandle> {
        let path = self.registry.path_for_id(id)?;
        let resource = self.stat_path(&path).await?;
        let truncate = (flags.cast_signed() & libc::O_TRUNC) != 0;
        let (_, handle) = self
            .stage_existing_file(id, &path, &resource, truncate)
            .await?;
        Ok(handle)
    }

    async fn write(
        &self,
        handle: spiral_vfs_fuse::WriteHandle,
        offset: u64,
        data: Bytes,
    ) -> VfsResult<u32> {
        let write_arc = self.write_state(handle)?;
        let mut state = write_arc.lock().await;
        self.materialize_remote_copy(&mut state).await?;
        let written = state.spool.write_at(offset, &data)?;
        state.dirty = true;
        state.has_local_edits = true;
        u32::try_from(written)
            .map_err(|_| VfsError::InvalidInput("write length overflow".to_owned()))
    }

    async fn flush(&self, handle: spiral_vfs_fuse::WriteHandle) -> VfsResult<()> {
        let write_arc = self.write_state(handle)?;
        let mut state = write_arc.lock().await;
        if !state.dirty {
            return Ok(());
        }
        let path = self.registry.path_for_id(&state.node_id)?;
        let uploaded = self.upload_spool(&path, &state.spool).await?;
        state.dirty = false;
        state.base_attr.size = uploaded;
        state.base_attr.mtime = Timestamp::from(SystemTime::now());
        self.bump_write_generation();
        Ok(())
    }

    async fn fsync(&self, handle: spiral_vfs_fuse::WriteHandle, _datasync: bool) -> VfsResult<()> {
        self.flush(handle).await
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        let mut handles = self.lock_handles()?;
        match handle {
            OpenHandle::Read(read) => {
                handles.reads.remove(&read);
            }
            OpenHandle::Write(write) => {
                handles.writes.retain(|entry| entry.handle != write);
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
    ) -> VfsResult<(NodeAttr, spiral_vfs_fuse::WriteHandle)> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let exclusive = (flags.cast_signed() & libc::O_EXCL) != 0;
        let truncate = (flags.cast_signed() & libc::O_TRUNC) != 0;
        if exclusive
            && let Some(existing) = self.registry.existing_id(&child_path)?
            && self.active_write_for_node(&existing)?.is_some()
        {
            return Err(VfsError::AlreadyExists);
        }
        if exclusive || !truncate {
            match self.stat_path(&child_path).await {
                Ok(_) if exclusive => return Err(VfsError::AlreadyExists),
                Ok(resource) => {
                    let id = self.registry.id_for_path(&child_path)?;
                    return self
                        .stage_existing_file(&id, &child_path, &resource, false)
                        .await;
                }
                Err(VfsError::NotFound) => {}
                Err(err) => return Err(err),
            }
        }
        let spool = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        let id = self.registry.id_for_path(&child_path)?;
        let now = Timestamp::from(SystemTime::now());
        let attr = NodeAttr {
            id: id.clone(),
            kind: NodeKind::File,
            size: 0,
            perm: 0o644,
            nlink: 1,
            uid: 0,
            gid: 0,
            atime: now,
            mtime: now,
            ctime: now,
        };
        let handle = self.insert_write_handle(WriteState {
            node_id: id,
            spool,
            dirty: true,
            has_local_edits: false,
            backed_by_remote_copy: false,
            base_attr: attr.clone(),
        })?;
        Ok((attr, handle))
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let Some(target_len) = attr.size else {
            return self.getattr(id).await;
        };
        if let Some(write_arc) = self.active_write_for_node(id)? {
            let mut state = write_arc.lock().await;
            if target_len == 0 {
                state.backed_by_remote_copy = false;
            } else {
                self.materialize_remote_copy(&mut state).await?;
            }
            state.spool.truncate(target_len)?;
            state.dirty = true;
            state.has_local_edits = true;
            let mut updated = state.base_attr.clone();
            updated.size = target_len;
            return Ok(updated);
        }
        let path = self.registry.path_for_id(id)?;
        let resource = self.stat_path(&path).await?;
        if resource.kind == NodeKind::Directory {
            return Err(VfsError::IsDirectory);
        }
        let mut spool = SpoolFile::open(&self.spool_dir, self.spool_config)?;
        if target_len > 0 && resource.size > 0 {
            spool = self.download_into_spool(&path, spool).await?;
        }
        spool.truncate(target_len)?;
        self.upload_spool(&path, &spool).await?;
        self.bump_write_generation();
        let mut updated = resource_to_attr(id.clone(), &resource);
        updated.size = target_len;
        updated.mtime = Timestamp::from(SystemTime::now());
        Ok(updated)
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let resource = self.stat_path(&child_path).await?;
        if resource.kind == NodeKind::Directory {
            return Err(VfsError::IsDirectory);
        }
        self.delete_remote(&child_path, false).await
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, _mode: u32) -> VfsResult<NodeAttr> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let url = self.client.request_url(&child_path, true)?;
        self.client
            .run_blocking(move |client| {
                let raw = client.send_blocking("MKCOL", &url, &[], RequestBody::Empty)?;
                let status = raw.response.status().as_u16();
                if status == 405 {
                    return Err(DavError::Vfs(VfsError::AlreadyExists));
                }
                if !(200..300).contains(&status) {
                    return Err(DavError::Vfs(map_http_status(status, "MKCOL")));
                }
                Ok(())
            })
            .await
            .map_err(DavError::into_vfs)?;
        let id = self.registry.id_for_path(&child_path)?;
        let resource = self.stat_path(&child_path).await?;
        Ok(resource_to_attr(id, &resource))
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let parent_path = self.registry.path_for_id(parent)?;
        let child_path = join_rel_path(&parent_path, name)?;
        let listing = propfind_resource(&self.client, &child_path, 1, self.propfind_limit)
            .await
            .map_err(DavError::into_vfs)?;
        if listing.self_resource.kind != NodeKind::Directory {
            return Err(VfsError::NotDirectory);
        }
        // Reject even when a server lists entries whose names were filtered out.
        if listing.has_non_self {
            return Err(VfsError::DirectoryNotEmpty);
        }
        self.delete_remote(&child_path, true).await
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
        let source_parent = self.registry.path_for_id(old_parent)?;
        let dest_parent = self.registry.path_for_id(new_parent)?;
        let source_path = join_rel_path(&source_parent, old_name)?;
        let dest_path = join_rel_path(&dest_parent, new_name)?;
        let overwrite = (flags & libc::RENAME_NOREPLACE) == 0;
        let resource = self.stat_path(&source_path).await?;
        if source_path == dest_path {
            return if overwrite {
                Ok(())
            } else {
                Err(VfsError::AlreadyExists)
            };
        }
        let is_dir = resource.kind == NodeKind::Directory;
        self.send_transfer_method("MOVE", &source_path, &dest_path, is_dir, overwrite)
            .await?;
        self.registry.rename_subtree(&source_path, &dest_path)
    }

    async fn copy_file_range(
        &self,
        src: ReadHandle,
        src_off: u64,
        dst: spiral_vfs_fuse::WriteHandle,
        dst_off: u64,
        len: u64,
    ) -> VfsResult<u64> {
        if src_off != 0 || dst_off != 0 {
            return Err(VfsError::Unsupported);
        }
        let src_node_id = self.read_state(src)?.lock().await.node_id.clone();
        if let Some(src_write) = self.active_write_for_node(&src_node_id)?
            && src_write.lock().await.dirty
        {
            return Err(VfsError::Unsupported);
        }
        let src_path = self.registry.path_for_id(&src_node_id)?;
        let src_resource = self.stat_path(&src_path).await?;
        if src_resource.kind == NodeKind::Directory {
            return Err(VfsError::IsDirectory);
        }
        if len != src_resource.size {
            return Err(VfsError::Unsupported);
        }
        let dst_arc = self.write_state(dst)?;
        let mut dst_state = dst_arc.lock().await;
        if dst_state.has_local_edits {
            return Err(VfsError::Unsupported);
        }
        let dst_path = self.registry.path_for_id(&dst_state.node_id)?;
        if src_path == dst_path {
            return Err(VfsError::Unsupported);
        }
        self.send_transfer_method("COPY", &src_path, &dst_path, false, true)
            .await?;
        dst_state.dirty = false;
        dst_state.backed_by_remote_copy = true;
        dst_state.base_attr.size = src_resource.size;
        dst_state.base_attr.mtime = Timestamp::from(SystemTime::now());
        self.bump_write_generation();
        Ok(src_resource.size)
    }
}
