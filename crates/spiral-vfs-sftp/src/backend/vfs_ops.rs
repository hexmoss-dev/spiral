use async_trait::async_trait;
use bytes::Bytes;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use spiral_vfs_fuse::{
    BackendCapabilities, DirEntry, FsStats, NodeAttr, OpenHandle, ReadHandle, RemoteId, SetAttr,
    VfsBackend, VfsError, VfsResult, WriteHandle, validate_entry_name,
};
use tracing::{debug, warn};

use super::protocol::{
    CopyDataExtension, build_set_attributes, close_quietly, convert_node_attr, convert_statvfs,
    disambiguate_exists_error, file_kind, posix_to_sftp_open_flags, read_all_dir_entries,
    send_copy_data, stat_created_file,
};
use super::{MODE_PERM_MASK, ReadHandleState, SftpBackend, WriteHandleState};
use crate::error::{is_transport_sftp_error, map_sftp_error};
use crate::path::{PathTable, join_child_str};

#[async_trait]
impl VfsBackend for SftpBackend {
    fn root_id(&self) -> RemoteId {
        PathTable::root_id()
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            can_copy_range: self.can_copy_range,
            has_random_write: true,
            has_xattrs: false,
            is_read_only: false,
        }
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        let root = self.root_path.clone();
        let stats = self
            .run_idempotent(|session| {
                let path = root.clone();
                async move {
                    if !session.extensions.statvfs {
                        return Err(SftpError::Status(russh_sftp::protocol::Status {
                            id: 0,
                            status_code: StatusCode::OpUnsupported,
                            error_message: "statvfs extension unavailable".into(),
                            language_tag: String::new(),
                        }));
                    }
                    session.sftp.statvfs(path).await
                }
            })
            .await?;
        Ok(convert_statvfs(&stats))
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        let path = self.child_path_for(parent, name)?;
        let attrs = self
            .run_idempotent(|session| {
                let target = path.clone();
                async move { session.sftp.lstat(target).await }
            })
            .await?;
        let id = self.intern_path(path)?;
        convert_node_attr(id, &attrs.attrs)
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        let path = self.path_for(id)?;
        let attrs = self
            .run_idempotent(|session| {
                let target = path.clone();
                async move { session.sftp.lstat(target).await }
            })
            .await?;
        convert_node_attr(id.clone(), &attrs.attrs)
    }

    async fn readlink(&self, id: &RemoteId) -> VfsResult<Bytes> {
        let path = self.path_for(id)?;
        self.run_idempotent(|session| {
            let target = path.clone();
            async move {
                let name = session.sftp.readlink(target).await?;
                name.files
                    .into_iter()
                    .next()
                    .map(|file| Bytes::from(file.filename.into_bytes()))
                    .ok_or_else(|| SftpError::UnexpectedBehavior("empty readlink response".into()))
            }
        })
        .await
    }

    fn forget_node(&self, id: &RemoteId) {
        if let Ok(mut paths) = self.paths.lock() {
            paths.forget_id(id);
        }
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let dir_path = self.path_for(id)?;
        let raw_files = self
            .run_idempotent(|session| {
                let target = dir_path.clone();
                async move { read_all_dir_entries(&session.sftp, &target).await }
            })
            .await?;
        let mut entries = Vec::with_capacity(raw_files.len());
        for file in raw_files {
            let name = file.filename.as_str();
            if name == "." || name == ".." {
                continue;
            }
            if validate_entry_name(name).is_err() {
                warn!(dir = %dir_path, ?name, "skipping unsafe SFTP directory entry name");
                continue;
            }
            let child_path = join_child_str(&dir_path, name);
            if matches!(file_kind(&file.attrs), Err(VfsError::Unsupported)) {
                debug!(path = %child_path, "skipping special SFTP directory entry");
                continue;
            }
            let child_id = self.intern_path(child_path)?;
            entries.push(DirEntry {
                name: name.to_owned(),
                attr: convert_node_attr(child_id, &file.attrs)?,
            });
        }
        Ok(entries)
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let path = self.path_for(id)?;
        let (generation, remote) = self
            .run_idempotent(|session| {
                let target = path.clone();
                async move {
                    let opened = session
                        .sftp
                        .open(target, OpenFlags::READ, FileAttributes::empty())
                        .await?;
                    Ok((session.generation, opened.handle))
                }
            })
            .await?;
        let mut table = self.handles.lock().await;
        Ok(table.insert_read(ReadHandleState {
            path,
            generation,
            remote,
        }))
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        if size == 0 {
            return Ok(Bytes::new());
        }
        self.read_into_buffer(handle, offset, size).await
    }

    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle> {
        let path = self.path_for(id)?;
        let open_flags = posix_to_sftp_open_flags(flags);
        let session = self.active_or_reconnected().await?;
        let remote = session
            .sftp
            .open(path.as_str(), open_flags, FileAttributes::empty())
            .await
            .map_err(|err| map_sftp_error(&err))?
            .handle;
        let mut table = self.handles.lock().await;
        Ok(table.insert_write(WriteHandleState {
            path,
            generation: session.generation,
            remote,
            open_flags,
            dirty: false,
            invalidated: false,
        }))
    }

    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32> {
        let total = u32::try_from(data.len())
            .map_err(|_| VfsError::InvalidInput("write too large".into()))?;
        if data.is_empty() {
            return Ok(0);
        }
        let (session, remote) = self.prepare_write_remote(handle).await?;
        self.mark_write_dirty(handle).await?;
        let max_chunk = (session.max_write_len as usize).max(1);
        let mut cursor = offset;
        for chunk in data.chunks(max_chunk) {
            let pending = match session.sftp.write_nowait(&remote, cursor, chunk) {
                Ok(pending) => pending,
                Err(err) => {
                    if is_transport_sftp_error(&err) {
                        self.invalidate_write(handle).await;
                    }
                    return Err(map_sftp_error(&err));
                }
            };
            if let Err(err) = pending.await {
                if is_transport_sftp_error(&err) {
                    self.invalidate_write(handle).await;
                }
                return Err(map_sftp_error(&err));
            }
            cursor = cursor.saturating_add(chunk.len() as u64);
        }
        Ok(total)
    }

    async fn flush(&self, handle: WriteHandle) -> VfsResult<()> {
        let state = {
            let table = self.handles.lock().await;
            table
                .writes
                .get(&handle.0)
                .cloned()
                .ok_or(VfsError::Stale)?
        };
        if state.invalidated {
            return Err(VfsError::Stale);
        }
        let session = self.current_session()?;
        if state.generation != session.generation || session.ssh.is_closed() {
            self.invalidate_write(handle).await;
            if state.dirty {
                return Err(VfsError::Stale);
            }
        }
        Ok(())
    }

    async fn fsync(&self, handle: WriteHandle, _datasync: bool) -> VfsResult<()> {
        let (session, remote) = self.prepare_write_remote(handle).await?;
        if !session.extensions.fsync {
            return Err(VfsError::Unsupported);
        }
        if let Err(err) = session.sftp.fsync(remote).await {
            if is_transport_sftp_error(&err) {
                self.invalidate_write(handle).await;
            }
            return Err(map_sftp_error(&err));
        }
        Ok(())
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        let session = self.current_session()?;
        match handle {
            OpenHandle::Read(read_handle) => {
                let removed = self.handles.lock().await.reads.remove(&read_handle.0);
                if let Some(entry) = removed
                    && entry.generation == session.generation
                    && !session.ssh.is_closed()
                {
                    close_quietly(&session.sftp, entry.remote).await;
                }
                Ok(())
            }
            OpenHandle::Write(write_handle) => {
                let removed = self.handles.lock().await.writes.remove(&write_handle.0);
                let Some(entry) = removed else {
                    return Ok(());
                };
                if entry.generation != session.generation || session.ssh.is_closed() {
                    return if entry.dirty {
                        Err(VfsError::Stale)
                    } else {
                        Ok(())
                    };
                }
                session
                    .sftp
                    .close(entry.remote)
                    .await
                    .map(|_| ())
                    .map_err(|err| map_sftp_error(&err))
            }
        }
    }

    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        mode: u32,
        flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)> {
        let path = self.child_path_for(parent, name)?;
        let open_flags = posix_to_sftp_open_flags(flags) | OpenFlags::CREATE | OpenFlags::WRITE;
        let create_attrs = FileAttributes {
            permissions: Some(mode & MODE_PERM_MASK),
            ..FileAttributes::default()
        };
        let session = self.active_or_reconnected().await?;
        let remote = session
            .sftp
            .open(path.as_str(), open_flags, create_attrs)
            .await
            .map_err(|err| map_sftp_error(&err))?
            .handle;
        let raw_attrs = match stat_created_file(&session.sftp, &remote, &path).await {
            Ok(attrs) if file_kind(&attrs).is_ok() => attrs,
            Ok(_) => {
                close_quietly(&session.sftp, remote).await;
                return Err(VfsError::Unsupported);
            }
            Err(err) => {
                close_quietly(&session.sftp, remote).await;
                return Err(err);
            }
        };
        let id = self.allocate_fresh_path(path.clone())?;
        let node_attr = convert_node_attr(id, &raw_attrs)?;
        let mut table = self.handles.lock().await;
        let handle = table.insert_write(WriteHandleState {
            path,
            generation: session.generation,
            remote,
            open_flags,
            dirty: false,
            invalidated: false,
        });
        Ok((node_attr, handle))
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let path = self.path_for(id)?;
        let session = self.active_or_reconnected().await?;
        let needs_existing = (attr.uid.is_some() != attr.gid.is_some())
            || (attr.atime.is_some() != attr.mtime.is_some());
        let existing = if needs_existing {
            Some(
                session
                    .sftp
                    .lstat(path.as_str())
                    .await
                    .map_err(|err| map_sftp_error(&err))?
                    .attrs,
            )
        } else {
            None
        };
        if let Some(sftp_attrs) = build_set_attributes(attr, existing.as_ref())? {
            session
                .sftp
                .setstat(path.as_str(), sftp_attrs)
                .await
                .map_err(|err| map_sftp_error(&err))?;
        }
        let refreshed = session
            .sftp
            .lstat(path.as_str())
            .await
            .map_err(|err| map_sftp_error(&err))?;
        convert_node_attr(id.clone(), &refreshed.attrs)
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let path = self.child_path_for(parent, name)?;
        let session = self.active_or_reconnected().await?;
        session
            .sftp
            .remove(path.as_str())
            .await
            .map_err(|err| map_sftp_error(&err))?;
        self.remove_cached_path(&path)
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, mode: u32) -> VfsResult<NodeAttr> {
        let path = self.child_path_for(parent, name)?;
        let attrs = FileAttributes {
            permissions: Some(mode & MODE_PERM_MASK),
            ..FileAttributes::default()
        };
        let session = self.active_or_reconnected().await?;
        if let Err(err) = session.sftp.mkdir(path.as_str(), attrs).await {
            return Err(disambiguate_exists_error(&session.sftp, &path, &err).await);
        }
        let created = session
            .sftp
            .lstat(path.as_str())
            .await
            .map_err(|err| map_sftp_error(&err))?;
        let id = self.allocate_fresh_path(path)?;
        convert_node_attr(id, &created.attrs)
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let path = self.child_path_for(parent, name)?;
        let session = self.active_or_reconnected().await?;
        session
            .sftp
            .rmdir(path.as_str())
            .await
            .map_err(|err| map_sftp_error(&err))?;
        self.remove_cached_path(&path)
    }

    async fn rename(
        &self,
        old_parent: &RemoteId,
        old_name: &str,
        new_parent: &RemoteId,
        new_name: &str,
        flags: u32,
    ) -> VfsResult<()> {
        let allowed_mask = libc::RENAME_NOREPLACE;
        if flags & !allowed_mask != 0 {
            return Err(VfsError::Unsupported);
        }
        let old_path = self.child_path_for(old_parent, old_name)?;
        let new_path = self.child_path_for(new_parent, new_name)?;
        let noreplace = flags & libc::RENAME_NOREPLACE != 0;
        let session = self.active_or_reconnected().await?;
        let outcome = if !noreplace && session.extensions.posix_rename {
            session
                .sftp
                .posix_rename(old_path.as_str(), new_path.as_str())
                .await
        } else {
            session
                .sftp
                .rename(old_path.as_str(), new_path.as_str())
                .await
        };
        if let Err(err) = outcome {
            return Err(disambiguate_exists_error(&session.sftp, &new_path, &err).await);
        }
        self.rename_cached_path(&old_path, &new_path)?;
        self.handles.lock().await.remap_paths(&old_path, &new_path);
        Ok(())
    }

    async fn copy_file_range(
        &self,
        src: ReadHandle,
        src_off: u64,
        dst: WriteHandle,
        dst_off: u64,
        len: u64,
    ) -> VfsResult<u64> {
        let (session, dst_remote) = self.prepare_write_remote(dst).await?;
        if !session.extensions.copy_data {
            return Err(VfsError::Unsupported);
        }
        if len == 0 {
            return Ok(0);
        }
        let src_remote = self.resolve_read_remote(src, &session).await?;
        let src_size = session
            .sftp
            .fstat(src_remote.clone())
            .await
            .map_err(|err| map_sftp_error(&err))?
            .attrs
            .size
            .unwrap_or(0);
        let copy_len = src_size.saturating_sub(src_off).min(len);
        if copy_len == 0 {
            return Ok(0);
        }
        self.mark_write_dirty(dst).await?;
        let request = CopyDataExtension {
            read_from_handle: src_remote,
            read_from_offset: src_off,
            read_data_length: copy_len,
            write_to_handle: dst_remote,
            write_to_offset: dst_off,
        };
        match send_copy_data(&session.sftp, &request, copy_len).await {
            Ok(copied) => Ok(copied),
            Err((err, transport_lost)) => {
                if transport_lost {
                    self.invalidate_write(dst).await;
                }
                Err(err)
            }
        }
    }
}
