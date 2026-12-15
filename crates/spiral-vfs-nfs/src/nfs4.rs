use std::collections::HashSet;
use std::future::Future;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use nfs_rs::{
    BoxedRpcStream, Dialer, DirectoryCookie, Endpoint, Mount, MountLifecycleState, MountOptions,
    Nfs4ErrorCode, NfsError, OPEN_BOTH, OPEN_READ, OPEN_WRITE, ReaddirplusEntry, TcpDialer,
    mount_with,
};
use rustix::process::{getgid, getuid};
use spiral_vfs_common::{ExportEntry, RemoteUri};
use spiral_vfs_fuse::{
    BackendCapabilities, DirEntry, FsStats, NodeAttr, OpenHandle, ReadHandle, RemoteId, SetAttr,
    VfsBackend, VfsError, VfsResult, WriteHandle, reconnect_with_backoff, validate_entry_name,
};
use tokio::sync::RwLock;
use tracing::{debug, warn};

use crate::client::{
    CONNECT_TIMEOUT, DNS_TIMEOUT, IO_RPC_TIMEOUT, MOUNT_TIMEOUT, RECONNECT_TIMEOUT, RPC_TIMEOUT,
    UMOUNT_TIMEOUT, ensure_nfs_scheme, reconnect_backoff_config,
};
use crate::dialect::{NfsDialect, capabilities_for_dialect, next_dialect, unwrap_outcome};
use crate::error::{
    is_nfs4_copy_op_unsupported, is_nfs4_reconnectable, map_nfs4_connect_error, map_nfs4_error,
};
use crate::export::{build_pseudoroot_export_entry, decode_valid_name, sort_and_dedup_exports};
use crate::handle::{decode_v4_handle, encode_v4_handle};
use crate::nfs4_state::{
    INITIAL_MOUNT_GEN, Nfs4HandleTable, ParentHints, RECONNECT_DIRTY_MSG, V4PendingCommit,
    V4ReleaseTarget,
};
use crate::types::{
    DEFAULT_NAME_MAX, NF4DIR, nfs4_attr_to_node_attr, nfs4_fsstat_to_fs_stats,
    require_nfs4_node_attr, timestamp_to_nfs4_time,
};

const NFS4_DEFAULT_PORT: u16 = 2049;
const MAX_READDIR_PAGES: usize = 65_536;
const MAX_COOKIE_RESTARTS: usize = 2;
const MAX_PSEUDOROOT_ENTRIES: usize = 4_096;
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

struct UnprivilegedDialer {
    connect_timeout: Duration,
}

#[async_trait]
impl Dialer for UnprivilegedDialer {
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<Endpoint>> {
        tokio::time::timeout(DNS_TIMEOUT, TcpDialer::new(true).resolve(host, port))
            .await
            .map_err(|_| std::io::Error::from(ErrorKind::TimedOut))?
    }

    async fn dial(&self, endpoint: &Endpoint) -> std::io::Result<BoxedRpcStream> {
        tokio::time::timeout(self.connect_timeout, TcpDialer::new(true).dial(endpoint))
            .await
            .map_err(|_| std::io::Error::from(ErrorKind::TimedOut))?
    }
}

#[derive(Clone)]
struct MountSlot {
    generation: u64,
    mount: Arc<dyn Mount>,
}

struct SharedNfs4Mount {
    inner: RwLock<MountSlot>,
}

impl SharedNfs4Mount {
    fn new(mount: Arc<dyn Mount>) -> Self {
        Self {
            inner: RwLock::new(MountSlot {
                generation: INITIAL_MOUNT_GEN,
                mount,
            }),
        }
    }

    async fn current(&self) -> MountSlot {
        self.inner.read().await.clone()
    }
}

pub struct ActiveNfs4Mount {
    shared: Arc<SharedNfs4Mount>,
}

impl ActiveNfs4Mount {
    pub async fn unmount(self) {
        let slot = self.shared.current().await;
        unmount_quietly(&slot.mount).await;
    }
}

pub enum V4ConnectOutcome {
    Connected(Box<Nfs4Backend>, ActiveNfs4Mount),
    FallbackToV3(VfsError),
    Failed(VfsError),
}

pub fn build_v4_mount_url(
    uri: &RemoteUri,
    dialect: NfsDialect,
    uid: u32,
    gid: u32,
) -> VfsResult<String> {
    ensure_nfs_scheme(uri)?;
    let Some(version) = dialect.query_value() else {
        return Err(VfsError::InvalidInput(
            "expected NFSv4 dialect for NFSv4 mount URL".to_owned(),
        ));
    };
    let canonical = uri.as_str();
    let after_scheme = canonical
        .strip_prefix("nfs://")
        .ok_or_else(|| VfsError::InvalidInput(format!("invalid NFS URI: {canonical}")))?;
    let encoded_path = after_scheme
        .find('/')
        .map_or("/", |idx| &after_scheme[idx..]);
    let host = uri.host();
    let port = uri.effective_port().unwrap_or(NFS4_DEFAULT_PORT);
    if host.contains(':') {
        Ok(format!(
            "nfs://[{host}]:{port}{encoded_path}?version={version}&noresvport=true&uid={uid}&gid={gid}"
        ))
    } else {
        Ok(format!(
            "nfs://{host}:{port}{encoded_path}?version={version}&noresvport=true&uid={uid}&gid={gid}"
        ))
    }
}

