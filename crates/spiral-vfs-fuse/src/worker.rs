use std::collections::BTreeMap;
use std::env;
use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::io;
use std::net::IpAddr;
use std::num::NonZeroU32;
use std::os::fd::{AsFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::Stream;
use rfuse3::raw::reply::{
    DirectoryEntry, DirectoryEntryPlus, FileAttr, ReplyAttr, ReplyCopyFileRange, ReplyCreated,
    ReplyData, ReplyDirectory, ReplyDirectoryPlus, ReplyEntry, ReplyInit, ReplyOpen, ReplyStatFs,
    ReplyWrite,
};
use rfuse3::raw::{Filesystem, MountHandle, Request, Session};
use rfuse3::{FileType, Inode, Timestamp};
use serde::Serialize;
use serde::de::DeserializeOwned;
use spiral_vfs_common::{
    ControlRequest, ControlResponse, Credentials, ExportEntry, IpcError, PromptReply,
    PromptRequest, RemoteUri, SupervisorToWorker, WorkerCapabilities, WorkerMode,
    WorkerToSupervisor, control_peer_allowed, decode_frame, encode_frame, ensure_private_dir,
    is_own_process_sandboxed, is_sandboxed_pid, parse_bootstrap_fd, parse_frame_len, set_cloexec,
};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::oneshot;
use tracing::{debug, warn};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::backend::{EventReceiver, VfsBackend};
use crate::error::VfsError;
use crate::fs::{BLOCK_SIZE, DEFAULT_MAX_WRITE, FuseAdapter, FuseConfig, build_mount_options};
use crate::inode::ROOT_INO;
use crate::sandbox::{SandboxError, SandboxPaths, SandboxProfile, apply_sandbox};

const CONTROL_IO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum WorkerError {
    #[error(transparent)]
    Ipc(#[from] IpcError),
    #[error("unexpected supervisor message during handshake")]
    UnexpectedMessage,
    #[error("backend failed: {0}")]
    Backend(#[from] VfsError),
    #[error("failed to mount FUSE filesystem at {path}: {source}")]
    Mount { path: PathBuf, source: io::Error },
    #[error("worker filesystem setup failed for {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error("signal handler registration failed: {0}")]
    Signal(io::Error),
}

#[derive(Debug, Zeroize, ZeroizeOnDrop)]
pub struct ConnectRequest {
    #[zeroize(skip)]
    pub uri: RemoteUri,
    pub credentials: Option<Credentials>,
    #[zeroize(skip)]
    pub options: BTreeMap<String, String>,
    #[zeroize(skip)]
    pub spool_dir: Option<PathBuf>,
    #[zeroize(skip)]
    pub resolved_addrs: Vec<IpAddr>,
}

pub struct ConnectedBackend<B> {
    pub backend: B,
    pub events: Option<EventReceiver>,
    pub fuse_config: FuseConfig,
}

pub struct PromptChannel {
    stream: UnixStream,
}

impl PromptChannel {
    fn new(stream: UnixStream) -> Self {
        Self { stream }
    }

    pub async fn prompt(&mut self, request: PromptRequest) -> Result<PromptReply, WorkerError> {
        write_async_frame(&mut self.stream, &WorkerToSupervisor::Prompt { request }).await?;
        let mut message = read_async_frame(&mut self.stream).await?;
        match &mut message {
            SupervisorToWorker::PromptReply { reply } => {
                Ok(std::mem::replace(reply, PromptReply::Cancel))
            }
            SupervisorToWorker::Shutdown => Ok(PromptReply::Cancel),
            SupervisorToWorker::Bootstrap(_) => Err(WorkerError::UnexpectedMessage),
        }
    }

    async fn send(&mut self, message: &WorkerToSupervisor) -> Result<(), WorkerError> {
        Ok(write_async_frame(&mut self.stream, message).await?)
    }

    async fn send_error(&mut self, code: &str, message: impl Into<String>) {
        let frame = WorkerToSupervisor::Error {
            code: code.to_owned(),
            message: message.into(),
        };
        if let Err(err) = write_async_frame(&mut self.stream, &frame).await {
            debug!(%err, "failed to deliver worker error frame to supervisor");
        }
    }
}

#[async_trait]
pub trait WorkerFactory: Send + Sync {
    type Backend: VfsBackend;

    async fn connect(
        &self,
        request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> Result<ConnectedBackend<Self::Backend>, VfsError>;

    async fn list_exports(
        &self,
        request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> Result<Vec<ExportEntry>, VfsError>;
}

/// Mounts `/dev/fuse` and activates the sandbox before remote connection negotiation runs.
/// Read-only backends are enforced per operation via `EROFS` once attached.
struct DeferredAdapter<B> {
    ready: Arc<OnceLock<FuseAdapter<B>>>,
    uid: u32,
    gid: u32,
}

impl<B> Clone for DeferredAdapter<B> {
    fn clone(&self) -> Self {
        Self {
            ready: Arc::clone(&self.ready),
            uid: self.uid,
            gid: self.gid,
        }
    }
}

impl<B> DeferredAdapter<B> {
    fn new(uid: u32, gid: u32) -> Self {
        Self {
            ready: Arc::new(OnceLock::new()),
            uid,
            gid,
        }
    }

    fn attach(&self, adapter: FuseAdapter<B>) {
        let _ = self.ready.set(adapter);
    }

    fn inner(&self) -> rfuse3::Result<&FuseAdapter<B>> {
        self.ready.get().ok_or_else(|| libc::EAGAIN.into())
    }
}

impl<B: VfsBackend> Filesystem for DeferredAdapter<B> {
    async fn init(&self, req: Request) -> rfuse3::Result<ReplyInit> {
        if let Some(adapter) = self.ready.get() {
            return adapter.init(req).await;
        }
        let max_write = NonZeroU32::new(DEFAULT_MAX_WRITE).expect("default max_write is non-zero");
        Ok(ReplyInit { max_write })
    }

    async fn destroy(&self, req: Request) {
        if let Some(adapter) = self.ready.get() {
            adapter.destroy(req).await;
        }
    }

    async fn statfs(&self, req: Request, inode: Inode) -> rfuse3::Result<ReplyStatFs> {
        self.inner()?.statfs(req, inode).await
    }

    async fn lookup(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
    ) -> rfuse3::Result<ReplyEntry> {
        self.inner()?.lookup(req, parent, name).await
    }

    async fn getattr(
        &self,
        req: Request,
        inode: Inode,
        fh: Option<u64>,
        flags: u32,
    ) -> rfuse3::Result<ReplyAttr> {
        if let Some(adapter) = self.ready.get() {
            return adapter.getattr(req, inode, fh, flags).await;
        }
        if inode != ROOT_INO {
            return Err(libc::EAGAIN.into());
        }
        let zero = Timestamp::new(0, 0);
        Ok(ReplyAttr {
            ttl: Duration::ZERO,
            attr: FileAttr {
                ino: ROOT_INO,
                size: 0,
                blocks: 0,
                atime: zero,
                mtime: zero,
                ctime: zero,
                kind: FileType::Directory,
                perm: 0o500,
                nlink: 2,
                uid: self.uid,
                gid: self.gid,
                rdev: 0,
                blksize: BLOCK_SIZE,
            },
        })
    }

    async fn setattr(
        &self,
        req: Request,
        inode: Inode,
        fh: Option<u64>,
        set_attr: rfuse3::SetAttr,
    ) -> rfuse3::Result<ReplyAttr> {
        self.inner()?.setattr(req, inode, fh, set_attr).await
    }

    async fn mkdir(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        mode: u32,
        umask: u32,
    ) -> rfuse3::Result<ReplyEntry> {
        self.inner()?.mkdir(req, parent, name, mode, umask).await
    }

    async fn unlink(&self, req: Request, parent: Inode, name: &OsStr) -> rfuse3::Result<()> {
        self.inner()?.unlink(req, parent, name).await
    }

    async fn rmdir(&self, req: Request, parent: Inode, name: &OsStr) -> rfuse3::Result<()> {
        self.inner()?.rmdir(req, parent, name).await
    }

    async fn rename(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        new_parent: Inode,
        new_name: &OsStr,
    ) -> rfuse3::Result<()> {
        self.inner()?
            .rename(req, parent, name, new_parent, new_name)
            .await
    }

    async fn rename2(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        new_parent: Inode,
        new_name: &OsStr,
        flags: u32,
    ) -> rfuse3::Result<()> {
        self.inner()?
            .rename2(req, parent, name, new_parent, new_name, flags)
            .await
    }

    async fn opendir(&self, req: Request, inode: Inode, flags: u32) -> rfuse3::Result<ReplyOpen> {
        self.inner()?.opendir(req, inode, flags).await
    }

    async fn readdir(
        &self,
        req: Request,
        parent: Inode,
        fh: u64,
        offset: i64,
    ) -> rfuse3::Result<
        ReplyDirectory<impl Stream<Item = rfuse3::Result<DirectoryEntry>> + Send + '_>,
    > {
        self.inner()?.readdir(req, parent, fh, offset).await
    }

    async fn readdirplus(
        &self,
        req: Request,
        parent: Inode,
        fh: u64,
        offset: u64,
        lock_owner: u64,
    ) -> rfuse3::Result<
        ReplyDirectoryPlus<impl Stream<Item = rfuse3::Result<DirectoryEntryPlus>> + Send + '_>,
    > {
        self.inner()?
            .readdirplus(req, parent, fh, offset, lock_owner)
            .await
    }

    async fn releasedir(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        flags: u32,
    ) -> rfuse3::Result<()> {
        self.inner()?.releasedir(req, inode, fh, flags).await
    }

    async fn open(&self, req: Request, inode: Inode, flags: u32) -> rfuse3::Result<ReplyOpen> {
        self.inner()?.open(req, inode, flags).await
    }

    async fn create(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        mode: u32,
        flags: u32,
    ) -> rfuse3::Result<ReplyCreated> {
        self.inner()?.create(req, parent, name, mode, flags).await
    }

    async fn read(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        offset: u64,
        size: u32,
    ) -> rfuse3::Result<ReplyData> {
        self.inner()?.read(req, inode, fh, offset, size).await
    }

    async fn write(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        offset: u64,
        data: &[u8],
        write_flags: u32,
        flags: u32,
    ) -> rfuse3::Result<ReplyWrite> {
        self.inner()?
            .write(req, inode, fh, offset, data, write_flags, flags)
            .await
    }

    async fn flush(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        lock_owner: u64,
    ) -> rfuse3::Result<()> {
        self.inner()?.flush(req, inode, fh, lock_owner).await
    }

    async fn fsync(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        datasync: bool,
    ) -> rfuse3::Result<()> {
        self.inner()?.fsync(req, inode, fh, datasync).await
    }

    async fn release(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        flags: u32,
        lock_owner: u64,
        flush: bool,
    ) -> rfuse3::Result<()> {
        self.inner()?
            .release(req, inode, fh, flags, lock_owner, flush)
            .await
    }

    async fn copy_file_range(
        &self,
        req: Request,
        inode_in: Inode,
        fh_in: u64,
        off_in: u64,
        inode_out: Inode,
        fh_out: u64,
        off_out: u64,
        length: u64,
        flags: u64,
    ) -> rfuse3::Result<ReplyCopyFileRange> {
        self.inner()?
            .copy_file_range(
                req, inode_in, fh_in, off_in, inode_out, fh_out, off_out, length, flags,
            )
            .await
    }

    async fn interrupt(&self, req: Request, unique: u64) -> rfuse3::Result<()> {
        self.inner()?.interrupt(req, unique).await
    }
}

pub async fn run_worker<F: WorkerFactory>(
    sandbox_profile: SandboxProfile,
    factory: F,
) -> Result<(), WorkerError> {
    let raw_fd = parse_bootstrap_fd(env::args_os())?;
    let stream = adopt_bootstrap_stream(raw_fd)?;
    run_worker_with_stream(stream, sandbox_profile, factory).await
}

pub async fn run_worker_with_stream<F: WorkerFactory>(
    mut stream: UnixStream,
    sandbox_profile: SandboxProfile,
    factory: F,
) -> Result<(), WorkerError> {
    let mut message = read_async_frame(&mut stream).await?;
    let (uri, mode, options, credentials, resolved_addrs) = match &mut message {
        SupervisorToWorker::Bootstrap(payload) => (
            payload.uri.clone(),
            payload.mode.clone(),
            std::mem::take(&mut payload.options),
            payload.credentials.take(),
            std::mem::take(&mut payload.resolved_addrs),
        ),
        SupervisorToWorker::PromptReply { .. } | SupervisorToWorker::Shutdown => {
            return Err(WorkerError::UnexpectedMessage);
        }
    };
    drop(message);

    let mut prompts = PromptChannel::new(stream);
    match mode {
        WorkerMode::ListExports => {
            let request = ConnectRequest {
                uri,
                credentials,
                options,
                spool_dir: None,
                resolved_addrs,
            };
            run_list_exports_mode(sandbox_profile, request, &mut prompts, factory).await
        }
        WorkerMode::Mount {
            mount_path,
            control_socket,
            spool_dir,
        } => {
            let request = ConnectRequest {
                uri: uri.clone(),
                credentials,
                options,
                spool_dir: Some(spool_dir.clone()),
                resolved_addrs,
            };
            let paths = MountPaths {
                mount_path,
                control_socket,
                spool_dir,
            };
            run_mount_mode(uri, paths, sandbox_profile, request, prompts, factory).await
        }
    }
}

async fn run_list_exports_mode<F: WorkerFactory>(
    sandbox_profile: SandboxProfile,
    request: ConnectRequest,
    prompts: &mut PromptChannel,
    factory: F,
) -> Result<(), WorkerError> {
    if let Err(err) = apply_sandbox(sandbox_profile, &SandboxPaths::from_env(None)) {
        prompts.send_error("sandbox", err.to_string()).await;
        return Err(WorkerError::Sandbox(err));
    }
    match factory.list_exports(request, prompts).await {
        Ok(entries) => prompts.send(&WorkerToSupervisor::Exports { entries }).await,
        Err(err) => {
            prompts.send_error(err.error_code(), err.to_string()).await;
            Err(WorkerError::Backend(err))
        }
    }
}

struct MountPaths {
    mount_path: PathBuf,
    control_socket: PathBuf,
    spool_dir: PathBuf,
}

struct MountedWorker {
    handle: MountHandle,
    listener: UnixListener,
    capabilities: WorkerCapabilities,
    fatal_rx: Option<oneshot::Receiver<String>>,
}

async fn run_mount_mode<F: WorkerFactory>(
    uri: RemoteUri,
    paths: MountPaths,
    sandbox_profile: SandboxProfile,
    request: ConnectRequest,
    mut prompts: PromptChannel,
    factory: F,
) -> Result<(), WorkerError> {
    // Capture sandbox state before Landlock restricts /proc access inside the worker.
    let own_sandboxed = is_own_process_sandboxed();
    let mounted =
        match setup_mount(&uri, paths, sandbox_profile, request, &mut prompts, factory).await {
            Ok(mounted) => mounted,
            Err((code, err)) => {
                prompts.send_error(code, err.to_string()).await;
                return Err(err);
            }
        };
    prompts
        .send(&WorkerToSupervisor::Ready {
            capabilities: mounted.capabilities,
        })
        .await?;
    drop(prompts);
    serve_until_exit(
        mounted.handle,
        mounted.listener,
        &uri,
        mounted.capabilities,
        mounted.fatal_rx,
        own_sandboxed,
    )
    .await
}

fn prepare_private_dir(path: &Path) -> Result<(), (&'static str, WorkerError)> {
    ensure_private_dir(path).map_err(|source| {
        (
            "io",
            WorkerError::Io {
                path: path.to_path_buf(),
                source,
            },
        )
    })
}

async fn mount_and_sandbox<B: VfsBackend>(
    uri: &RemoteUri,
    paths: MountPaths,
    sandbox_profile: SandboxProfile,
) -> Result<(DeferredAdapter<B>, MountHandle, UnixListener), (&'static str, WorkerError)> {
    prepare_private_dir(&paths.spool_dir)?;
    prepare_private_dir(&paths.mount_path)?;
    let listener = bind_control_socket(&paths.control_socket).map_err(|err| ("io", err))?;
    let defaults = FuseConfig::default();
    let mount_options = build_mount_options(uri.scheme(), uri.as_str(), &defaults, false);
    let deferred = DeferredAdapter::new(defaults.uid, defaults.gid);
    let handle = Session::new(mount_options)
        .mount_with_unprivileged(deferred.clone(), &paths.mount_path)
        .await
        .map_err(|source| {
            (
                "mount",
                WorkerError::Mount {
                    path: paths.mount_path,
                    source,
                },
            )
        })?;
    let sandbox_paths = SandboxPaths::from_env(Some(paths.spool_dir));
    if let Err(err) = apply_sandbox(sandbox_profile, &sandbox_paths) {
        let _ = handle.unmount().await;
        return Err(("sandbox", WorkerError::Sandbox(err)));
    }
    Ok((deferred, handle, listener))
}

async fn setup_mount<F: WorkerFactory>(
    uri: &RemoteUri,
    paths: MountPaths,
    sandbox_profile: SandboxProfile,
    request: ConnectRequest,
    prompts: &mut PromptChannel,
    factory: F,
) -> Result<MountedWorker, (&'static str, WorkerError)> {
    let (deferred, handle, listener) = mount_and_sandbox(uri, paths, sandbox_profile).await?;
    let connected = match factory.connect(request, prompts).await {
        Ok(connected) => connected,
        Err(err) => {
            if let Err(unmount_err) = handle.unmount().await {
                debug!(%unmount_err, "post-sandbox unmount deferred to supervisor");
            }
            return Err((err.error_code(), WorkerError::Backend(err)));
        }
    };
    let capabilities = WorkerCapabilities::from(connected.backend.capabilities());
    let adapter = FuseAdapter::new(connected.backend, connected.fuse_config);
    deferred.attach(adapter.clone());
    let fatal_rx = spawn_event_pump(adapter, connected.events);
    Ok(MountedWorker {
        handle,
        listener,
        capabilities,
        fatal_rx,
    })
}

fn spawn_event_pump<B: VfsBackend>(
    adapter: FuseAdapter<B>,
    events: Option<EventReceiver>,
) -> Option<oneshot::Receiver<String>> {
    let mut receiver = events?;
    let (fatal_tx, fatal_rx) = oneshot::channel();
    tokio::spawn(async move {
        while let Some(event) = receiver.recv().await {
            if let Some(reason) = adapter.apply_event(event) {
                let _ = fatal_tx.send(reason);
                break;
            }
        }
    });
    Some(fatal_rx)
}

async fn recv_fatal(slot: &mut Option<oneshot::Receiver<String>>) -> String {
    match slot {
        Some(rx) => {
            if let Ok(reason) = rx.await {
                reason
            } else {
                *slot = None;
                std::future::pending().await
            }
        }
        None => std::future::pending().await,
    }
}

async fn serve_until_exit(
    mut mount_handle: MountHandle,
    listener: UnixListener,
    uri: &RemoteUri,
    capabilities: WorkerCapabilities,
    mut fatal_rx: Option<oneshot::Receiver<String>>,
    own_sandboxed: bool,
) -> Result<(), WorkerError> {
    let mut sigterm = signal(SignalKind::terminate()).map_err(WorkerError::Signal)?;
    let mut sigint = signal(SignalKind::interrupt()).map_err(WorkerError::Signal)?;
    let mount_id = uri.mount_id();
    let mut already_unmounted = false;
    #[expect(
        unsafe_code,
        reason = "geteuid and getppid are only reached through libc"
    )]
    // SAFETY: geteuid and getppid have no preconditions and never fail.
    let (own_uid, supervisor_pid) = unsafe {
        (
            libc::geteuid(),
            u32::try_from(libc::getppid()).ok().filter(|&pid| pid > 0),
        )
    };

    loop {
        tokio::select! {
            _ = sigterm.recv() => break,
            _ = sigint.recv() => break,
            reason = recv_fatal(&mut fatal_rx) => {
                warn!(%reason, uri = uri.as_str(), "worker disconnecting after fatal backend event");
                break;
            }
            outcome = &mut mount_handle => {
                if let Err(err) = outcome {
                    warn!(%err, uri = uri.as_str(), "FUSE session ended with error");
                }
                already_unmounted = true;
                break;
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _)) => {
                        let allowed = match stream.peer_cred() {
                            Ok(cred) => control_peer_allowed(
                                own_uid,
                                own_sandboxed,
                                supervisor_pid,
                                cred.uid(),
                                cred.pid(),
                                is_sandboxed_pid,
                            ),
                            Err(err) => {
                                warn!(%err, "failed to read control socket peer credentials");
                                false
                            }
                        };
                        if !allowed {
                            warn!("refusing unauthorized control socket peer");
                            continue;
                        }
                        if serve_control_client(stream, &mount_id, uri.as_str(), capabilities).await {
                            break;
                        }
                    }
                    Err(err) => warn!(%err, "control socket accept failed"),
                }
            }
        }
    }

    if !already_unmounted && let Err(err) = mount_handle.unmount().await {
        debug!(%err, "post-sandbox unmount deferred to supervisor");
    }
    Ok(())
}

