use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nfs3_client::net::Connector;
use nfs3_client::nfs3_types::mount::{self, dirpath};
use nfs3_client::nfs3_types::nfs3::{
    self, FSINFO3args, FSINFO3res, GETATTR3args, GETATTR3res, LOOKUP3args, LOOKUP3res, Nfs3Option,
    PATHCONF3args, PATHCONF3res, ftype3, nfs_fh3, nfsstat3,
};
use nfs3_client::nfs3_types::portmap::{IPPROTO_TCP, PMAP_PORT};
use nfs3_client::nfs3_types::rpc::{auth_unix, opaque_auth};
use nfs3_client::tokio::{TokioConnector, TokioIo};
use nfs3_client::{MountClient, Nfs3Client, Nfs3ConnectionBuilder, PortmapperClient, RpcError};
use rustix::process::{getgid, getuid};
use spiral_vfs_common::{ExportEntry, RemoteUri, Scheme};
use spiral_vfs_fuse::{
    BackoffConfig, VfsError, VfsResult, reconnect_with_backoff, validate_entry_name,
};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tracing::debug;

use crate::error::{
    is_retryable_rpc_error, map_connect_error, map_connect_nfs_stat, map_connect_rpc_error,
    map_portmap_error, map_rpc_error,
};
use crate::export::{
    build_export_entry, normalize_export_path, resolve_export_prefix, sort_and_dedup_exports,
};
use crate::types::{DEFAULT_NAME_MAX, TransferLimits};

pub const DNS_TIMEOUT: Duration = Duration::from_secs(10);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const EXPORT_PMAP_TIMEOUT: Duration = Duration::from_secs(5);
pub const RECONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const MOUNT_TIMEOUT: Duration = Duration::from_secs(30);
pub const RPC_TIMEOUT: Duration = Duration::from_secs(30);
pub const IO_RPC_TIMEOUT: Duration = Duration::from_mins(1);
pub const UMOUNT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_MACHINENAME_LEN: usize = 255;

type BoxRpcFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send + 'a>>;
pub type TcpNfsClient = Nfs3Client<TokioIo<TcpStream>>;

#[derive(Clone)]
pub struct ActiveMount {
    mount_addr: SocketAddr,
    export_path: dirpath<'static>,
    credential: opaque_auth<'static>,
}

impl ActiveMount {
    pub async fn unmount(self) {
        let result = tokio::time::timeout(UMOUNT_TIMEOUT, async move {
            let io = TokioConnector.connect(self.mount_addr).await?;
            let mut client =
                MountClient::new_with_auth(io, self.credential, opaque_auth::default());
            client
                .umnt(self.export_path)
                .await
                .map_err(|err| std::io::Error::other(err.to_string()))
        })
        .await;
        match result {
            Ok(Ok(())) => {}
            Ok(Err(err)) => debug!(addr = %self.mount_addr, %err, "NFS MOUNTPROC3_UMNT failed"),
            Err(_) => debug!(addr = %self.mount_addr, "NFS MOUNTPROC3_UMNT timed out"),
        }
    }
}

pub struct MountedSession {
    pub session: NfsSession,
    pub root_fh: nfs_fh3,
    pub limits: TransferLimits,
    pub namelen: u32,
}

#[derive(Clone)]
struct NfsEndpoint {
    addr: SocketAddr,
    credential: opaque_auth<'static>,
}

pub struct NfsSession {
    endpoint: NfsEndpoint,
    client: Mutex<Option<TcpNfsClient>>,
}

impl NfsSession {
    fn new(addr: SocketAddr, credential: opaque_auth<'static>, client: TcpNfsClient) -> Self {
        Self {
            endpoint: NfsEndpoint { addr, credential },
            client: Mutex::new(Some(client)),
        }
    }

    pub async fn call_idempotent<T, F>(&self, timeout: Duration, op: F) -> VfsResult<T>
    where
        F: for<'a> FnMut(&'a mut TcpNfsClient) -> BoxRpcFuture<'a, T> + Send,
    {
        self.call_rpc(timeout, true, op).await
    }

    pub async fn call_once<T, F>(&self, timeout: Duration, op: F) -> VfsResult<T>
    where
        F: for<'a> FnMut(&'a mut TcpNfsClient) -> BoxRpcFuture<'a, T> + Send,
    {
        self.call_rpc(timeout, false, op).await
    }

    async fn call_rpc<T, F>(
        &self,
        timeout: Duration,
        retry_transport: bool,
        mut op: F,
    ) -> VfsResult<T>
    where
        F: for<'a> FnMut(&'a mut TcpNfsClient) -> BoxRpcFuture<'a, T> + Send,
    {
        let mut guard = self.client.lock().await;
        if guard.is_none() {
            *guard = Some(connect_nfs_with_backoff(&self.endpoint).await?);
        }
        let err = match invoke_slot(&mut guard, timeout, &mut op).await {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        let should_retry = matches!(err, RpcError::ConnectionUnusable)
            || (retry_transport && is_retryable_rpc_error(&err));
        if !should_retry {
            return Err(map_rpc_error(&err));
        }
        *guard = None;
        *guard = Some(connect_nfs_with_backoff(&self.endpoint).await?);
        invoke_slot(&mut guard, timeout, &mut op)
            .await
            .map_err(|retry_err| map_rpc_error(&retry_err))
    }
}