pub async fn connect_v4(uri: &RemoteUri) -> V4ConnectOutcome {
    if let Err(err) = ensure_nfs_scheme(uri) {
        return V4ConnectOutcome::Failed(err);
    }
    let (dialect, mount) = match negotiate_v4_mount(uri).await {
        Ok(pair) => pair,
        Err((true, err)) => return V4ConnectOutcome::FallbackToV3(err),
        Err((false, err)) => return V4ConnectOutcome::Failed(err),
    };
    match initialize_v4_backend(uri, dialect, mount).await {
        Ok((backend, active)) => V4ConnectOutcome::Connected(Box::new(backend), active),
        Err(err) => V4ConnectOutcome::Failed(err),
    }
}

pub async fn list_pseudoroot_exports(uri: &RemoteUri) -> VfsResult<Vec<ExportEntry>> {
    ensure_nfs_scheme(uri)?;
    let root_uri = uri.host_only_uri();
    let (_dialect, mount) = negotiate_v4_mount(&root_uri)
        .await
        .map_err(|(_, err)| err)?;
    let root_fh = tokio::time::timeout(RPC_TIMEOUT, mount.getfh())
        .await
        .map_err(|_| VfsError::TimedOut);
    let outcome = match root_fh {
        Ok(fh) => collect_pseudoroot_entries(uri, &mount, &fh).await,
        Err(err) => Err(err),
    };
    unmount_quietly(&mount).await;
    outcome
}

async fn negotiate_v4_mount(
    uri: &RemoteUri,
) -> Result<(NfsDialect, Arc<dyn Mount>), (bool, VfsError)> {
    let mut dialect = NfsDialect::V4_2;
    loop {
        match open_v4_mount(uri, dialect, CONNECT_TIMEOUT).await {
            Ok(mount) => return Ok((dialect, mount)),
            Err(err) => {
                let mapped = map_nfs4_connect_error(&err, uri.host(), uri.path());
                match next_dialect(dialect, &err) {
                    Some(NfsDialect::V4_1) => {
                        debug!(
                            host = uri.host(),
                            from = dialect.label(),
                            %err,
                            "stepping down to NFSv4.1"
                        );
                        dialect = NfsDialect::V4_1;
                    }
                    Some(NfsDialect::V3) => {
                        debug!(
                            host = uri.host(),
                            from = dialect.label(),
                            %err,
                            "falling back from NFSv4 to NFSv3"
                        );
                        return Err((true, mapped));
                    }
                    Some(NfsDialect::V4_2) | None => return Err((false, mapped)),
                }
            }
        }
    }
}

async fn open_v4_mount(
    uri: &RemoteUri,
    dialect: NfsDialect,
    connect_timeout: Duration,
) -> nfs_rs::Result<Arc<dyn Mount>> {
    let uid = getuid().as_raw();
    let gid = getgid().as_raw();
    let url = build_v4_mount_url(uri, dialect, uid, gid)
        .map_err(|err| NfsError::InvalidInput(err.to_string()))?;
    let options = MountOptions::from_url(&url)?;
    let dialer = Arc::new(UnprivilegedDialer { connect_timeout });
    let boxed = run_raw_timed(MOUNT_TIMEOUT, mount_with(options, dialer)).await?;
    Ok(Arc::from(boxed))
}

async fn initialize_v4_backend(
    uri: &RemoteUri,
    dialect: NfsDialect,
    mount: Arc<dyn Mount>,
) -> VfsResult<(Nfs4Backend, ActiveNfs4Mount)> {
    let setup = probe_v4_mount(uri, dialect, &mount).await;
    let (root_id, namelen, clone_blksize) = match setup {
        Ok(values) => values,
        Err(err) => {
            unmount_quietly(&mount).await;
            return Err(err);
        }
    };
    let shared = Arc::new(SharedNfs4Mount::new(mount));
    let active = ActiveNfs4Mount {
        shared: Arc::clone(&shared),
    };
    let backend = Nfs4Backend {
        uri: uri.clone(),
        dialect,
        root_id,
        shared,
        namelen,
        clone_blksize,
        can_copy_range: AtomicBool::new(dialect == NfsDialect::V4_2),
        clone_supported: AtomicBool::new(dialect == NfsDialect::V4_2 && clone_blksize.is_some()),
        handles: Mutex::new(Nfs4HandleTable::default()),
        parents: Mutex::new(ParentHints::default()),
    };
    Ok((backend, active))
}

async fn probe_v4_mount(
    uri: &RemoteUri,
    dialect: NfsDialect,
    mount: &Arc<dyn Mount>,
) -> VfsResult<(RemoteId, u32, Option<u32>)> {
    let root_fh = tokio::time::timeout(RPC_TIMEOUT, mount.getfh())
        .await
        .map_err(|_| VfsError::TimedOut)?;
    let root_id = encode_v4_handle(&root_fh)?;
    let root_attr = run_raw_timed(RPC_TIMEOUT, mount.getattr(root_fh.clone()))
        .await
        .map_err(|err| map_nfs4_connect_error(&err, uri.host(), uri.path()))?;
    if root_attr.type_ != NF4DIR {
        return Err(VfsError::NotDirectory);
    }
    let namelen =
        match run_raw_timed(RPC_TIMEOUT, mount.pathconf_with_support(root_fh.clone())).await {
            Ok(conf) if conf.available.name_max && conf.values.name_max > 0 => conf.values.name_max,
            Ok(_) => DEFAULT_NAME_MAX,
            Err(err)
                if matches!(
                    unwrap_outcome(&err),
                    NfsError::Unsupported(_)
                        | NfsError::Nfs4(
                            Nfs4ErrorCode::NFS4ERR_NOTSUPP | Nfs4ErrorCode::NFS4ERR_ATTRNOTSUPP
                        )
                ) =>
            {
                DEFAULT_NAME_MAX
            }
            Err(err) => return Err(map_nfs4_connect_error(&err, uri.host(), uri.path())),
        };
    let clone_blksize = if dialect == NfsDialect::V4_2 {
        match run_raw_timed(RPC_TIMEOUT, mount.nfs42_attributes(root_fh.clone())).await {
            Ok(attrs) => attrs.clone_blksize.filter(|&blk| blk > 0),
            Err(err) => {
                debug!(host = uri.host(), %err, "NFSv4.2 attribute probe skipped");
                None
            }
        }
    } else {
        None
    };
    Ok((root_id, namelen, clone_blksize))
}

