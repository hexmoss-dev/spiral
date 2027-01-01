pub(crate) mod protocol;
mod vfs_ops;

use std::collections::HashMap;
use std::future::Future;
use std::net::IpAddr;
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};
use std::time::Duration;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use russh::client::Handle;
use russh::keys::PublicKey;
use russh_sftp::client::RawSftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::extensions;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, Version};
use spiral_vfs_common::{Credentials, ExportEntry};
use spiral_vfs_fuse::{
    BackoffConfig, ConnectRequest, ConnectedBackend, FuseConfig, NodeKind, PromptChannel,
    ReadHandle, RemoteId, VfsError, VfsResult, WorkerFactory, WriteHandle, reconnect_with_backoff,
};
use tokio::sync::Mutex;
use tracing::debug;

use self::protocol::{
    InstallOutcome, file_kind, finalize_reopened, install_reopened, open_sftp_session,
    resolve_home_path,
};
use crate::auth::{
    AuthMaterial, ClientHandler, DEFAULT_CONNECT_TIMEOUT, PromptSink, connect_and_authenticate,
    connect_pinned_and_authenticate,
};
use crate::error::{
    is_eof_error, is_retryable_reconnect_error, is_transport_sftp_error, map_sftp_error,
};
use crate::path::{PathTable, home_dir, initial_root_path, join_child_path, remap_renamed_path};
use crate::ssh_config::ResolvedTarget;

pub const COPY_DATA_EXTENSION: &str = "copy-data";
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
const MODE_PERM_MASK: u32 = 0o7777;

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

struct SessionSpec {
    host: String,
    port: u16,
    fallback_ips: Vec<IpAddr>,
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
        let mut target = ResolvedTarget::from_uri(request.uri.clone(), home.as_deref())?;
        if target.connect_host.eq_ignore_ascii_case(request.uri.host()) {
            target.fallback_ips = std::mem::take(&mut request.resolved_addrs);
        }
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
            fallback_ips: target.fallback_ips.clone(),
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
                    &self.spec.fallback_ips,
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
