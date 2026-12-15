use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use russh::client::Handle;
use russh::keys::PublicKey;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::rawsession::Limits;
use russh_sftp::client::{Config as SftpClientConfig, RawSftpSession};
use russh_sftp::extensions::{self, LimitsExtension, Statvfs};
use russh_sftp::protocol::{
    FileAttributes, FileType, OpenFlags, Packet, SftpHandle, StatusCode, Version,
};
use russh_sftp::ser;
use serde::Serialize;
use spiral_vfs_common::{Credentials, ExportEntry};
use spiral_vfs_fuse::{
    BackendCapabilities, BackoffConfig, ConnectRequest, ConnectedBackend, DirEntry, FsStats,
    FuseConfig, NodeAttr, NodeKind, OpenHandle, PromptChannel, ReadHandle, RemoteId, SetAttr,
    Timestamp, VfsBackend, VfsError, VfsResult, WorkerFactory, WriteHandle, reconnect_with_backoff,
    validate_entry_name,
};
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::auth::{
    AuthMaterial, ClientHandler, DEFAULT_CONNECT_TIMEOUT, PromptSink, connect_and_authenticate,
    connect_pinned_and_authenticate,
};
use crate::error::{
    is_eof_error, is_retryable_reconnect_error, is_transport_sftp_error, map_sftp_error,
    map_sftp_status, map_ssh_error,
};
use crate::path::{
    PathTable, home_dir, initial_root_path, join_child_path, join_child_str, normalize_remote_path,
    remap_renamed_path,
};
use crate::ssh_config::ResolvedTarget;

pub const COPY_DATA_EXTENSION: &str = "copy-data";
const DEFAULT_MAX_READ_LEN: u32 = 64 * 1024;
const DEFAULT_MAX_WRITE_LEN: u32 = 32 * 1024;
const MAX_CHUNK_CAP: u32 = 256 * 1024;
const MAX_SFTP_PACKET_LEN: u32 = 512 * 1024;
const PACKET_HEADER_HEADROOM: u64 = 1024;
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const FILE_TYPE_MASK: u32 = 0o17_0000;
const MODE_PERM_MASK: u32 = 0o7777;
const DEFAULT_BLOCK_SIZE: u32 = 4096;
const DEFAULT_NAME_MAX: u32 = 255;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SftpExtensions {
    pub limits: bool,
    pub statvfs: bool,
    pub posix_rename: bool,
    pub copy_data: bool,
    pub fsync: bool,
}

impl SftpExtensions {
    pub fn from_version(version: &Version) -> Self {
        Self {
            limits: version.extensions.contains_key(extensions::LIMITS),
            statvfs: version.extensions.contains_key(extensions::STATVFS),
            posix_rename: version.extensions.contains_key(extensions::POSIX_RENAME),
            copy_data: version.extensions.contains_key(COPY_DATA_EXTENSION),
            fsync: version.extensions.contains_key(extensions::FSYNC),
        }
    }
}

#[derive(Serialize)]
struct CopyDataExtension {
    read_from_handle: SftpHandle,
    read_from_offset: u64,
    read_data_length: u64,
    write_to_handle: SftpHandle,
    write_to_offset: u64,
}

struct SessionSpec {
    host: String,
    port: u16,
    host_key: PublicKey,
    auth: AuthMaterial,
    connect_timeout: Duration,
    request_timeout_secs: u64,
    backoff: BackoffConfig,
}

struct ActiveSession {
    generation: u64,
    ssh: Handle<ClientHandler>,
    sftp: Arc<RawSftpSession>,
    extensions: SftpExtensions,
    max_read_len: u32,
    max_write_len: u32,
}

#[derive(Clone)]
struct ReadHandleState {
    path: String,
    generation: u64,
    remote: SftpHandle,
}

#[derive(Clone)]
struct WriteHandleState {
    path: String,
    generation: u64,
    remote: SftpHandle,
    open_flags: OpenFlags,
    dirty: bool,
    invalidated: bool,
}

struct HandleTable {
    next_id: u64,
    reads: HashMap<u64, ReadHandleState>,
    writes: HashMap<u64, WriteHandleState>,
}