async fn invoke_slot<T, F>(
    slot: &mut Option<TcpNfsClient>,
    timeout: Duration,
    op: &mut F,
) -> Result<T, RpcError>
where
    F: for<'a> FnMut(&'a mut TcpNfsClient) -> BoxRpcFuture<'a, T> + Send,
{
    let Some(client) = slot.as_mut() else {
        return Err(RpcError::ConnectionUnusable);
    };
    match tokio::time::timeout(timeout, op(client)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => {
            if !err.is_connection_reusable() {
                *slot = None;
            }
            Err(err)
        }
        Err(_) => {
            *slot = None;
            Err(RpcError::Io(std::io::Error::from(
                std::io::ErrorKind::TimedOut,
            )))
        }
    }
}

pub const fn reconnect_backoff_config() -> BackoffConfig {
    BackoffConfig {
        initial: Duration::from_millis(250),
        max: Duration::from_secs(4),
        max_attempts: 4,
    }
}

async fn connect_nfs_with_backoff(endpoint: &NfsEndpoint) -> VfsResult<TcpNfsClient> {
    reconnect_with_backoff(
        reconnect_backoff_config(),
        |err| matches!(err, VfsError::Io(_) | VfsError::TimedOut),
        |_| async {
            let io = connect_tcp(endpoint.addr, RECONNECT_TIMEOUT).await?;
            Ok(Nfs3Client::new_with_auth(
                io,
                endpoint.credential.clone(),
                opaque_auth::default(),
            ))
        },
    )
    .await
}

pub async fn list_server_exports(uri: &RemoteUri) -> VfsResult<Vec<ExportEntry>> {
    ensure_nfs_scheme(uri)?;
    let credential = build_auth_unix()?;
    let (ip, mut pmap) = connect_portmapper(uri.host(), EXPORT_PMAP_TIMEOUT).await?;
    let mount_port = query_port(&mut pmap, mount::PROGRAM, mount::VERSION).await?;
    drop(pmap);
    let raw_exports = fetch_exports(ip, mount_port, credential, uri.host()).await?;
    let mut entries: Vec<ExportEntry> = raw_exports
        .into_iter()
        .filter_map(|(dir, groups)| {
            let refs: Vec<&[u8]> = groups.iter().map(Vec::as_slice).collect();
            build_export_entry(uri, &dir, &refs)
        })
        .collect();
    sort_and_dedup_exports(&mut entries);
    Ok(entries)
}

pub async fn connect_mount(uri: &RemoteUri) -> VfsResult<(MountedSession, ActiveMount)> {
    ensure_nfs_scheme(uri)?;
    let credential = build_auth_unix()?;
    let (ip, mut pmap) = connect_portmapper(uri.host(), CONNECT_TIMEOUT).await?;
    let mount_port = query_port(&mut pmap, mount::PROGRAM, mount::VERSION).await?;
    let nfs_port = match uri.port() {
        Some(port) => port,
        None => query_port(&mut pmap, nfs3::PROGRAM, nfs3::VERSION).await?,
    };
    drop(pmap);
    let (export_path, subpath) =
        select_export_and_subpath(uri, ip, mount_port, credential.clone()).await;

    let connection = tokio::time::timeout(
        MOUNT_TIMEOUT,
        Nfs3ConnectionBuilder::new(TokioConnector, ip.to_string(), &export_path)
            .connect_from_privileged_port(false)
            .mount_port(mount_port)
            .nfs3_port(nfs_port)
            .credential(credential.clone())
            .mount(),
    )
    .await
    .map_err(|_| VfsError::TimedOut)?
    .map_err(|err| map_connect_error(&err, uri.host(), &export_path))?;

    let export_fh = connection.root_nfs_fh3();
    let active = ActiveMount {
        mount_addr: SocketAddr::new(ip, connection.mount_port),
        export_path: connection.mount_path.clone(),
        credential: credential.clone(),
    };
    let mut client = connection.into_nfs3_client();
    let initialized =
        initialize_root(&mut client, export_fh, &subpath, uri.host(), &export_path).await;
    match initialized {
        Ok((root_fh, limits, namelen)) => {
            let session = NfsSession::new(SocketAddr::new(ip, nfs_port), credential, client);
            Ok((
                MountedSession {
                    session,
                    root_fh,
                    limits,
                    namelen,
                },
                active,
            ))
        }
        Err(err) => {
            active.unmount().await;
            Err(err)
        }
    }
}

