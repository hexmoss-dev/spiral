use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use smb2::client::{Connection, Session, shares};
use smb2::rpc::srvsvc::ShareInfo;
use smb2::transport::{ConnectOptions, ReceiveProgress, TcpTransport, TransportReceive};
use smb2::types::{Dialect, SessionId};
use smb2::{Error as SmbError, Tree};
use spiral_vfs_fuse::{
    BackoffConfig, VfsError, VfsResult, reconnect_with_backoff, resolve_host_addrs,
};
use tokio::sync::{Mutex, RwLock};
use tracing::warn;

use crate::auth::SecretCredentials;
use crate::error::{DialError, is_connection_error, map_negotiate_error, map_smb_error};
use crate::path::{SmbHost, SmbTarget, format_socket_addr, split_domain_user};

const SMB1_PROTOCOL_ID: &[u8; 4] = b"\xffSMB";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const INITIAL_EPOCH: u64 = 1;

struct Smb1DetectReceive {
    inner: Arc<TcpTransport>,
    checked: AtomicBool,
    saw_smb1: Arc<AtomicBool>,
}

#[async_trait]
impl TransportReceive for Smb1DetectReceive {
    async fn receive(&self) -> smb2::Result<Vec<u8>> {
        let frame = self.inner.receive().await?;
        if !self.checked.swap(true, Ordering::AcqRel) && frame.starts_with(SMB1_PROTOCOL_ID) {
            self.saw_smb1.store(true, Ordering::Release);
        }
        Ok(frame)
    }

    fn receive_progress(&self) -> Option<Arc<ReceiveProgress>> {
        self.inner.receive_progress()
    }
}

pub struct LiveSession {
    pub conn: Connection,
    pub tree: Arc<Tree>,
    pub epoch: u64,
    pub max_read_size: u32,
    pub max_write_size: u32,
    previous_session_id: Option<SessionId>,
}

impl LiveSession {
    pub fn previous_session(&self) -> Option<SessionId> {
        self.previous_session_id
    }
}

pub struct SessionManager {
    target: SmbTarget,
    creds: SecretCredentials,
    backoff: BackoffConfig,
    epoch: AtomicU64,
    state: RwLock<Arc<LiveSession>>,
    reconnect_gate: Mutex<()>,
}

impl SessionManager {
    pub fn new(target: SmbTarget, creds: SecretCredentials, initial: LiveSession) -> Self {
        let epoch = initial.epoch;
        Self {
            target,
            creds,
            backoff: BackoffConfig::default(),
            epoch: AtomicU64::new(epoch),
            state: RwLock::new(Arc::new(initial)),
            reconnect_gate: Mutex::new(()),
        }
    }

    pub fn target(&self) -> &SmbTarget {
        &self.target
    }

    pub fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub async fn current(&self) -> Arc<LiveSession> {
        Arc::clone(&*self.state.read().await)
    }

    pub async fn current_connected(&self) -> VfsResult<Arc<LiveSession>> {
        let session = self.current().await;
        if session.conn.is_disconnected() {
            return self.reconnect(session.epoch).await;
        }
        Ok(session)
    }

    pub async fn reconnect(&self, failed_epoch: u64) -> VfsResult<Arc<LiveSession>> {
        let _guard = self.reconnect_gate.lock().await;
        let existing = self.current().await;
        if existing.epoch != failed_epoch && !existing.conn.is_disconnected() {
            return Ok(existing);
        }
        let next_epoch = existing
            .epoch
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("SMB session epoch overflow".to_owned()))?;
        let previous = existing.previous_session();
        let reconnected =
            reconnect_with_backoff(self.backoff, DialError::is_transient, |attempt| {
                warn!(
                    attempt,
                    addr = self.target.addr.as_str(),
                    share = self.target.share.as_str(),
                    "reconnecting dropped SMB session"
                );
                dial_share_with_epoch(&self.target, &self.creds, previous, next_epoch)
            })
            .await
            .map_err(DialError::into_vfs)?;

        let shared = Arc::new(reconnected);
        *self.state.write().await = Arc::clone(&shared);
        self.epoch.store(next_epoch, Ordering::Release);
        Ok(shared)
    }

    pub async fn run_idempotent<T, F, Fut>(&self, mut operation: F) -> VfsResult<T>
    where
        F: FnMut(Arc<LiveSession>) -> Fut,
        Fut: Future<Output = smb2::Result<T>>,
    {
        let session = self.current_connected().await?;
        match operation(Arc::clone(&session)).await {
            Ok(value) => Ok(value),
            Err(err) if is_connection_error(&err) => {
                let refreshed = self.reconnect(session.epoch).await?;
                operation(refreshed)
                    .await
                    .map_err(|retry| map_smb_error(&retry))
            }
            Err(err) => Err(map_smb_error(&err)),
        }
    }
}