impl HandleTable {
    fn new() -> Self {
        Self {
            next_id: 1,
            reads: HashMap::new(),
            writes: HashMap::new(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn insert_read(&mut self, state: ReadHandleState) -> ReadHandle {
        let id = self.alloc_id();
        self.reads.insert(id, state);
        ReadHandle(id)
    }

    fn insert_write(&mut self, state: WriteHandleState) -> WriteHandle {
        let id = self.alloc_id();
        self.writes.insert(id, state);
        WriteHandle(id)
    }

    fn remap_paths(&mut self, old_path: &str, new_path: &str) {
        for entry in self.reads.values_mut() {
            if let Some(updated) = remap_renamed_path(&entry.path, old_path, new_path) {
                entry.path = updated;
            }
        }
        for entry in self.writes.values_mut() {
            if let Some(updated) = remap_renamed_path(&entry.path, old_path, new_path) {
                entry.path = updated;
            }
        }
    }
}

pub struct SftpFactory;

#[async_trait]
impl WorkerFactory for SftpFactory {
    type Backend = SftpBackend;

    async fn connect(
        &self,
        mut request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> Result<ConnectedBackend<Self::Backend>, VfsError> {
        let home = home_dir();
        let target = ResolvedTarget::from_uri(request.uri.clone(), home.as_deref())?;
        let credentials = request.credentials.take();
        let backend = SftpBackend::connect_target(
            &target,
            credentials,
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT_SECS,
            BackoffConfig::default(),
            prompts,
        )
        .await?;
        Ok(ConnectedBackend {
            backend,
            events: None,
            fuse_config: FuseConfig::default(),
        })
    }

    async fn list_exports(
        &self,
        _request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> Result<Vec<ExportEntry>, VfsError> {
        Err(VfsError::Unsupported)
    }
}

pub struct SftpBackend {
    root_path: String,
    can_copy_range: bool,
    spec: SessionSpec,
    session: StdRwLock<Arc<ActiveSession>>,
    reconnect_lock: Mutex<()>,
    paths: StdMutex<PathTable>,
    handles: Mutex<HandleTable>,
}

impl SftpBackend {
    pub async fn connect_target<P: PromptSink + ?Sized>(
        target: &ResolvedTarget,
        initial_credentials: Option<Credentials>,
        connect_timeout: Duration,
        request_timeout_secs: u64,
        backoff: BackoffConfig,
        prompts: &mut P,
    ) -> VfsResult<Self> {
        let connected =
            connect_and_authenticate(target, initial_credentials, connect_timeout, prompts).await?;
        let active =
            open_sftp_session(1, connected.handle, connect_timeout, request_timeout_secs).await?;
        let root_path = match initial_root_path(target.uri.path()) {
            None => resolve_home_path(&active.sftp).await?,
            Some(path) => path,
        };
        let root_attrs = active
            .sftp
            .stat(&root_path)
            .await
            .map_err(|err| map_sftp_error(&err))?;
        if file_kind(&root_attrs.attrs)? != NodeKind::Directory {
            return Err(VfsError::NotDirectory);
        }
        let can_copy_range = active.extensions.copy_data;
        let spec = SessionSpec {
            host: target.connect_host.clone(),
            port: target.port,
            host_key: connected.host_key,
            auth: connected.auth,
            connect_timeout,
            request_timeout_secs,
            backoff,
        };
        Ok(Self {
            paths: StdMutex::new(PathTable::new(root_path.clone())),
            root_path,
            can_copy_range,
            spec,
            session: StdRwLock::new(Arc::new(active)),
            reconnect_lock: Mutex::new(()),
            handles: Mutex::new(HandleTable::new()),
        })
    }

    fn path_for(&self, id: &RemoteId) -> VfsResult<String> {
        let table = self
            .paths
            .lock()
            .map_err(|_| VfsError::Io("SFTP path table lock poisoned".into()))?;
        table.path_of(id)
    }

    fn child_path_for(&self, parent: &RemoteId, name: &str) -> VfsResult<String> {
        let parent_path = self.path_for(parent)?;
        join_child_path(&parent_path, name)
    }

    fn intern_path(&self, path: String) -> VfsResult<RemoteId> {
        let mut table = self
            .paths
            .lock()
            .map_err(|_| VfsError::Io("SFTP path table lock poisoned".into()))?;
        Ok(table.intern(path))
    }

    fn allocate_fresh_path(&self, path: String) -> VfsResult<RemoteId> {
        let mut table = self
            .paths
            .lock()
            .map_err(|_| VfsError::Io("SFTP path table lock poisoned".into()))?;
        Ok(table.allocate_fresh(path))
    }

    fn remove_cached_path(&self, path: &str) -> VfsResult<()> {
        let mut table = self
            .paths
            .lock()
            .map_err(|_| VfsError::Io("SFTP path table lock poisoned".into()))?;
        table.remove(path);
        Ok(())
    }

    fn rename_cached_path(&self, old_path: &str, new_path: &str) -> VfsResult<()> {
        let mut table = self
            .paths
            .lock()
            .map_err(|_| VfsError::Io("SFTP path table lock poisoned".into()))?;
        table.rename(old_path, new_path);
        Ok(())
    }

    fn current_session(&self) -> VfsResult<Arc<ActiveSession>> {
        self.session
            .read()
            .map(|guard| Arc::clone(&guard))
            .map_err(|_| VfsError::Io("SFTP session lock poisoned".into()))
    }

    async fn active_or_reconnected(&self) -> VfsResult<Arc<ActiveSession>> {
        let current = self.current_session()?;
        if current.ssh.is_closed() {
            self.reconnect_if_stale(current.generation).await
        } else {
            Ok(current)
        }
    }

    async fn reconnect_if_stale(&self, failed_generation: u64) -> VfsResult<Arc<ActiveSession>> {
        let _guard = self.reconnect_lock.lock().await;
        let current = self.current_session()?;
        if current.generation != failed_generation && !current.ssh.is_closed() {
            return Ok(current);
        }
        let next_generation = current.generation.saturating_add(1);
        let replacement = reconnect_with_backoff(
            self.spec.backoff,
            is_retryable_reconnect_error,
            |attempt| async move {
                debug!(
                    host = %self.spec.host,
                    port = self.spec.port,
                    attempt,
                    "reconnecting idle SFTP session"
                );
                let ssh = connect_pinned_and_authenticate(
                    &self.spec.host,
                    self.spec.port,
                    &self.spec.host_key,
                    self.spec.connect_timeout,
                    &self.spec.auth,
                )
                .await?;
                open_sftp_session(
                    next_generation,
                    ssh,
                    self.spec.connect_timeout,
                    self.spec.request_timeout_secs,
                )
                .await
            },
        )
        .await?;
        let shared = Arc::new(replacement);
        let mut slot = self
            .session
            .write()
            .map_err(|_| VfsError::Io("SFTP session lock poisoned".into()))?;
        *slot = Arc::clone(&shared);
        Ok(shared)
    }

    async fn run_idempotent<T, F, Fut>(&self, mut operation: F) -> VfsResult<T>
    where
        F: FnMut(Arc<ActiveSession>) -> Fut,
        Fut: Future<Output = Result<T, SftpError>>,
    {
        let session = self.active_or_reconnected().await?;
        match operation(Arc::clone(&session)).await {
            Ok(value) => Ok(value),
            Err(err) if is_transport_sftp_error(&err) => {
                let reconnected = self.reconnect_if_stale(session.generation).await?;
                operation(reconnected)
                    .await
                    .map_err(|retry_err| map_sftp_error(&retry_err))
            }
            Err(err) => Err(map_sftp_error(&err)),
        }
    }

    async fn resolve_read_remote(
        &self,
        handle: ReadHandle,
        session: &ActiveSession,
    ) -> VfsResult<SftpHandle> {
        let state = {
            let table = self.handles.lock().await;
            table.reads.get(&handle.0).cloned().ok_or(VfsError::Stale)?
        };
        if state.generation == session.generation {
            return Ok(state.remote);
        }
        let reopened = session
            .sftp
            .open(
                state.path.as_str(),
                OpenFlags::READ,
                FileAttributes::empty(),
            )
            .await
            .map_err(|err| map_sftp_error(&err))?
            .handle;
        let outcome = {
            let mut table = self.handles.lock().await;
            match table.reads.get_mut(&handle.0) {
                Some(entry) => install_reopened(
                    &mut entry.generation,
                    &mut entry.remote,
                    session.generation,
                    &reopened,
                ),
                None => InstallOutcome::Stale,
            }
        };
        finalize_reopened(&session.sftp, reopened, outcome).await
    }

    async fn prepare_write_remote(
        &self,
        handle: WriteHandle,
    ) -> VfsResult<(Arc<ActiveSession>, SftpHandle)> {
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
        if state.generation == session.generation && !session.ssh.is_closed() {
            return Ok((session, state.remote));
        }
        if state.dirty || state.open_flags.contains(OpenFlags::EXCLUDE) {
            self.invalidate_write(handle).await;
            return Err(VfsError::Stale);
        }
        self.reopen_clean_write(handle, &state, session.generation)
            .await
    }

    async fn reopen_clean_write(
        &self,
        handle: WriteHandle,
        state: &WriteHandleState,
        failed_generation: u64,
    ) -> VfsResult<(Arc<ActiveSession>, SftpHandle)> {
        let reconnected = match self.reconnect_if_stale(failed_generation).await {
            Ok(active) => active,
            Err(err) => {
                self.invalidate_write(handle).await;
                return Err(err);
            }
        };
        let reopen_flags =
            state.open_flags & !(OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::EXCLUDE);
        let reopened = match reconnected
            .sftp
            .open(state.path.as_str(), reopen_flags, FileAttributes::empty())
            .await
        {
            Ok(opened) => opened.handle,
            Err(err) => {
                self.invalidate_write(handle).await;
                return Err(map_sftp_error(&err));
            }
        };
        let outcome = {
            let mut table = self.handles.lock().await;
            match table.writes.get_mut(&handle.0) {
                Some(entry) if !entry.invalidated => install_reopened(
                    &mut entry.generation,
                    &mut entry.remote,
                    reconnected.generation,
                    &reopened,
                ),
                _ => InstallOutcome::Stale,
            }
        };
        let active_remote = finalize_reopened(&reconnected.sftp, reopened, outcome).await?;
        Ok((reconnected, active_remote))
    }

    async fn mark_write_dirty(&self, handle: WriteHandle) -> VfsResult<()> {
        let mut table = self.handles.lock().await;
        let entry = table.writes.get_mut(&handle.0).ok_or(VfsError::Stale)?;
        if entry.invalidated {
            return Err(VfsError::Stale);
        }
        entry.dirty = true;
        Ok(())
    }

    async fn invalidate_write(&self, handle: WriteHandle) {
        let mut table = self.handles.lock().await;
        if let Some(entry) = table.writes.get_mut(&handle.0) {
            entry.invalidated = true;
        }
    }

    async fn read_into_buffer(
        &self,
        handle: ReadHandle,
        mut offset: u64,
        size: u32,
    ) -> VfsResult<Bytes> {
        let mut out = BytesMut::with_capacity(size as usize);
        let mut session = self.active_or_reconnected().await?;
        let mut remote = self.resolve_read_remote(handle, &session).await?;
        let mut retried = false;

        while out.len() < size as usize {
            let remaining = size.saturating_sub(u32::try_from(out.len()).unwrap_or(u32::MAX));
            let chunk_len = remaining.min(session.max_read_len).max(1);
            match session.sftp.read(remote.clone(), offset, chunk_len).await {
                Ok(packet) if packet.data.is_empty() => break,
                Ok(packet) => {
                    let read_len = packet.data.len();
                    if read_len > chunk_len as usize {
                        return Err(VfsError::Io(
                            "SFTP read reply exceeded requested length".into(),
                        ));
                    }
                    out.extend_from_slice(&packet.data);
                    offset = offset.saturating_add(read_len as u64);
                }
                Err(err) if is_eof_error(&err) => break,
                Err(err) if !retried && is_transport_sftp_error(&err) => {
                    retried = true;
                    session = self.reconnect_if_stale(session.generation).await?;
                    remote = self.resolve_read_remote(handle, &session).await?;
                }
                Err(err) => return Err(map_sftp_error(&err)),
            }
        }
        Ok(out.freeze())
    }
}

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

enum InstallOutcome {
    Installed,
    UseExisting(SftpHandle),
    Stale,
}

fn install_reopened(
    slot_gen: &mut u64,
    slot_remote: &mut SftpHandle,
    target_gen: u64,
    reopened: &SftpHandle,
) -> InstallOutcome {
    match (*slot_gen).cmp(&target_gen) {
        std::cmp::Ordering::Equal => InstallOutcome::UseExisting(slot_remote.clone()),
        std::cmp::Ordering::Greater => InstallOutcome::Stale,
        std::cmp::Ordering::Less => {
            *slot_gen = target_gen;
            *slot_remote = reopened.clone();
            InstallOutcome::Installed
        }
    }
}

async fn finalize_reopened(
    sftp: &RawSftpSession,
    reopened: SftpHandle,
    outcome: InstallOutcome,
) -> VfsResult<SftpHandle> {
    match outcome {
        InstallOutcome::Installed => Ok(reopened),
        InstallOutcome::UseExisting(existing) => {
            close_quietly(sftp, reopened).await;
            Ok(existing)
        }
        InstallOutcome::Stale => {
            close_quietly(sftp, reopened).await;
            Err(VfsError::Stale)
        }
    }
}

async fn send_copy_data(
    sftp: &RawSftpSession,
    request: &CopyDataExtension,
    copy_len: u64,
) -> Result<u64, (VfsError, bool)> {
    let payload = ser::to_bytes(request).map_err(|err| (VfsError::Io(err.to_string()), false))?;
    let reply = sftp
        .extended(COPY_DATA_EXTENSION, payload.to_vec())
        .await
        .map_err(|err| (map_sftp_error(&err), is_transport_sftp_error(&err)))?;
    match reply {
        Packet::Status(status) if status.status_code == StatusCode::Ok => Ok(copy_len),
        Packet::Status(status) if status.status_code == StatusCode::Eof => Ok(0),
        Packet::Status(status) => Err((
            map_sftp_status(status.status_code, &status.error_message),
            false,
        )),
        _ => Err((
            VfsError::Io("unexpected reply to SFTP copy-data".into()),
            false,
        )),
    }
}

async fn open_sftp_session(
    generation: u64,
    ssh: Handle<ClientHandler>,
    connect_timeout: Duration,
    request_timeout_secs: u64,
) -> VfsResult<ActiveSession> {
    let channel = tokio::time::timeout(connect_timeout, ssh.channel_open_session())
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_ssh_error(&err))?;
    tokio::time::timeout(connect_timeout, channel.request_subsystem(true, "sftp"))
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_ssh_error(&err))?;
    let client_cfg = SftpClientConfig {
        max_packet_len: MAX_SFTP_PACKET_LEN,
        request_timeout_secs,
        ..SftpClientConfig::default()
    };
    let mut raw = RawSftpSession::new_with_config(channel.into_stream(), client_cfg);
    let version = raw.init().await.map_err(|err| map_sftp_error(&err))?;
    let extensions = SftpExtensions::from_version(&version);
    let limits = if extensions.limits {
        match raw.limits().await {
            Ok(ext) => {
                let parsed = Limits::from(LimitsExtension {
                    max_packet_len: ext.max_packet_len,
                    max_read_len: ext.max_read_len,
                    max_write_len: ext.max_write_len,
                    max_open_handles: ext.max_open_handles,
                });
                raw.set_limits(parsed);
                Some(ext)
            }
            Err(err) => {
                debug!(%err, "failed to fetch SFTP limits extension; using defaults");
                None
            }
        }
    } else {
        None
    };
    let (max_read_len, max_write_len) = resolve_chunk_limits(limits.as_ref());
    Ok(ActiveSession {
        generation,
        ssh,
        sftp: Arc::new(raw),
        extensions,
        max_read_len,
        max_write_len,
    })
}

pub fn resolve_chunk_limits(limits: Option<&LimitsExtension>) -> (u32, u32) {
    let mut read_len = DEFAULT_MAX_READ_LEN;
    let mut write_len = DEFAULT_MAX_WRITE_LEN;
    let Some(ext) = limits else {
        return (read_len, write_len);
    };
    if ext.max_read_len > 0 {
        read_len = clamp_chunk(ext.max_read_len);
    }
    if ext.max_write_len > 0 {
        write_len = clamp_chunk(ext.max_write_len);
    }
    if ext.max_packet_len > PACKET_HEADER_HEADROOM {
        let payload_cap = clamp_chunk(ext.max_packet_len - PACKET_HEADER_HEADROOM);
        read_len = read_len.min(payload_cap);
        write_len = write_len.min(payload_cap);
    }
    (read_len.max(1), write_len.max(1))
}

fn clamp_chunk(value: u64) -> u32 {
    u32::try_from(value.min(u64::from(MAX_CHUNK_CAP)))
        .unwrap_or(MAX_CHUNK_CAP)
        .max(1)
}

async fn resolve_home_path(sftp: &RawSftpSession) -> VfsResult<String> {
    let name = sftp
        .realpath(".")
        .await
        .map_err(|err| map_sftp_error(&err))?;
    let entry = name
        .files
        .first()
        .ok_or_else(|| VfsError::Io("SFTP realpath returned no entry".into()))?;
    Ok(normalize_remote_path(&entry.filename))
}

async fn read_all_dir_entries(
    sftp: &RawSftpSession,
    path: &str,
) -> Result<Vec<russh_sftp::protocol::File>, SftpError> {
    let dir_handle = sftp.opendir(path).await?.handle;
    let mut entries = Vec::new();
    let result = loop {
        match sftp.readdir(dir_handle.clone()).await {
            Ok(batch) if batch.files.is_empty() => break Ok(entries),
            Ok(mut batch) => entries.append(&mut batch.files),
            Err(err) if is_eof_error(&err) => break Ok(entries),
            Err(err) => break Err(err),
        }
    };
    close_quietly(sftp, dir_handle).await;
    result
}

async fn stat_created_file(
    sftp: &RawSftpSession,
    remote: &SftpHandle,
    path: &str,
) -> VfsResult<FileAttributes> {
    let result = match sftp.fstat(remote.clone()).await {
        Ok(attrs) => Ok(attrs),
        Err(SftpError::Status(status)) if status.status_code == StatusCode::OpUnsupported => {
            sftp.lstat(path).await
        }
        Err(err) => Err(err),
    };
    result
        .map(|attrs| attrs.attrs)
        .map_err(|err| map_sftp_error(&err))
}

async fn close_quietly(sftp: &RawSftpSession, handle: SftpHandle) {
    if let Err(err) = sftp.close(handle).await {
        debug!(%err, "failed to close remote SFTP handle");
    }
}

async fn disambiguate_exists_error(sftp: &RawSftpSession, path: &str, err: &SftpError) -> VfsError {
    if matches!(err, SftpError::Status(status) if status.status_code == StatusCode::Failure)
        && sftp.lstat(path).await.is_ok()
    {
        return VfsError::AlreadyExists;
    }
    map_sftp_error(err)
}

fn posix_to_sftp_open_flags(flags: u32) -> OpenFlags {
    let signed = flags.cast_signed();
    let mut out = match signed & libc::O_ACCMODE {
        libc::O_RDWR => OpenFlags::READ | OpenFlags::WRITE,
        _ => OpenFlags::WRITE,
    };
    if signed & libc::O_APPEND != 0 {
        out |= OpenFlags::APPEND;
    }
    if signed & libc::O_CREAT != 0 {
        out |= OpenFlags::CREATE;
    }
    if signed & libc::O_TRUNC != 0 {
        out |= OpenFlags::TRUNCATE;
    }
    if signed & libc::O_EXCL != 0 {
        out |= OpenFlags::CREATE | OpenFlags::EXCLUDE;
    }
    out
}

pub(crate) fn build_set_attributes(
    attr: SetAttr,
    existing: Option<&FileAttributes>,
) -> VfsResult<Option<FileAttributes>> {
    let (uid, gid) = resolve_attr_pair(
        attr.uid,
        attr.gid,
        existing.and_then(|cur| cur.uid),
        existing.and_then(|cur| cur.gid),
    )?;
    let access_time = attr.atime.map(timestamp_to_sftp).transpose()?;
    let modified_time = attr.mtime.map(timestamp_to_sftp).transpose()?;
    let (atime, mtime) = resolve_attr_pair(
        access_time,
        modified_time,
        existing.and_then(|cur| cur.atime),
        existing.and_then(|cur| cur.mtime),
    )?;
    let permissions = attr.mode.map(|mode| mode & MODE_PERM_MASK);
    if attr.size.is_none()
        && uid.is_none()
        && gid.is_none()
        && permissions.is_none()
        && atime.is_none()
        && mtime.is_none()
    {
        return Ok(None);
    }
    Ok(Some(FileAttributes {
        size: attr.size,
        uid,
        user: None,
        gid,
        group: None,
        permissions,
        atime,
        mtime,
    }))
}

fn resolve_attr_pair<T: Copy>(
    first: Option<T>,
    second: Option<T>,
    existing_first: Option<T>,
    existing_second: Option<T>,
) -> VfsResult<(Option<T>, Option<T>)> {
    match (first, second) {
        (Some(lhs), Some(rhs)) => Ok((Some(lhs), Some(rhs))),
        (Some(lhs), None) => Ok((
            Some(lhs),
            Some(existing_second.ok_or(VfsError::Unsupported)?),
        )),
        (None, Some(rhs)) => Ok((
            Some(existing_first.ok_or(VfsError::Unsupported)?),
            Some(rhs),
        )),
        (None, None) => Ok((None, None)),
    }
}

fn timestamp_to_sftp(ts: Timestamp) -> VfsResult<u32> {
    u32::try_from(ts.secs)
        .map_err(|_| VfsError::InvalidInput(format!("timestamp out of SFTPv3 range: {}", ts.secs)))
}

fn file_kind(attrs: &FileAttributes) -> VfsResult<NodeKind> {
    match attrs.file_type() {
        FileType::Dir => Ok(NodeKind::Directory),
        FileType::Symlink => Ok(NodeKind::Symlink),
        FileType::File => Ok(NodeKind::File),
        FileType::Other if attrs.permissions.unwrap_or(0) & FILE_TYPE_MASK == 0 => {
            Ok(NodeKind::File)
        }
        FileType::Other => Err(VfsError::Unsupported),
    }
}

fn convert_node_attr(id: RemoteId, attrs: &FileAttributes) -> VfsResult<NodeAttr> {
    let kind = file_kind(attrs)?;
    let default_perm = match kind {
        NodeKind::Directory => 0o755,
        NodeKind::Symlink => 0o777,
        NodeKind::File => 0o644,
    };
    let perm = attrs
        .permissions
        .and_then(|raw| u16::try_from(raw & MODE_PERM_MASK).ok())
        .unwrap_or(default_perm);
    let nlink = if kind == NodeKind::Directory { 2 } else { 1 };
    let atime = Timestamp::new(i64::from(attrs.atime.unwrap_or(0)), 0);
    let mtime = Timestamp::new(i64::from(attrs.mtime.unwrap_or(0)), 0);
    Ok(NodeAttr {
        id,
        kind,
        size: attrs.size.unwrap_or(0),
        perm,
        nlink,
        uid: attrs.uid.unwrap_or(0),
        gid: attrs.gid.unwrap_or(0),
        atime,
        mtime,
        ctime: mtime,
    })
}

fn convert_statvfs(raw: &Statvfs) -> FsStats {
    let clamp_nonzero = |value: u64, fallback: u32| -> u32 {
        if value == 0 {
            fallback
        } else {
            u32::try_from(value).unwrap_or(u32::MAX)
        }
    };
    FsStats {
        blocks: raw.blocks,
        bfree: raw.blocks_free,
        bavail: raw.blocks_avail,
        files: raw.inodes,
        ffree: raw.inodes_free,
        bsize: clamp_nonzero(raw.block_size, DEFAULT_BLOCK_SIZE),
        namelen: clamp_nonzero(raw.name_max, DEFAULT_NAME_MAX),
        frsize: clamp_nonzero(raw.fragment_size, DEFAULT_BLOCK_SIZE),
    }
}