async fn collect_pseudoroot_entries(
    base_uri: &RemoteUri,
    mount: &Arc<dyn Mount>,
    root_fh: &Bytes,
) -> VfsResult<Vec<ExportEntry>> {
    for _ in 0..=MAX_COOKIE_RESTARTS {
        match read_pseudoroot_pass(base_uri, mount, root_fh).await {
            Ok(mut entries) => {
                sort_and_dedup_exports(&mut entries);
                return Ok(entries);
            }
            Err(err) if err.is_bad_directory_cookie() => {}
            Err(err) => return Err(map_nfs4_connect_error(&err, base_uri.host(), "/")),
        }
    }
    Err(VfsError::Io(
        "NFSv4 pseudo-root changed repeatedly during export listing".to_owned(),
    ))
}

async fn read_pseudoroot_pass(
    base_uri: &RemoteUri,
    mount: &Arc<dyn Mount>,
    root_fh: &Bytes,
) -> nfs_rs::Result<Vec<ExportEntry>> {
    let mut position = DirectoryCookie::default();
    let mut seen = HashSet::from([0_u64]);
    let mut entries = Vec::new();
    for _ in 0..MAX_READDIR_PAGES {
        let page = run_raw_timed(
            RPC_TIMEOUT,
            mount.readdirplus_page(root_fh.clone(), position),
        )
        .await?;
        for raw in page.entries {
            if let Some(entry) = pseudoroot_entry(base_uri, mount, root_fh, &raw).await? {
                entries.push(entry);
                if entries.len() >= MAX_PSEUDOROOT_ENTRIES {
                    debug!(
                        limit = MAX_PSEUDOROOT_ENTRIES,
                        "truncated NFSv4 pseudo-root export listing"
                    );
                    return Ok(entries);
                }
            }
        }
        if page.eof {
            return Ok(entries);
        }
        if !seen.insert(page.next.cookie) {
            return Err(NfsError::Xdr("NFSv4 READDIR cookie repeated".to_owned()));
        }
        position = page.next;
    }
    Err(NfsError::Xdr(
        "NFSv4 pseudo-root listing exceeded maximum page count".to_owned(),
    ))
}

async fn pseudoroot_entry(
    base_uri: &RemoteUri,
    mount: &Arc<dyn Mount>,
    root_fh: &Bytes,
    raw: &ReaddirplusEntry,
) -> nfs_rs::Result<Option<ExportEntry>> {
    if decode_valid_name(&raw.file_name).is_none() {
        return Ok(None);
    }
    let is_dir = match &raw.attr {
        Some(attr) => attr.type_ == NF4DIR,
        None => {
            match run_raw_timed(RPC_TIMEOUT, mount.lookup(root_fh.clone(), &raw.file_name)).await {
                Ok(obj) => obj.attr.is_some_and(|attr| attr.type_ == NF4DIR),
                Err(err) if err.is_not_found() => false,
                Err(err) => return Err(err),
            }
        }
    };
    Ok(build_pseudoroot_export_entry(
        base_uri,
        &raw.file_name,
        is_dir,
    ))
}

pub struct Nfs4Backend {
    uri: RemoteUri,
    dialect: NfsDialect,
    root_id: RemoteId,
    shared: Arc<SharedNfs4Mount>,
    namelen: u32,
    clone_blksize: Option<u32>,
    can_copy_range: AtomicBool,
    clone_supported: AtomicBool,
    handles: Mutex<Nfs4HandleTable>,
    parents: Mutex<ParentHints>,
}

