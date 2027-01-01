use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use bytes::Bytes;
use smb2::msg::create::CreateAction;
use smb2::{Error as SmbError, FileTimes, ListOptions, RenameOptions};
use spiral_vfs_common::ExportEntry;
use spiral_vfs_fuse::{
    BackendCapabilities, ConnectRequest, ConnectedBackend, DirEntry, FsStats, FuseConfig, NodeAttr,
    OpenHandle, PromptChannel, ReadHandle, RemoteId, SetAttr, VfsBackend, VfsError, VfsResult,
    WorkerFactory, WriteHandle, validate_entry_name,
};
use tokio::sync::Mutex as AsyncMutex;

use crate::attr::{
    attr_from_create_response, attr_from_dir_entry, attr_from_file_info, fs_stats_from_info,
    timestamp_to_filetime, updated_readonly_attrs,
};
use crate::auth::authenticate_with_prompts;
use crate::catalog::PathCatalog;
use crate::error::{is_connection_error, map_smb_error};
use crate::io::{
    ReadAheadBuffer, ReadHandleState, WriteHandleState, WriteHealth, create_write_file, flush_file,
    open_read_file, open_write_file, query_handle_size, read_range_pipelined, truncate_path,
    write_all_at,
};
use crate::path::{
    filter_export_shares, join_relative, parse_host_target, parse_mount_target, share_relative_path,
};
use crate::session::{SessionManager, dial_and_list_exports, dial_share};

pub struct SmbWorkerFactory;

#[async_trait]
impl WorkerFactory for SmbWorkerFactory {
    type Backend = SmbBackend;