async fn serve_control_client(
    mut stream: UnixStream,
    mount_id: &str,
    uri: &str,
    capabilities: WorkerCapabilities,
) -> bool {
    let request: Result<ControlRequest, _> =
        match tokio::time::timeout(CONTROL_IO_TIMEOUT, read_async_frame(&mut stream)).await {
            Ok(result) => result,
            Err(_) => return false,
        };
    let (response, should_stop) = match request {
        Ok(ControlRequest::Unmount { .. }) => (ControlResponse::Ok, true),
        Ok(ControlRequest::Status) => (
            ControlResponse::Alive {
                mount_id: mount_id.to_owned(),
                uri: uri.to_owned(),
                capabilities,
            },
            false,
        ),
        Err(err) => (
            ControlResponse::Error {
                message: err.to_string(),
            },
            false,
        ),
    };
    let _ = tokio::time::timeout(
        CONTROL_IO_TIMEOUT,
        write_async_frame(&mut stream, &response),
    )
    .await;
    should_stop
}

fn bind_control_socket(path: &Path) -> Result<UnixListener, WorkerError> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent).map_err(|source| WorkerError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    if let Err(source) = fs::remove_file(path)
        && source.kind() != io::ErrorKind::NotFound
    {
        return Err(WorkerError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    let listener = UnixListener::bind(path).map_err(|source| WorkerError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    fs::set_permissions(path, Permissions::from_mode(0o600)).map_err(|source| WorkerError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(listener)
}

#[expect(
    unsafe_code,
    reason = "probing and adopting bootstrap socketpair descriptor supplied via --bootstrap-fd"
)]
fn adopt_bootstrap_stream(raw_fd: RawFd) -> Result<UnixStream, WorkerError> {
    // SAFETY: fcntl(F_GETFD) inspects descriptor validity without dereferencing pointers or taking ownership.
    if unsafe { libc::fcntl(raw_fd, libc::F_GETFD) } < 0 {
        let code = io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EBADF);
        return Err(IpcError::Errno(rustix::io::Errno::from_raw_os_error(code)).into());
    }
    // SAFETY: raw_fd passed F_GETFD and is the dedicated socketpair end handed solely to this worker once.
    let owned = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    set_cloexec(owned.as_fd(), true)?;
    let std_stream = StdUnixStream::from(owned);
    std_stream.set_nonblocking(true).map_err(IpcError::Io)?;
    UnixStream::from_std(std_stream)
        .map_err(IpcError::Io)
        .map_err(WorkerError::Ipc)
}

async fn write_async_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), IpcError> {
    let frame = encode_frame(message)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_async_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<T, IpcError> {
    let mut header = [0_u8; 4];
    reader.read_exact(&mut header).await?;
    let len = parse_frame_len(header)?;
    let mut payload = Zeroizing::new(vec![0_u8; len]);
    reader.read_exact(&mut payload).await?;
    decode_frame(&payload)
}

#[cfg(test)]
mod tests;