impl Nfs4Backend {
    fn lock_handles(&self) -> VfsResult<MutexGuard<'_, Nfs4HandleTable>> {
        self.handles
            .lock()
            .map_err(|_| VfsError::Io("NFSv4 handle table lock poisoned".to_owned()))
    }

    fn lock_parents(&self) -> VfsResult<MutexGuard<'_, ParentHints>> {
        self.parents
            .lock()
            .map_err(|_| VfsError::Io("NFSv4 parent map lock poisoned".to_owned()))
    }

    async fn call_idempotent<T, F, Fut>(&self, timeout: Duration, mut op: F) -> VfsResult<T>
    where
        F: FnMut(Arc<dyn Mount>) -> Fut,
        Fut: Future<Output = nfs_rs::Result<T>>,
    {
        let slot = self.shared.current().await;
        let err = match run_raw_timed(timeout, op(Arc::clone(&slot.mount))).await {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        if !is_nfs4_reconnectable(&err) {
            return Err(map_nfs4_error(&err));
        }
        let fresh = self.reconnect(&slot).await?;
        run_raw_timed(timeout, op(fresh.mount))
            .await
            .map_err(|retry_err| map_nfs4_error(&retry_err))
    }

    async fn live_mount(&self) -> VfsResult<MountSlot> {
        let slot = self.shared.current().await;
        if slot.mount.health().lifecycle == MountLifecycleState::Closed {
            self.reconnect(&slot).await
        } else {
            Ok(slot)
        }
    }

    async fn call_once<T, F, Fut>(&self, timeout: Duration, op: F) -> VfsResult<T>
    where
        F: FnOnce(Arc<dyn Mount>) -> Fut,
        Fut: Future<Output = nfs_rs::Result<T>>,
    {
        let slot = self.live_mount().await?;
        run_raw_timed(timeout, op(slot.mount))
            .await
            .map_err(|err| map_nfs4_error(&err))
    }

    async fn reconnect(&self, failed: &MountSlot) -> VfsResult<MountSlot> {
        let mut guard = self.shared.inner.write().await;
        if guard.generation != failed.generation {
            return Ok(guard.clone());
        }
        let new_gen = guard
            .generation
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("NFSv4 mount generation overflow".to_owned()))?;
        let uri = &self.uri;
        let dialect = self.dialect;
        let replacement = reconnect_with_backoff(
            reconnect_backoff_config(),
            |err: &VfsError| matches!(err, VfsError::Io(_) | VfsError::TimedOut),
            |_| async {
                open_v4_mount(uri, dialect, RECONNECT_TIMEOUT)
                    .await
                    .map_err(|err| map_nfs4_error(&err))
            },
        )
        .await?;
        let next_slot = MountSlot {
            generation: new_gen,
            mount: replacement,
        };
        // Hold shared.inner write lock across mark_reconnected (lock order: shared.inner -> handles).
        {
            let mut handles = self.lock_handles()?;
            handles.mark_reconnected(new_gen);
        }
        let previous = std::mem::replace(&mut *guard, next_slot.clone());
        drop(guard);
        unmount_quietly(&previous.mount).await;
        Ok(next_slot)
    }

    async fn try_open_with_hint(
        &self,
        slot: &MountSlot,
        fh: &Bytes,
        access: u32,
    ) -> VfsResult<Option<u64>> {
        let Some((parent, name)) = self.lock_parents()?.get(fh) else {
            return Ok(None);
        };
        match run_raw_timed(RPC_TIMEOUT, slot.mount.open(parent, &name, access)).await {
            Ok(opened) if opened.fh == *fh => Ok(Some(slot.generation)),
            Ok(opened) => {
                close_quietly(&slot.mount, opened.fh).await;
                self.lock_parents()?.remove_handle(fh);
                Ok(None)
            }
            Err(err) if is_stale_parent_hint(&err) => {
                self.lock_parents()?.remove_handle(fh);
                Ok(None)
            }
            Err(err) => Err(map_nfs4_error(&err)),
        }
    }

    async fn materialize_node(
        &self,
        mount: &Arc<dyn Mount>,
        fh: Bytes,
        attr: Option<nfs_rs::Attr>,
    ) -> VfsResult<NodeAttr> {
        let id = encode_v4_handle(&fh)?;
        let resolved = match attr {
            Some(found) => found,
            None => run_raw_timed(RPC_TIMEOUT, mount.getattr(fh))
                .await
                .map_err(|err| map_nfs4_error(&err))?,
        };
        require_nfs4_node_attr(id, &resolved)
    }

    async fn fetch_child_attr(mount: &Arc<dyn Mount>, fh: Bytes) -> VfsResult<Option<NodeAttr>> {
        let id = encode_v4_handle(&fh)?;
        match run_raw_timed(RPC_TIMEOUT, mount.getattr(fh)).await {
            Ok(attr) => Ok(nfs4_attr_to_node_attr(id, &attr)),
            Err(err) if is_child_vanished(&err) => Ok(None),
            Err(err) => Err(map_nfs4_error(&err)),
        }
    }

    async fn readdir_pass(&self, dir_fh: &Bytes) -> nfs_rs::Result<VfsResult<Vec<DirEntry>>> {
        let mount = self.shared.current().await.mount;
        let mut position = DirectoryCookie::default();
        let mut seen = HashSet::from([0_u64]);
        let mut entries = Vec::new();
        for _ in 0..MAX_READDIR_PAGES {
            let page = run_raw_timed(
                RPC_TIMEOUT,
                mount.readdirplus_page(dir_fh.clone(), position),
            )
            .await?;
            for raw in page.entries {
                match self.convert_dir_entry(&mount, dir_fh, raw).await {
                    Ok(Some((raw_fh, entry))) => {
                        if let Ok(mut hints) = self.lock_parents() {
                            hints.record(raw_fh, dir_fh.clone(), entry.name.as_bytes());
                        }
                        entries.push(entry);
                    }
                    Ok(None) => {}
                    Err(err) => return Ok(Err(err)),
                }
            }
            if page.eof {
                return Ok(Ok(entries));
            }
            if !seen.insert(page.next.cookie) {
                return Err(NfsError::Xdr("NFSv4 READDIR cookie repeated".to_owned()));
            }
            position = page.next;
        }
        Err(NfsError::Xdr(
            "NFSv4 READDIR exceeded maximum page count".to_owned(),
        ))
    }

    async fn convert_dir_entry(
        &self,
        mount: &Arc<dyn Mount>,
        dir_fh: &Bytes,
        raw: ReaddirplusEntry,
    ) -> VfsResult<Option<(Bytes, DirEntry)>> {
        let Some(name) = decode_valid_name(&raw.file_name) else {
            return Ok(None);
        };
        let handle = if raw.handle.is_empty() {
            raw.attr
                .as_ref()
                .filter(|attr| !attr.filehandle.is_empty())
                .map(|attr| attr.filehandle.clone())
        } else {
            Some(raw.handle)
        };
        let resolved = match (handle, raw.attr) {
            (Some(fh), Some(attr)) => {
                let id = encode_v4_handle(&fh)?;
                nfs4_attr_to_node_attr(id, &attr).map(|node| (fh, node))
            }
            (Some(fh), None) => Self::fetch_child_attr(mount, fh.clone())
                .await?
                .map(|node| (fh, node)),
            (None, _) => self.lookup_dir_child(mount, dir_fh, &raw.file_name).await?,
        };
        Ok(resolved.map(|(fh, attr)| (fh, DirEntry { name, attr })))
    }

    async fn lookup_dir_child(
        &self,
        mount: &Arc<dyn Mount>,
        dir_fh: &Bytes,
        raw_name: &[u8],
    ) -> VfsResult<Option<(Bytes, NodeAttr)>> {
        let obj = match run_raw_timed(RPC_TIMEOUT, mount.lookup(dir_fh.clone(), raw_name)).await {
            Ok(obj) => obj,
            Err(err) if err.is_not_found() => return Ok(None),
            Err(err) => return Err(map_nfs4_error(&err)),
        };
        let node = match obj.attr {
            Some(attr) => nfs4_attr_to_node_attr(encode_v4_handle(&obj.fh)?, &attr),
            None => Self::fetch_child_attr(mount, obj.fh.clone()).await?,
        };
        Ok(node.map(|attr| (obj.fh, attr)))
    }

    async fn commit_handle(&self, handle: WriteHandle, force: bool) -> VfsResult<()> {
        let Some(V4PendingCommit {
            fh,
            batch,
            end_seq,
            mount_gen,
        }) = self.lock_handles()?.prepare_commit(handle, force)?
        else {
            return Ok(());
        };
        let slot = self.shared.current().await;
        let outcome = if slot.generation != mount_gen {
            Err(VfsError::Io(RECONNECT_DIRTY_MSG.to_owned()))
        } else if batch.is_empty() {
            run_raw_timed(IO_RPC_TIMEOUT, slot.mount.commit(fh, 0, 0))
                .await
                .map_err(|err| map_nfs4_error(&err))
        } else {
            run_raw_timed(
                IO_RPC_TIMEOUT,
                slot.mount.commit_write_batch(fh, 0, 0, &batch),
            )
            .await
            .map_err(|err| map_nfs4_error(&err))
        };
        self.lock_handles()?
            .complete_commit(handle, end_seq, outcome)
    }

    async fn try_clone(
        &self,
        mount: &Arc<dyn Mount>,
        src_fh: &Bytes,
        src_off: u64,
        dst_fh: &Bytes,
        dst_off: u64,
        len: u64,
    ) -> VfsResult<Option<u64>> {
        if !self.clone_supported.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let Some(blk) = self.clone_blksize.map(u64::from) else {
            return Ok(None);
        };
        if !is_aligned_range(src_off, dst_off, len, blk)
            || overlaps_same_file(src_fh, src_off, dst_fh, dst_off, len)
        {
            return Ok(None);
        }
        match run_raw_timed(
            IO_RPC_TIMEOUT,
            mount.clone_range(src_fh.clone(), dst_fh.clone(), src_off, dst_off, len),
        )
        .await
        {
            Ok(()) => Ok(Some(len)),
            Err(err) if is_nfs4_copy_op_unsupported(&err) => {
                self.clone_supported.store(false, Ordering::Relaxed);
                Ok(None)
            }
            Err(err)
                if matches!(
                    unwrap_outcome(&err),
                    NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_INVAL | Nfs4ErrorCode::NFS4ERR_XDEV)
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(map_nfs4_error(&err)),
        }
    }
}