    async fn connect(
        &self,
        mut request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> Result<ConnectedBackend<Self::Backend>, VfsError> {
        let mut target = parse_mount_target(&request.uri)?;
        target.fallback_ips = std::mem::take(&mut request.resolved_addrs);
        let initial_creds = request.credentials.take();
        let (live, effective_creds) =
            authenticate_with_prompts(&request.uri, initial_creds, prompts, |creds| {
                let target_ref = &target;
                async move { dial_share(target_ref, &creds).await }
            })
            .await?;
        let backend = SmbBackend::new(SessionManager::new(target, effective_creds, live));
        Ok(ConnectedBackend {
            backend,
            events: None,
            fuse_config: FuseConfig::default(),
        })
    }

    async fn list_exports(
        &self,
        mut request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> Result<Vec<ExportEntry>, VfsError> {
        let mut host = parse_host_target(&request.uri)?;
        host.fallback_ips = std::mem::take(&mut request.resolved_addrs);
        let initial_creds = request.credentials.take();
        let (shares, _creds) =
            authenticate_with_prompts(&request.uri, initial_creds, prompts, |creds| {
                let host_ref = &host;
                async move { dial_and_list_exports(host_ref, &creds).await }
            })
            .await?;
        Ok(filter_export_shares(&host.host_uri, shares))
    }
}

pub struct SmbBackend {
    sessions: SessionManager,
    catalog: Mutex<PathCatalog>,
    next_handle: AtomicU64,
    write_generation: AtomicU64,
    copy_range_supported: AtomicBool,
    reads: Mutex<HashMap<ReadHandle, Arc<AsyncMutex<ReadHandleState>>>>,
    writes: Mutex<HashMap<WriteHandle, Arc<AsyncMutex<WriteHandleState>>>>,
}

impl SmbBackend {
    pub fn new(sessions: SessionManager) -> Self {
        Self {
            sessions,
            catalog: Mutex::new(PathCatalog::new()),
            next_handle: AtomicU64::new(1),
            write_generation: AtomicU64::new(0),
            copy_range_supported: AtomicBool::new(true),
            reads: Mutex::new(HashMap::new()),
            writes: Mutex::new(HashMap::new()),
        }
    }

    fn alloc_handle_id(&self) -> VfsResult<u64> {
        let id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        if id == 0 {
            return Err(VfsError::Io("SMB handle table exhausted".to_owned()));
        }
        Ok(id)
    }

    fn lock_catalog(&self) -> VfsResult<MutexGuard<'_, PathCatalog>> {
        self.catalog
            .lock()
            .map_err(|_| VfsError::Io("SMB path catalog lock poisoned".to_owned()))
    }

    fn read_entry(&self, handle: ReadHandle) -> VfsResult<Arc<AsyncMutex<ReadHandleState>>> {
        self.reads
            .lock()
            .map_err(|_| VfsError::Io("SMB read handle table lock poisoned".to_owned()))?
            .get(&handle)
            .cloned()
            .ok_or_else(|| VfsError::InvalidInput(format!("unknown read handle {}", handle.0)))
    }

    fn write_entry(&self, handle: WriteHandle) -> VfsResult<Arc<AsyncMutex<WriteHandleState>>> {
        self.writes
            .lock()
            .map_err(|_| VfsError::Io("SMB write handle table lock poisoned".to_owned()))?
            .get(&handle)
            .cloned()
            .ok_or_else(|| VfsError::InvalidInput(format!("unknown write handle {}", handle.0)))
    }

    fn to_share_path(&self, mount_rel: &str) -> VfsResult<String> {
        share_relative_path(&self.sessions.target().base_prefix, mount_rel)
    }

    fn server_name(&self) -> &str {
        &self.sessions.target().server_name
    }

    fn bump_write_generation(&self) {
        self.write_generation.fetch_add(1, Ordering::Release);
    }

    fn insert_write_handle(&self, state: WriteHandleState) -> VfsResult<WriteHandle> {
        let handle = WriteHandle(self.alloc_handle_id()?);
        self.writes
            .lock()
            .map_err(|_| VfsError::Io("SMB write handle table lock poisoned".to_owned()))?
            .insert(handle, Arc::new(AsyncMutex::new(state)));
        Ok(handle)
    }

    async fn reopen_read_handle(&self, state: &mut ReadHandleState) -> VfsResult<()> {
        let refreshed = self.sessions.reconnect(state.epoch).await?;
        let mount_rel = self.lock_catalog()?.path_for(&state.node_id)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let mut conn = refreshed.conn.clone();
        let (_, identity) = refreshed
            .tree
            .stat_with_identity(&mut conn, &share_rel)
            .await
            .map_err(|err| map_smb_error(&err))?;
        let new_index = identity.map(|item| item.index_number);
        if let (Some(previous), Some(current)) = (state.index_number, new_index)
            && previous != current
        {
            return Err(VfsError::Stale);
        }
        let file_id = open_read_file(&refreshed, self.server_name(), &share_rel)
            .await
            .map_err(|err| map_smb_error(&err))?;
        state.conn = refreshed.conn.clone();
        state.tree = Arc::clone(&refreshed.tree);
        state.file_id = file_id;
        state.epoch = refreshed.epoch;
        state.max_read_size = refreshed.max_read_size;
        state.index_number = new_index.or(state.index_number);
        state.resume_key = None;
        state.read_ahead.clear_slice();
        Ok(())
    }
}

#[async_trait]
impl VfsBackend for SmbBackend {
    fn root_id(&self) -> RemoteId {
        PathCatalog::root_id()
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            can_copy_range: self.copy_range_supported.load(Ordering::Acquire),
            has_random_write: true,
            has_xattrs: false,
            is_read_only: false,
        }
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        let info = self
            .sessions
            .run_idempotent(|session| async move {
                let mut conn = session.conn.clone();
                session.tree.fs_info(&mut conn).await
            })
            .await?;
        Ok(fs_stats_from_info(&info))
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        let mount_rel = self.lock_catalog()?.child_path(parent, name)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let (info, identity) = self
            .sessions
            .run_idempotent(|session| {
                let path = share_rel.clone();
                async move {
                    let mut conn = session.conn.clone();
                    session.tree.stat_with_identity(&mut conn, &path).await
                }
            })
            .await?;
        let id = self.lock_catalog()?.register(
            &mount_rel,
            identity.map(|item| item.index_number),
            false,
        )?;
        Ok(attr_from_file_info(id, &info))
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        let mount_rel = self.lock_catalog()?.path_for(id)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let (info, _) = self
            .sessions
            .run_idempotent(|session| {
                let path = share_rel.clone();
                async move {
                    let mut conn = session.conn.clone();
                    session.tree.stat_with_identity(&mut conn, &path).await
                }
            })
            .await?;
        Ok(attr_from_file_info(id.clone(), &info))
    }