async fn select_export_and_subpath(
    uri: &RemoteUri,
    ip: IpAddr,
    mount_port: u16,
    credential: opaque_auth<'static>,
) -> (String, Vec<String>) {
    match fetch_exports(ip, mount_port, credential, uri.host()).await {
        Ok(raw_exports) => {
            let paths: Vec<&str> = raw_exports
                .iter()
                .filter_map(|(dir, _)| std::str::from_utf8(dir).ok())
                .collect();
            resolve_export_prefix(uri.path(), &paths)
        }
        Err(err) => {
            debug!(
                host = uri.host(),
                %err,
                "MOUNTPROC3_EXPORT unavailable; mounting requested path directly"
            );
            (normalize_export_path(uri.path()), Vec::new())
        }
    }
}

async fn initialize_root(
    client: &mut TcpNfsClient,
    export_fh: nfs_fh3,
    subpath: &[String],
    host: &str,
    export_path: &str,
) -> VfsResult<(nfs_fh3, TransferLimits, u32)> {
    let limits = probe_fsinfo(client, export_fh.clone(), host, export_path).await?;
    let namelen = probe_name_max(client, export_fh.clone(), host, export_path).await?;
    let root_fh = walk_subpath(client, export_fh, subpath, host, export_path).await?;
    Ok((root_fh, limits, namelen))
}

async fn probe_fsinfo(
    client: &mut TcpNfsClient,
    fsroot: nfs_fh3,
    host: &str,
    export_path: &str,
) -> VfsResult<TransferLimits> {
    let reply = tokio::time::timeout(RPC_TIMEOUT, client.fsinfo(&FSINFO3args { fsroot }))
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_connect_rpc_error(&err, host, export_path))?;
    match reply {
        FSINFO3res::Ok(ok) => Ok(TransferLimits::from_fsinfo(&ok)),
        FSINFO3res::Err((nfsstat3::NFS3ERR_NOTSUPP, _)) => Ok(TransferLimits::default()),
        FSINFO3res::Err((stat, _)) => Err(map_connect_nfs_stat(stat, host, export_path)),
    }
}

async fn probe_name_max(
    client: &mut TcpNfsClient,
    object: nfs_fh3,
    host: &str,
    export_path: &str,
) -> VfsResult<u32> {
    let reply = tokio::time::timeout(RPC_TIMEOUT, client.pathconf(&PATHCONF3args { object }))
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_connect_rpc_error(&err, host, export_path))?;
    match reply {
        PATHCONF3res::Ok(ok) if ok.name_max > 0 => Ok(ok.name_max),
        PATHCONF3res::Ok(_) | PATHCONF3res::Err((nfsstat3::NFS3ERR_NOTSUPP, _)) => {
            Ok(DEFAULT_NAME_MAX)
        }
        PATHCONF3res::Err((stat, _)) => Err(map_connect_nfs_stat(stat, host, export_path)),
    }
}

async fn walk_subpath(
    client: &mut TcpNfsClient,
    mut current: nfs_fh3,
    subpath: &[String],
    host: &str,
    export_path: &str,
) -> VfsResult<nfs_fh3> {
    let mut last_type = if subpath.is_empty() {
        Some(ftype3::NF3DIR)
    } else {
        None
    };
    for component in subpath {
        let valid = validate_entry_name(component)?;
        let args = LOOKUP3args {
            what: crate::types::owned_diropargs(current, valid),
        };
        let reply = tokio::time::timeout(RPC_TIMEOUT, client.lookup(&args))
            .await
            .map_err(|_| VfsError::TimedOut)?
            .map_err(|err| map_connect_rpc_error(&err, host, export_path))?;
        match reply {
            LOOKUP3res::Ok(ok) => {
                current = ok.object;
                last_type = match ok.obj_attributes {
                    Nfs3Option::Some(attr) => Some(attr.type_),
                    Nfs3Option::None => None,
                };
            }
            LOOKUP3res::Err((stat, _)) => {
                return Err(map_connect_nfs_stat(stat, host, export_path));
            }
        }
    }
    let final_type = match last_type {
        Some(kind) => kind,
        None => fetch_node_type(client, current.clone(), host, export_path).await?,
    };
    if final_type != ftype3::NF3DIR {
        return Err(VfsError::NotDirectory);
    }
    Ok(current)
}