#[async_trait]
impl VfsBackend for Nfs4Backend {
    fn root_id(&self) -> RemoteId {
        self.root_id.clone()
    }

    fn capabilities(&self) -> BackendCapabilities {
        capabilities_for_dialect(self.dialect, self.can_copy_range.load(Ordering::Relaxed))
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        let stat = self
            .call_idempotent(RPC_TIMEOUT, |mount| async move { mount.fsstat().await })
            .await?;
        Ok(nfs4_fsstat_to_fs_stats(&stat, self.namelen))
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let lookup_parent = parent_fh.clone();
        let lookup_name = valid.clone();
        let obj = self
            .call_idempotent(RPC_TIMEOUT, move |mount| {
                let dir = lookup_parent.clone();
                let leaf = lookup_name.clone();
                async move { mount.lookup(dir, &leaf).await }
            })
            .await?;
        let mount = self.shared.current().await.mount;
        let attr = self
            .materialize_node(&mount, obj.fh.clone(), obj.attr)
            .await?;
        self.lock_parents()?.record(obj.fh, parent_fh, &valid);
        Ok(attr)
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        let fh = decode_v4_handle(id)?;
        let attr = self
            .call_idempotent(RPC_TIMEOUT, move |mount| {
                let target = fh.clone();
                async move { mount.getattr(target).await }
            })
            .await?;
        require_nfs4_node_attr(id.clone(), &attr)
    }