    fn forget_node(&self, id: &RemoteId) {
        if let Ok(mut catalog) = self.catalog.lock() {
            catalog.forget_id(id);
        }
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let mount_rel = self.lock_catalog()?.path_for(id)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let options = ListOptions::new().index_numbers(true);
        let raw_entries = self
            .sessions
            .run_idempotent(|session| {
                let path = share_rel.clone();
                async move {
                    let mut conn = session.conn.clone();
                    session
                        .tree
                        .list_directory_with(&mut conn, &path, options)
                        .await
                }
            })
            .await?;
        let mut catalog = self.lock_catalog()?;
        let mut entries = Vec::with_capacity(raw_entries.len());
        for entry in raw_entries {
            if validate_entry_name(&entry.name).is_err() || entry.name.contains('\\') {
                continue;
            }
            let child_rel = join_relative(&mount_rel, &entry.name)?;
            let child_id = catalog.register(&child_rel, entry.index_number, true)?;
            entries.push(DirEntry {
                attr: attr_from_dir_entry(child_id, &entry),
                name: entry.name,
            });
        }
        Ok(entries)
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let mount_rel = self.lock_catalog()?.path_for(id)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let server_name = self.server_name().to_owned();
        let (session, file_id, index_number) = self
            .sessions
            .run_idempotent(|session| {
                let path = share_rel.clone();
                let server = server_name.clone();
                async move {
                    let mut conn = session.conn.clone();
                    let (_, identity) = session.tree.stat_with_identity(&mut conn, &path).await?;
                    let file_id = open_read_file(&session, &server, &path).await?;
                    Ok((session, file_id, identity.map(|item| item.index_number)))
                }
            })
            .await?;
        let state = ReadHandleState {
            node_id: id.clone(),
            index_number,
            conn: session.conn.clone(),
            tree: Arc::clone(&session.tree),
            file_id,
            epoch: session.epoch,
            max_read_size: session.max_read_size,
            resume_key: None,
            read_ahead: ReadAheadBuffer::default(),
        };
        let handle = ReadHandle(self.alloc_handle_id()?);
        self.reads
            .lock()
            .map_err(|_| VfsError::Io("SMB read handle table lock poisoned".to_owned()))?
            .insert(handle, Arc::new(AsyncMutex::new(state)));
        Ok(handle)
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        if size == 0 {
            return Ok(Bytes::new());
        }
        let entry = self.read_entry(handle)?;
        let mut state = entry.lock().await;
        let write_gen = self.write_generation.load(Ordering::Acquire);
        if let Some(cached) = state.read_ahead.try_serve(offset, size, write_gen) {
            return Ok(cached);
        }
        if state.epoch != self.sessions.current_epoch() || state.conn.is_disconnected() {
            self.reopen_read_handle(&mut state).await?;
        }
        let fetch_len = state.read_ahead.fetch_len(offset, size, write_gen);
        let outcome = read_range_pipelined(
            &state.conn,
            &state.tree,
            state.file_id,
            state.max_read_size,
            offset,
            fetch_len,
        )
        .await;
        let (data, eof) = match outcome {
            Ok(fetched) => fetched,
            Err(err) if is_connection_error(&err) => {
                self.reopen_read_handle(&mut state).await?;
                read_range_pipelined(
                    &state.conn,
                    &state.tree,
                    state.file_id,
                    state.max_read_size,
                    offset,
                    fetch_len,
                )
                .await
                .map_err(|retry| map_smb_error(&retry))?
            }
            Err(err) => return Err(map_smb_error(&err)),
        };
        Ok(state
            .read_ahead
            .record_fetch(offset, data, eof, size, write_gen))
    }

    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle> {
        let mount_rel = self.lock_catalog()?.path_for(id)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let session = self.sessions.current_connected().await?;
        let (resp, can_copy_dest) =
            open_write_file(&session, self.server_name(), &share_rel, flags)
                .await
                .map_err(|err| map_smb_error(&err))?;
        let truncated = (flags.cast_signed() & libc::O_TRUNC) != 0;
        if truncated {
            self.bump_write_generation();
        }
        self.insert_write_handle(WriteHandleState {
            conn: session.conn.clone(),
            tree: Arc::clone(&session.tree),
            file_id: resp.file_id,
            max_write_size: session.max_write_size,
            health: WriteHealth::new(session.epoch, truncated),
            can_copy_dest,
        })
    }

    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32> {
        let entry = self.write_entry(handle)?;
        let mut state = entry.lock().await;
        state.health.ensure_usable(self.sessions.current_epoch())?;
        if data.is_empty() {
            return Ok(0);
        }
        state.health.dirty = true;
        self.bump_write_generation();
        write_all_at(
            &state.conn,
            &state.tree,
            state.file_id,
            state.max_write_size,
            offset,
            &data,
        )
        .await
        .map_err(|err| state.health.record_failure(&err))
    }

