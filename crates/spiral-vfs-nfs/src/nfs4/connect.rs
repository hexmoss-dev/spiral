use std::collections::HashSet;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use nfs_rs::{
    BoxedRpcStream, Dialer, DirectoryCookie, Endpoint, Mount, MountOptions, Nfs4ErrorCode,
    NfsError, ReaddirplusEntry, TcpDialer, mount_with,
};
use rustix::process::{getgid, getuid};
use spiral_vfs_common::{ExportEntry, RemoteUri};
use spiral_vfs_fuse::{RemoteId, VfsError, VfsResult, order_fallback_addrs};
use tracing::debug;

use super::{
    ActiveNfs4Mount, MAX_COOKIE_RESTARTS, MAX_READDIR_PAGES, Nfs4Backend, SharedNfs4Mount,
    V4ConnectOutcome, run_raw_timed, unmount_quietly,
};
use crate::client::{CONNECT_TIMEOUT, DNS_TIMEOUT, MOUNT_TIMEOUT, RPC_TIMEOUT, ensure_nfs_scheme};
use crate::dialect::{NfsDialect, next_dialect, unwrap_outcome};
use crate::error::map_nfs4_connect_error;
use crate::export::{build_pseudoroot_export_entry, decode_valid_name, sort_and_dedup_exports};
use crate::handle::encode_v4_handle;
use crate::nfs4_state::{Nfs4HandleTable, ParentHints};
use crate::types::{DEFAULT_NAME_MAX, NF4DIR};

const NFS4_DEFAULT_PORT: u16 = 2049;
const MAX_PSEUDOROOT_ENTRIES: usize = 4_096;

struct UnprivilegedDialer {
    connect_timeout: Duration,
    fallback_ips: Vec<IpAddr>,
}

#[async_trait]
impl Dialer for UnprivilegedDialer {
    async fn resolve(&self, host: &str, port: u16) -> std::io::Result<Vec<Endpoint>> {
        let lookup = tokio::time::timeout(DNS_TIMEOUT, TcpDialer::new(true).resolve(host, port))
            .await
            .map_err(|_| std::io::Error::from(ErrorKind::TimedOut));
        match lookup {
            Ok(Ok(endpoints)) if !endpoints.is_empty() => Ok(endpoints),
            Ok(Ok(_)) if !self.fallback_ips.is_empty() => {
                Ok(order_fallback_addrs(&self.fallback_ips, port)
                    .into_iter()
                    .map(Endpoint::from)
                    .collect())
            }
            Ok(Ok(endpoints)) => Ok(endpoints),
            Ok(Err(err)) | Err(err) => {
                if !self.fallback_ips.is_empty() {
                    return Ok(order_fallback_addrs(&self.fallback_ips, port)
                        .into_iter()
                        .map(Endpoint::from)
                        .collect());
                }
                Err(err)
            }
        }
    }

    async fn dial(&self, endpoint: &Endpoint) -> std::io::Result<BoxedRpcStream> {
        tokio::time::timeout(self.connect_timeout, TcpDialer::new(true).dial(endpoint))
            .await
            .map_err(|_| std::io::Error::from(ErrorKind::TimedOut))?
    }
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

pub async fn connect_v4(uri: &RemoteUri, fallback_ips: &[IpAddr]) -> V4ConnectOutcome {
    if let Err(err) = ensure_nfs_scheme(uri) {
        return V4ConnectOutcome::Failed(err);
    }
    let (dialect, mount) = match negotiate_v4_mount(uri, fallback_ips).await {
        Ok(pair) => pair,
        Err((true, err)) => return V4ConnectOutcome::FallbackToV3(err),
        Err((false, err)) => return V4ConnectOutcome::Failed(err),
    };
    match initialize_v4_backend(uri, fallback_ips, dialect, mount).await {
        Ok((backend, active)) => V4ConnectOutcome::Connected(Box::new(backend), active),
        Err(err) => V4ConnectOutcome::Failed(err),
    }
}

pub async fn list_pseudoroot_exports(
    uri: &RemoteUri,
    fallback_ips: &[IpAddr],
) -> VfsResult<Vec<ExportEntry>> {
    ensure_nfs_scheme(uri)?;
    let root_uri = uri.host_only_uri();
    let (_dialect, mount) = negotiate_v4_mount(&root_uri, fallback_ips)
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
    fallback_ips: &[IpAddr],
) -> Result<(NfsDialect, Arc<dyn Mount>), (bool, VfsError)> {
    let mut dialect = NfsDialect::V4_2;
    loop {
        match open_v4_mount(uri, fallback_ips, dialect, CONNECT_TIMEOUT).await {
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

pub(super) async fn open_v4_mount(
    uri: &RemoteUri,
    fallback_ips: &[IpAddr],
    dialect: NfsDialect,
    connect_timeout: Duration,
) -> nfs_rs::Result<Arc<dyn Mount>> {
    let uid = getuid().as_raw();
    let gid = getgid().as_raw();
    let url = build_v4_mount_url(uri, dialect, uid, gid)
        .map_err(|err| NfsError::InvalidInput(err.to_string()))?;
    let options = MountOptions::from_url(&url)?;
    let dialer = Arc::new(UnprivilegedDialer {
        connect_timeout,
        fallback_ips: fallback_ips.to_vec(),
    });
    let boxed = run_raw_timed(MOUNT_TIMEOUT, mount_with(options, dialer)).await?;
    Ok(Arc::from(boxed))
}

async fn initialize_v4_backend(
    uri: &RemoteUri,
    fallback_ips: &[IpAddr],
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
        fallback_ips: fallback_ips.to_vec(),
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