    async fn readlink(&self, id: &RemoteId) -> VfsResult<Bytes> {
        let fh = decode_v4_handle(id)?;
        self.call_idempotent(RPC_TIMEOUT, move |mount| {
            let target = fh.clone();
            async move { mount.readlink(target).await }
        })
        .await
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let dir_fh = decode_v4_handle(id)?;
        let mut reconnected = false;
        for _ in 0..=MAX_COOKIE_RESTARTS {
            let current = self.shared.current().await;
            match self.readdir_pass(&dir_fh).await {
                Ok(result) => return result,
                Err(err) if err.is_bad_directory_cookie() => {}
                Err(err) if !reconnected && is_nfs4_reconnectable(&err) => {
                    let _ = self.reconnect(&current).await?;
                    reconnected = true;
                }
                Err(err) => return Err(map_nfs4_error(&err)),
            }
        }
        Err(VfsError::Io(
            "NFSv4 directory changed repeatedly during READDIR".to_owned(),
        ))
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let fh = decode_v4_handle(id)?;
        let slot = self.live_mount().await?;
        let open_gen = self.try_open_with_hint(&slot, &fh, OPEN_READ).await?;
        let inserted = self.lock_handles()?.insert_read(fh.clone(), open_gen);
        finish_open_registration(&slot.mount, fh, open_gen.is_some(), inserted).await
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        let entry = self.lock_handles()?.read_entry(handle)?;
        if size == 0 {
            return Ok(Bytes::new());
        }
        let target = usize::try_from(size)
            .map_err(|_| VfsError::InvalidInput("read length exceeds address space".to_owned()))?;
        let mut remaining = size;
        let mut cursor = offset;
        let mut combined: Option<BytesMut> = None;
        while remaining > 0 {
            let fh = entry.fh.clone();
            let chunk = self
                .call_idempotent(IO_RPC_TIMEOUT, move |mount| {
                    let file = fh.clone();
                    let max_read = mount.get_max_read_size().max(1);
                    let count = remaining.min(max_read);
                    async move { mount.read(file, cursor, count).await }
                })
                .await?;
            let chunk_u32 = u32::try_from(chunk.len())
                .map_err(|_| VfsError::Io("NFSv4 READ chunk exceeds u32".to_owned()))?;
            if combined.is_none() && (chunk.is_empty() || chunk_u32 == remaining) {
                return Ok(chunk);
            }
            let buf = combined.get_or_insert_with(|| BytesMut::with_capacity(target));
            buf.extend_from_slice(&chunk);
            if chunk.is_empty() {
                break;
            }
            remaining = remaining.checked_sub(chunk_u32).ok_or_else(|| {
                VfsError::Io("NFSv4 READ returned more bytes than requested".to_owned())
            })?;
            cursor = cursor
                .checked_add(u64::from(chunk_u32))
                .ok_or_else(|| VfsError::InvalidInput("read offset overflow".to_owned()))?;
        }
        Ok(combined.map_or_else(Bytes::new, BytesMut::freeze))
    }

    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle> {
        let fh = decode_v4_handle(id)?;
        let signed = flags.cast_signed();
        let access = if signed & libc::O_ACCMODE == libc::O_RDWR {
            OPEN_BOTH
        } else {
            OPEN_WRITE
        };
        let sync_write = signed & (libc::O_SYNC | libc::O_DSYNC) != 0;
        let slot = self.live_mount().await?;
        let open_gen = self.try_open_with_hint(&slot, &fh, access).await?;
        if signed & libc::O_TRUNC != 0
            && let Err(err) = run_raw_timed(
                RPC_TIMEOUT,
                slot.mount
                    .setattr(fh.clone(), None, None, None, None, Some(0), None, None),
            )
            .await
        {
            if open_gen.is_some() {
                close_quietly(&slot.mount, fh).await;
            }
            return Err(map_nfs4_error(&err));
        }
        let inserted = self
            .lock_handles()?
            .insert_write(fh.clone(), open_gen, sync_write);
        finish_open_registration(&slot.mount, fh, open_gen.is_some(), inserted).await
    }

    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32> {
        let slot = self.live_mount().await?;
        let target = self.lock_handles()?.write_target(handle)?;
        let total = u32::try_from(data.len())
            .map_err(|_| VfsError::InvalidInput("write length exceeds u32".to_owned()))?;
        if total == 0 {
            return Ok(0);
        }
        let max_chunk = usize::try_from(slot.mount.get_max_write_size().max(1))
            .map_err(|_| VfsError::Io("NFSv4 write chunk exceeds address space".to_owned()))?;
        let mut written = 0_usize;
        while written < data.len() {
            let end = written + (data.len() - written).min(max_chunk);
            let chunk = data.slice(written..end);
            let sent = u32::try_from(chunk.len())
                .map_err(|_| VfsError::InvalidInput("write chunk exceeds u32".to_owned()))?;
            let written_u64 = u64::try_from(written)
                .map_err(|_| VfsError::InvalidInput("write offset overflow".to_owned()))?;
            let cursor = offset
                .checked_add(written_u64)
                .ok_or_else(|| VfsError::InvalidInput("write offset overflow".to_owned()))?;
            let outcome = run_raw_timed(
                IO_RPC_TIMEOUT,
                slot.mount.write(target.fh.clone(), cursor, chunk),
            )
            .await
            .map_err(|err| map_nfs4_error(&err))?;
            if outcome.count == 0 || outcome.count > sent {
                return Err(VfsError::Io(
                    "NFSv4 WRITE returned an invalid byte count".to_owned(),
                ));
            }
            let step = usize::try_from(outcome.count)
                .map_err(|_| VfsError::Io("NFSv4 WRITE count exceeds address space".to_owned()))?;
            let needs_flush =
                self.lock_handles()?
                    .record_write(handle, slot.generation, outcome)?;
            if needs_flush {
                self.commit_handle(handle, false).await?;
            }
            written += step;
        }
        if target.sync_write {
            self.commit_handle(handle, false).await?;
        }
        u32::try_from(written)
            .map_err(|_| VfsError::Io("written byte count exceeds u32".to_owned()))
    }