    async fn flush(&self, handle: WriteHandle) -> VfsResult<()> {
        let entry = self.write_entry(handle)?;
        let mut state = entry.lock().await;
        if !state.health.needs_flush() {
            return Ok(());
        }
        state.health.ensure_usable(self.sessions.current_epoch())?;
        flush_file(&state.conn, &state.tree, state.file_id)
            .await
            .map_err(|err| state.health.record_failure(&err))?;
        state.health.dirty = false;
        Ok(())
    }

    async fn fsync(&self, handle: WriteHandle, _datasync: bool) -> VfsResult<()> {
        let entry = self.write_entry(handle)?;
        let mut state = entry.lock().await;
        state.health.ensure_usable(self.sessions.current_epoch())?;
        flush_file(&state.conn, &state.tree, state.file_id)
            .await
            .map_err(|err| state.health.record_failure(&err))?;
        state.health.dirty = false;
        Ok(())
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        let current_epoch = self.sessions.current_epoch();
        match handle {
            OpenHandle::Read(read) => {
                let removed = self
                    .reads
                    .lock()
                    .map_err(|_| VfsError::Io("SMB read handle table lock poisoned".to_owned()))?
                    .remove(&read);
                let Some(entry) = removed else {
                    return Ok(());
                };
                let state = entry.lock().await;
                close_if_live(
                    &state.conn,
                    &state.tree,
                    state.file_id,
                    state.epoch,
                    current_epoch,
                )
                .await
            }
            OpenHandle::Write(write) => {
                let removed = self
                    .writes
                    .lock()
                    .map_err(|_| VfsError::Io("SMB write handle table lock poisoned".to_owned()))?
                    .remove(&write);
                let Some(entry) = removed else {
                    return Ok(());
                };
                let state = entry.lock().await;
                if state.health.invalidated {
                    return Ok(());
                }
                close_if_live(
                    &state.conn,
                    &state.tree,
                    state.file_id,
                    state.health.epoch,
                    current_epoch,
                )
                .await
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
        let parent_rel = self.lock_catalog()?.path_for(parent)?;
        let mount_rel = join_relative(&parent_rel, name)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let session = self.sessions.current_connected().await?;
        let (resp, can_copy_dest) =
            create_write_file(&session, self.server_name(), &share_rel, mode, flags)
                .await
                .map_err(|err| map_smb_error(&err))?;
        self.bump_write_generation();
        let id = if resp.create_action == CreateAction::FileCreated {
            self.lock_catalog()?.register_created(&mount_rel)?
        } else {
            self.lock_catalog()?.register(&mount_rel, None, false)?
        };
        let attr = attr_from_create_response(id, &resp);
        let handle = self.insert_write_handle(WriteHandleState {
            conn: session.conn.clone(),
            tree: Arc::clone(&session.tree),
            file_id: resp.file_id,
            max_write_size: session.max_write_size,
            health: WriteHealth::new(session.epoch, true),
            can_copy_dest,
        })?;
        Ok((attr, handle))
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let mount_rel = self.lock_catalog()?.path_for(id)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let session = self.sessions.current_connected().await?;
        if let Some(size) = attr.size {
            truncate_path(&session, self.server_name(), &share_rel, size)
                .await
                .map_err(|err| map_smb_error(&err))?;
            self.bump_write_generation();
        }
        if let Some(times) = build_file_times(&session, &share_rel, attr).await? {
            let mut conn = session.conn.clone();
            session
                .tree
                .set_times(&mut conn, &share_rel, times)
                .await
                .map_err(|err| map_smb_error(&err))?;
        }
        self.getattr(id).await
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let mount_rel = self.lock_catalog()?.child_path(parent, name)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let session = self.sessions.current_connected().await?;
        let mut conn = session.conn.clone();
        session
            .tree
            .delete_file(&mut conn, &share_rel)
            .await
            .map_err(|err| map_smb_error(&err))?;
        self.lock_catalog()?.remove_child(parent, name)
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, _mode: u32) -> VfsResult<NodeAttr> {
        let parent_rel = self.lock_catalog()?.path_for(parent)?;
        let mount_rel = join_relative(&parent_rel, name)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let session = self.sessions.current_connected().await?;
        let mut conn = session.conn.clone();
        session
            .tree
            .create_directory(&mut conn, &share_rel)
            .await
            .map_err(|err| map_smb_error(&err))?;
        let (info, identity) = session
            .tree
            .stat_with_identity(&mut conn, &share_rel)
            .await
            .map_err(|err| map_smb_error(&err))?;
        let id = self.lock_catalog()?.register(
            &mount_rel,
            identity.map(|item| item.index_number),
            true,
        )?;
        Ok(attr_from_file_info(id, &info))
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let mount_rel = self.lock_catalog()?.child_path(parent, name)?;
        let share_rel = self.to_share_path(&mount_rel)?;
        let session = self.sessions.current_connected().await?;
        let mut conn = session.conn.clone();
        session
            .tree
            .delete_directory(&mut conn, &share_rel)
            .await
            .map_err(|err| map_smb_error(&err))?;
        self.lock_catalog()?.remove_child(parent, name)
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
        let (old_rel, new_rel) = {
            let catalog = self.lock_catalog()?;
            let source = catalog.child_path(old_parent, old_name)?;
            let target_parent = catalog.path_for(new_parent)?;
            let target = join_relative(&target_parent, new_name)?;
            (source, target)
        };
        let old_share = self.to_share_path(&old_rel)?;
        let new_share = self.to_share_path(&new_rel)?;
        let replace_if_exists = (flags & libc::RENAME_NOREPLACE) == 0;
        let session = self.sessions.current_connected().await?;
        let mut conn = session.conn.clone();
        session
            .tree
            .rename_with(
                &mut conn,
                &old_share,
                &new_share,
                RenameOptions::new().replace_if_exists(replace_if_exists),
            )
            .await
            .map_err(|err| map_smb_error(&err))?;
        self.lock_catalog()?.rename_path(&old_rel, &new_rel);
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
        if len == 0 {
            return Ok(0);
        }
        if !self.copy_range_supported.load(Ordering::Acquire) {
            return Err(VfsError::Unsupported);
        }
        let src_entry = self.read_entry(src)?;
        let dst_entry = self.write_entry(dst)?;
        let mut src_state = src_entry.lock().await;
        if src_state.epoch != self.sessions.current_epoch() || src_state.conn.is_disconnected() {
            self.reopen_read_handle(&mut src_state).await?;
        }
        let mut dst_state = dst_entry.lock().await;
        let current_epoch = self.sessions.current_epoch();
        dst_state.health.ensure_usable(current_epoch)?;
        if !dst_state.can_copy_dest || src_state.tree.tree_id != dst_state.tree.tree_id {
            return Err(VfsError::Unsupported);
        }
        let src_size = query_handle_size(&src_state.conn, &src_state.tree, src_state.file_id)
            .await
            .map_err(|err| map_smb_error(&err))?;
        if src_off >= src_size {
            return Ok(0);
        }
        let copy_len = len.min(src_size - src_off);
        let resume_key = self
            .ensure_resume_key(&mut src_state, &mut dst_state)
            .await?;
        dst_state.health.dirty = true;
        self.bump_write_generation();
        let mut dst_conn = dst_state.conn.clone();
        dst_state
            .tree
            .server_side_copy_range(
                &mut dst_conn,
                dst_state.file_id,
                &resume_key,
                src_off,
                dst_off,
                copy_len,
            )
            .await
            .map_err(|err| self.map_copy_error(&mut dst_state, &err))
    }
}

impl SmbBackend {
    async fn ensure_resume_key(
        &self,
        src_state: &mut ReadHandleState,
        dst_state: &mut WriteHandleState,
    ) -> VfsResult<smb2::ResumeKey> {
        if let Some(key) = src_state.resume_key {
            return Ok(key);
        }
        let mut src_conn = src_state.conn.clone();
        let key = src_state
            .tree
            .request_resume_key(&mut src_conn, src_state.file_id)
            .await
            .map_err(|err| self.map_copy_error(dst_state, &err))?;
        src_state.resume_key = Some(key);
        Ok(key)
    }

    fn map_copy_error(&self, dst_state: &mut WriteHandleState, err: &SmbError) -> VfsError {
        let mapped = dst_state.health.record_failure(err);
        if mapped == VfsError::Unsupported {
            self.copy_range_supported.store(false, Ordering::Release);
        }
        mapped
    }
}

async fn build_file_times(
    session: &crate::session::LiveSession,
    share_rel: &str,
    attr: SetAttr,
) -> VfsResult<Option<FileTimes>> {
    let mut times = FileTimes::new();
    let mut changed = false;
    if let Some(atime) = attr.atime {
        times = times.set_accessed(timestamp_to_filetime(atime)?);
        changed = true;
    }
    if let Some(mtime) = attr.mtime {
        times = times.set_modified(timestamp_to_filetime(mtime)?);
        changed = true;
    }
    if let Some(ctime) = attr.ctime {
        times = times.set_changed(timestamp_to_filetime(ctime)?);
        changed = true;
    }
    if let Some(mode) = attr.mode {
        let mut conn = session.conn.clone();
        let info = session
            .tree
            .stat(&mut conn, share_rel)
            .await
            .map_err(|err| map_smb_error(&err))?;
        if let Some(updated) = updated_readonly_attrs(info.attributes, mode) {
            times = times.set_attributes(updated);
            changed = true;
        }
    }
    Ok(changed.then_some(times))
}

async fn close_if_live(
    conn: &smb2::client::Connection,
    tree: &smb2::Tree,
    file_id: smb2::types::FileId,
    handle_epoch: u64,
    current_epoch: u64,
) -> VfsResult<()> {
    if handle_epoch != current_epoch || conn.is_disconnected() {
        return Ok(());
    }
    let mut handle_conn = conn.clone();
    match tree.close_handle(&mut handle_conn, file_id).await {
        Ok(()) | Err(SmbError::HandleInvalidated { .. }) => Ok(()),
        Err(err) => Err(map_smb_error(&err)),
    }
}