async fn fetch_node_type(
    client: &mut TcpNfsClient,
    object: nfs_fh3,
    host: &str,
    export_path: &str,
) -> VfsResult<ftype3> {
    let reply = tokio::time::timeout(RPC_TIMEOUT, client.getattr(&GETATTR3args { object }))
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_connect_rpc_error(&err, host, export_path))?;
    match reply {
        GETATTR3res::Ok(ok) => Ok(ok.obj_attributes.type_),
        GETATTR3res::Err((stat, _)) => Err(map_connect_nfs_stat(stat, host, export_path)),
    }
}

async fn fetch_exports(
    ip: IpAddr,
    mount_port: u16,
    credential: opaque_auth<'static>,
    host: &str,
) -> VfsResult<Vec<(Vec<u8>, Vec<Vec<u8>>)>> {
    let io = connect_tcp(SocketAddr::new(ip, mount_port), CONNECT_TIMEOUT).await?;
    let mut client = MountClient::new_with_auth(io, credential, opaque_auth::default());
    let listed = tokio::time::timeout(RPC_TIMEOUT, client.export())
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_connect_rpc_error(&err, host, "/"))?;
    Ok(listed
        .into_inner()
        .into_iter()
        .map(|node| {
            let dir = node.ex_dir.0.as_ref().to_vec();
            let groups = node
                .ex_groups
                .into_inner()
                .into_iter()
                .map(|group| group.0.as_ref().to_vec())
                .collect();
            (dir, groups)
        })
        .collect())
}

async fn connect_portmapper(
    host: &str,
    connect_timeout: Duration,
) -> VfsResult<(IpAddr, PortmapperClient<TokioIo<TcpStream>>)> {
    let addrs = resolve_host_addrs(host, PMAP_PORT).await?;
    let mut last_err = VfsError::Io(format!("unable to reach portmapper on {host}"));
    for addr in addrs {
        match connect_tcp(addr, connect_timeout).await {
            Ok(io) => return Ok((addr.ip(), PortmapperClient::new(io))),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

async fn query_port(
    pmap: &mut PortmapperClient<TokioIo<TcpStream>>,
    program: u32,
    version: u32,
) -> VfsResult<u16> {
    tokio::time::timeout(RPC_TIMEOUT, pmap.getport(program, version, IPPROTO_TCP))
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_portmap_error(&err))
}

async fn resolve_host_addrs(host: &str, port: u16) -> VfsResult<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let resolved: Vec<SocketAddr> =
        tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host, port)))
            .await
            .map_err(|_| VfsError::TimedOut)?
            .map_err(|err| VfsError::from_io(&err))?
            .collect();
    if resolved.is_empty() {
        return Err(VfsError::Io(format!(
            "host {host} resolved to no addresses"
        )));
    }
    Ok(resolved)
}

async fn connect_tcp(addr: SocketAddr, timeout: Duration) -> VfsResult<TokioIo<TcpStream>> {
    tokio::time::timeout(timeout, TokioConnector.connect(addr))
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| VfsError::from_io(&err))
}

pub fn ensure_nfs_scheme(uri: &RemoteUri) -> VfsResult<()> {
    if uri.scheme() != Scheme::Nfs {
        return Err(VfsError::InvalidInput(format!(
            "unsupported scheme for NFS worker: {}",
            uri.scheme().as_str()
        )));
    }
    Ok(())
}

fn build_auth_unix() -> VfsResult<opaque_auth<'static>> {
    let stamp = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(elapsed) => u32::try_from(elapsed.as_secs() & u64::from(u32::MAX))
            .expect("32-bit masked timestamp fits in u32"),
        Err(_) => 0,
    };
    let machine = read_machine_name();
    let uid = getuid().as_raw();
    let gid = getgid().as_raw();
    let params = auth_unix::new(stamp, &machine, uid, gid, Vec::new())
        .map_err(|err| VfsError::InvalidInput(format!("failed to construct AUTH_UNIX: {err}")))?;
    opaque_auth::auth_unix(&params)
        .map_err(|err| VfsError::InvalidInput(format!("failed to encode AUTH_UNIX: {err}")))
}

fn read_machine_name() -> Vec<u8> {
    let Ok(raw) = std::fs::read("/proc/sys/kernel/hostname") else {
        return b"localhost".to_vec();
    };
    let end = raw
        .iter()
        .position(|&byte| matches!(byte, b'\n' | b'\r' | b'\0'))
        .unwrap_or(raw.len())
        .min(MAX_MACHINENAME_LEN);
    if end == 0 {
        b"localhost".to_vec()
    } else {
        raw[..end].to_vec()
    }
}