    async fn flush(&self, handle: WriteHandle) -> VfsResult<()> {
        self.commit_handle(handle, false).await
    }

    async fn fsync(&self, handle: WriteHandle, _datasync: bool) -> VfsResult<()> {
        self.commit_handle(handle, true).await
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        let Some(V4ReleaseTarget {
            fh,
            open_gen,
            prior_error,
        }) = self.lock_handles()?.remove(handle)
        else {
            return Ok(());
        };
        let close_err = match open_gen {
            Some(expected_gen) => {
                let current = self.shared.current().await;
                if current.generation == expected_gen {
                    close_on_release(&current.mount, fh).await
                } else {
                    None
                }
            }
            None => None,
        };
        prior_error.or(close_err).map_or(Ok(()), Err)
    }

    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        mode: u32,
        flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let signed = flags.cast_signed();
        let exclusive = signed & libc::O_EXCL != 0;
        let truncate = !exclusive && (signed & libc::O_TRUNC != 0);
        let sync_write = signed & (libc::O_SYNC | libc::O_DSYNC) != 0;
        let slot = self.live_mount().await?;
        // nfs-rs 0.13 keeps guarded creation pub(crate), so check existence before UNCHECKED OPEN.
        if exclusive {
            match run_raw_timed(RPC_TIMEOUT, slot.mount.lookup(parent_fh.clone(), &valid)).await {
                Ok(_) => return Err(VfsError::AlreadyExists),
                Err(err) if err.is_not_found() => {}
                Err(err) => return Err(map_nfs4_error(&err)),
            }
        }
        let obj = run_raw_timed(
            RPC_TIMEOUT,
            slot.mount
                .create(parent_fh.clone(), &valid, Some(mode & 0o7777)),
        )
        .await
        .map_err(|err| map_nfs4_error(&err))?;
        let finish = async {
            if truncate {
                run_raw_timed(
                    RPC_TIMEOUT,
                    slot.mount
                        .setattr(obj.fh.clone(), None, None, None, None, Some(0), None, None),
                )
                .await
                .map_err(|err| map_nfs4_error(&err))?;
            }
            let attr = self
                .materialize_node(
                    &slot.mount,
                    obj.fh.clone(),
                    if truncate { None } else { obj.attr },
                )
                .await?;
            let (handle, stale_open) = self.lock_handles()?.insert_write(
                obj.fh.clone(),
                Some(slot.generation),
                sync_write,
            )?;
            self.lock_parents()?
                .record(obj.fh.clone(), parent_fh, &valid);
            Ok(((attr, handle), stale_open))
        }
        .await;
        finish_open_registration(&slot.mount, obj.fh, true, finish).await
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let fh = decode_v4_handle(id)?;
        let mode = attr.mode.map(|bits| bits & 0o7777);
        let atime = attr.atime.map(timestamp_to_nfs4_time).transpose()?;
        let mtime = attr.mtime.map(timestamp_to_nfs4_time).transpose()?;
        self.call_idempotent(RPC_TIMEOUT, move |mount| {
            let target = fh.clone();
            async move {
                mount
                    .setattr(
                        target, None, mode, attr.uid, attr.gid, attr.size, atime, mtime,
                    )
                    .await
            }
        })
        .await?;
        self.getattr(id).await
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let dir = parent_fh.clone();
        let leaf = valid.clone();
        self.call_once(RPC_TIMEOUT, |mount| async move {
            mount.remove(dir, &leaf).await
        })
        .await?;
        self.lock_parents()?.remove_entry(&parent_fh, &valid);
        Ok(())
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, mode: u32) -> VfsResult<NodeAttr> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let dir = parent_fh.clone();
        let leaf = valid.clone();
        let obj = self
            .call_once(RPC_TIMEOUT, |mount| async move {
                mount.mkdir(dir, &leaf, mode & 0o7777).await
            })
            .await?;
        let mount = self.shared.current().await.mount;
        let attr = self
            .materialize_node(&mount, obj.fh.clone(), obj.attr)
            .await?;
        self.lock_parents()?.record(obj.fh, parent_fh, &valid);
        Ok(attr)
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let dir = parent_fh.clone();
        let leaf = valid.clone();
        self.call_once(
            RPC_TIMEOUT,
            |mount| async move { mount.rmdir(dir, &leaf).await },
        )
        .await?;
        self.lock_parents()?.remove_entry(&parent_fh, &valid);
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
        if flags != 0 {
            return Err(VfsError::Unsupported);
        }
        let from_name = validate_entry_name(old_name)?.as_bytes().to_vec();
        let to_name = validate_entry_name(new_name)?.as_bytes().to_vec();
        let from_fh = decode_v4_handle(old_parent)?;
        let to_fh = decode_v4_handle(new_parent)?;
        let rpc_from = from_fh.clone();
        let rpc_from_name = from_name.clone();
        let rpc_to = to_fh.clone();
        let rpc_to_name = to_name.clone();
        self.call_once(RPC_TIMEOUT, |mount| async move {
            mount
                .rename(rpc_from, &rpc_from_name, rpc_to, &rpc_to_name)
                .await
        })
        .await?;
        self.lock_parents()?
            .rename_entry(&from_fh, &from_name, &to_fh, &to_name);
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
        if !self.can_copy_range.load(Ordering::Relaxed) {
            return Err(VfsError::Unsupported);
        }
        if len == 0 {
            return Ok(0);
        }
        let src_entry = self.lock_handles()?.read_entry(src)?;
        let dst_target = self.lock_handles()?.write_target(dst)?;
        let slot = self.shared.current().await;
        if src_entry.open_gen != Some(slot.generation)
            || dst_target.open_gen != Some(slot.generation)
        {
            return Err(VfsError::Unsupported);
        }
        self.commit_handle(dst, false).await?;
        if let Some(cloned) = self
            .try_clone(
                &slot.mount,
                &src_entry.fh,
                src_off,
                &dst_target.fh,
                dst_off,
                len,
            )
            .await?
        {
            return Ok(cloned);
        }
        if src_entry.fh == dst_target.fh {
            return Err(VfsError::Unsupported);
        }
        match run_raw_timed(
            IO_RPC_TIMEOUT,
            slot.mount
                .copy_range(src_entry.fh, dst_target.fh, src_off, dst_off, len),
        )
        .await
        {
            Ok(copied) => Ok(copied.count),
            Err(err) if is_nfs4_copy_op_unsupported(&err) => {
                self.can_copy_range.store(false, Ordering::Relaxed);
                Err(VfsError::Unsupported)
            }
            Err(err)
                if matches!(
                    unwrap_outcome(&err),
                    NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_XDEV)
                ) =>
            {
                Err(VfsError::Unsupported)
            }
            Err(err) => Err(map_nfs4_error(&err)),
        }
    }
}