async fn connect_tcp_transport(
    addr: &str,
    server_name: &str,
    port: u16,
    fallback_ips: &[IpAddr],
) -> Result<Arc<TcpTransport>, DialError> {
    if fallback_ips.is_empty() {
        return TcpTransport::connect_with(addr, ConnectOptions::with_timeout(CONNECT_TIMEOUT))
            .await
            .map(Arc::new)
            .map_err(|err| DialError::from_connect_error(&err));
    }
    let resolved = resolve_host_addrs(server_name, port, fallback_ips, CONNECT_TIMEOUT)
        .await
        .map_err(DialError::Transient)?;
    let mut last_err = None;
    for socket_addr in resolved {
        let endpoint = format_socket_addr(&socket_addr.ip().to_string(), socket_addr.port());
        match TcpTransport::connect_with(&endpoint, ConnectOptions::with_timeout(CONNECT_TIMEOUT))
            .await
        {
            Ok(transport) => return Ok(Arc::new(transport)),
            Err(err) => last_err = Some(DialError::from_connect_error(&err)),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        DialError::Transient(VfsError::Io(format!("unable to reach SMB server {addr}")))
    }))
}

pub async fn dial_connection(
    addr: &str,
    server_name: &str,
    port: u16,
    fallback_ips: &[IpAddr],
    creds: &SecretCredentials,
    previous_session: Option<SessionId>,
) -> Result<Connection, DialError> {
    let transport = connect_tcp_transport(addr, server_name, port, fallback_ips).await?;
    let saw_smb1 = Arc::new(AtomicBool::new(false));
    let receiver = Smb1DetectReceive {
        inner: Arc::clone(&transport),
        checked: AtomicBool::new(false),
        saw_smb1: Arc::clone(&saw_smb1),
    };
    let mut conn = Connection::from_transport(
        Box::new(transport),
        Box::new(receiver),
        server_name.to_owned(),
    );
    conn.set_compression_requested(true);
    conn.set_response_timeout(Some(RESPONSE_TIMEOUT));
    conn.set_keepalive(Some(KEEPALIVE_INTERVAL));
    conn.negotiate()
        .await
        .map_err(|err| map_negotiate_error(&err, saw_smb1.load(Ordering::Acquire)))?;
    ensure_smb2_or_newer(&conn)?;

    if !creds.anonymous
        && let Some(prev) = previous_session
        && prev != SessionId::NONE
    {
        conn.set_previous_session_id(prev);
    }
    let (raw_user, password, raw_domain) = creds.wire_fields();
    let (domain, username) = split_domain_user(raw_user, raw_domain);
    Session::setup(&mut conn, username, password, domain)
        .await
        .map_err(|err| DialError::from_connect_error(&err))?;
    Ok(conn)
}

pub async fn dial_and_list_exports(
    host: &SmbHost,
    creds: &SecretCredentials,
) -> Result<Vec<ShareInfo>, DialError> {
    let mut conn = dial_connection(
        &host.addr,
        &host.server_name,
        host.port,
        &host.fallback_ips,
        creds,
        None,
    )
    .await?;
    shares::list_shares(&mut conn)
        .await
        .map_err(|err| map_export_error(&err))
}

pub async fn dial_share(
    target: &SmbTarget,
    creds: &SecretCredentials,
) -> Result<LiveSession, DialError> {
    let session = dial_share_with_epoch(target, creds, None, INITIAL_EPOCH).await?;
    if !target.base_prefix.is_empty() {
        let mut conn = session.conn.clone();
        let info = session
            .tree
            .stat(&mut conn, &target.base_prefix)
            .await
            .map_err(|err| DialError::from_connect_error(&err))?;
        if !info.is_directory {
            return Err(DialError::Fatal(VfsError::NotDirectory));
        }
    }
    Ok(session)
}

async fn dial_share_with_epoch(
    target: &SmbTarget,
    creds: &SecretCredentials,
    previous_session: Option<SessionId>,
    epoch: u64,
) -> Result<LiveSession, DialError> {
    let mut conn = dial_connection(
        &target.addr,
        &target.server_name,
        target.port,
        &target.fallback_ips,
        creds,
        previous_session,
    )
    .await?;
    let tree = Tree::connect(&mut conn, &target.share)
        .await
        .map_err(|err| DialError::from_connect_error(&err))?;
    let params = ensure_smb2_or_newer(&conn)?;
    let previous_session_id = (!creds.anonymous).then(|| conn.session_id());
    Ok(LiveSession {
        conn,
        tree: Arc::new(tree),
        epoch,
        max_read_size: params.max_read_size,
        max_write_size: params.max_write_size,
        previous_session_id,
    })
}

fn ensure_smb2_or_newer(conn: &Connection) -> Result<smb2::NegotiatedParams, DialError> {
    let params = conn.params().ok_or_else(|| {
        DialError::Fatal(VfsError::Io(
            "SMB2/3 negotiation did not produce connection parameters".to_owned(),
        ))
    })?;
    if !Dialect::ALL.contains(&params.dialect) {
        return Err(DialError::Fatal(VfsError::Io(
            "SMB1/NT1 or unsupported dialect rejected; SMB2 or SMB3 is required".to_owned(),
        )));
    }
    Ok(params)
}

fn map_export_error(err: &SmbError) -> DialError {
    if matches!(
        err.status(),
        Some(smb2::types::status::NtStatus::ACCESS_DENIED)
    ) {
        return DialError::Auth(err.to_string());
    }
    DialError::from_connect_error(err)
}