fn is_aligned_range(src_off: u64, dst_off: u64, len: u64, block_size: u64) -> bool {
    block_size > 0
        && src_off.is_multiple_of(block_size)
        && dst_off.is_multiple_of(block_size)
        && len.is_multiple_of(block_size)
}

fn overlaps_same_file(
    src_fh: &Bytes,
    src_off: u64,
    dst_fh: &Bytes,
    dst_off: u64,
    len: u64,
) -> bool {
    if src_fh != dst_fh {
        return false;
    }
    let (Some(src_end), Some(dst_end)) = (src_off.checked_add(len), dst_off.checked_add(len))
    else {
        return true;
    };
    src_off < dst_end && dst_off < src_end
}

fn is_child_vanished(err: &NfsError) -> bool {
    matches!(
        unwrap_outcome(err),
        NfsError::Nfs4(
            Nfs4ErrorCode::NFS4ERR_NOENT
                | Nfs4ErrorCode::NFS4ERR_STALE
                | Nfs4ErrorCode::NFS4ERR_FHEXPIRED
        )
    )
}

fn is_stale_parent_hint(err: &NfsError) -> bool {
    is_child_vanished(err)
        || matches!(
            unwrap_outcome(err),
            NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_NOTDIR)
        )
}

async fn finish_open_registration<T>(
    mount: &Arc<dyn Mount>,
    fh: Bytes,
    opened: bool,
    outcome: VfsResult<(T, bool)>,
) -> VfsResult<T> {
    match outcome {
        Ok((value, stale_open)) => {
            if stale_open {
                close_quietly(mount, fh).await;
            }
            Ok(value)
        }
        Err(err) => {
            if opened {
                close_quietly(mount, fh).await;
            }
            Err(err)
        }
    }
}

async fn close_on_release(mount: &Arc<dyn Mount>, fh: Bytes) -> Option<VfsError> {
    match tokio::time::timeout(CLOSE_TIMEOUT, mount.close(fh)).await {
        Ok(Ok(())) => None,
        Ok(Err(err)) => {
            warn!(%err, "NFSv4 CLOSE failed during release");
            Some(map_nfs4_error(&err))
        }
        Err(_) => {
            warn!("NFSv4 CLOSE timed out during release");
            Some(VfsError::TimedOut)
        }
    }
}

async fn run_raw_timed<T, Fut: Future<Output = nfs_rs::Result<T>>>(
    timeout: Duration,
    fut: Fut,
) -> nfs_rs::Result<T> {
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| NfsError::Io(std::io::Error::from(ErrorKind::TimedOut)))?
}

async fn close_quietly(mount: &Arc<dyn Mount>, fh: Bytes) {
    match tokio::time::timeout(CLOSE_TIMEOUT, mount.close(fh)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => debug!(%err, "NFSv4 cleanup CLOSE failed"),
        Err(_) => debug!("NFSv4 cleanup CLOSE timed out"),
    }
}

async fn unmount_quietly(mount: &Arc<dyn Mount>) {
    match tokio::time::timeout(UMOUNT_TIMEOUT, mount.umount()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => debug!(%err, "NFSv4 unmount failed"),
        Err(_) => debug!("NFSv4 unmount timed out"),
    }
}
