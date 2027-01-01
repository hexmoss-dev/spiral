use std::fs::File;
use std::io::{ErrorKind, Read};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::ssh_key::public::KeyData;
use russh::keys::{
    Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate,
    decode_secret_key,
};
use russh::{MethodKind, MethodSet};
use spiral_vfs_common::{AuthScope, Credentials, PromptReply, PromptRequest};
use spiral_vfs_fuse::{PromptChannel, VfsError, VfsResult, resolve_host_addrs};
use tokio::net::{TcpStream, UnixStream};
use tracing::debug;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::map_ssh_error;
use crate::host_key::{
    HostKeyPolicy, InteractiveVerifier, PinnedVerifier, forward_host_key_prompt,
};
use crate::ssh_config::ResolvedTarget;

pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const AGENT_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);
const KEEPALIVE_MAX: usize = 3;
const MAX_KEY_FILE_BYTES: u64 = 256 * 1024;
const MAX_PUBLICKEY_ATTEMPTS: usize = 16;
const MAX_PASSPHRASE_ROUNDS: usize = 3;
const MAX_CREDENTIAL_ROUNDS: usize = 3;
const MAX_KBD_INTERACTIVE_STEPS: usize = 8;

#[derive(Debug)]
pub struct ClientError(russh::Error);

impl From<russh::Error> for ClientError {
    fn from(err: russh::Error) -> Self {
        Self(err)
    }
}

pub struct ClientHandler {
    host_key: HostKeyPolicy,
}

impl client::Handler for ClientHandler {
    type Error = ClientError;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(self.host_key.verify(server_public_key).await)
    }
}

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct AuthMaterial {
    #[zeroize(skip)]
    pub username: String,
    #[zeroize(skip)]
    pub agent_socket: Option<PathBuf>,
    #[zeroize(skip)]
    pub identity_files: Vec<PathBuf>,
    #[zeroize(skip)]
    passphrase_paths: Vec<PathBuf>,
    passphrase_values: Vec<Zeroizing<String>>,
    pub password: Option<Zeroizing<String>>,
}

impl AuthMaterial {
    fn new(username: String, target: &ResolvedTarget) -> Self {
        Self {
            username,
            agent_socket: target.agent_socket.clone(),
            identity_files: target.identity_files.clone(),
            passphrase_paths: Vec::new(),
            passphrase_values: Vec::new(),
            password: None,
        }
    }

    fn record_passphrase(&mut self, path: PathBuf, passphrase: Zeroizing<String>) {
        if let Some(idx) = self.passphrase_paths.iter().position(|item| item == &path) {
            self.passphrase_values[idx] = passphrase;
        } else {
            self.passphrase_paths.push(path);
            self.passphrase_values.push(passphrase);
        }
    }
}

#[async_trait]
pub trait PromptSink: Send {
    async fn prompt(&mut self, request: PromptRequest) -> VfsResult<PromptReply>;
}

#[async_trait]
impl PromptSink for PromptChannel {
    async fn prompt(&mut self, request: PromptRequest) -> VfsResult<PromptReply> {
        Self::prompt(self, request)
            .await
            .map_err(|err| VfsError::Io(format!("prompt channel failed: {err}")))
    }
}

pub struct AuthenticatedConnection {
    pub handle: Handle<ClientHandler>,
    pub host_key: PublicKey,
    pub auth: AuthMaterial,
}

pub fn build_client_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        keepalive_interval: Some(KEEPALIVE_INTERVAL),
        keepalive_max: KEEPALIVE_MAX,
        nodelay: true,
        ..client::Config::default()
    })
}

struct AuthState {
    rpc_timeout: Duration,
    rsa_hash: RsaHashCache,
    offered_keys: Vec<KeyData>,
    remaining: MethodSet,
}

impl AuthState {
    fn new(rpc_timeout: Duration, remaining: MethodSet) -> Self {
        Self {
            rpc_timeout,
            rsa_hash: RsaHashCache::default(),
            offered_keys: Vec::new(),
            remaining,
        }
    }

    fn can_try_pubkey(&self, handle: &Handle<ClientHandler>) -> bool {
        self.offered_keys.len() < MAX_PUBLICKEY_ATTEMPTS
            && method_allowed(&self.remaining, MethodKind::PublicKey)
            && !handle.is_closed()
    }
}

async fn rpc_timeout<T>(
    timeout: Duration,
    fut: impl Future<Output = Result<T, russh::Error>>,
) -> VfsResult<T> {
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| VfsError::TimedOut)?
        .map_err(|err| map_ssh_error(&err))
}

async fn resolve_credentials_and_user<P: PromptSink + ?Sized>(
    target: &ResolvedTarget,
    initial_credentials: Option<Credentials>,
    prompts: &mut P,
) -> VfsResult<(String, Option<Zeroizing<String>>)> {
    let mut initial_password = initial_credentials
        .as_ref()
        .filter(|creds| !creds.anonymous && !creds.password.is_empty())
        .map(|creds| Zeroizing::new(creds.password.clone()));
    let mut username = resolve_initial_username(target, initial_credentials.as_ref());
    drop(initial_credentials);
    if username.is_empty() {
        let prompt = format!("Enter credentials for {}", target.connect_host);
        let (entered_user, entered_pass) = prompt_credentials(
            prompts,
            target.uri.as_str(),
            &prompt,
            "",
            AuthScope::Session,
        )
        .await?;
        username = entered_user;
        if !entered_pass.is_empty() {
            initial_password = Some(entered_pass);
        }
    }
    Ok((username, initial_password))
}

pub async fn connect_and_authenticate<P: PromptSink + ?Sized>(
    target: &ResolvedTarget,
    initial_credentials: Option<Credentials>,
    connect_timeout: Duration,
    prompts: &mut P,
) -> VfsResult<AuthenticatedConnection> {
    let (mut handle, host_key) = connect_interactive(target, connect_timeout, prompts).await?;
    let (username, initial_password) =
        resolve_credentials_and_user(target, initial_credentials, prompts).await?;
    let mut material = AuthMaterial::new(username, target);
    let authenticated = authenticate_session(
        &mut handle,
        target,
        &host_key,
        initial_password,
        connect_timeout,
        &mut material,
        prompts,
    );
    authenticated.await?;
    Ok(AuthenticatedConnection {
        handle,
        host_key,
        auth: material,
    })
}

async fn authenticate_session<P: PromptSink + ?Sized>(
    handle: &mut Handle<ClientHandler>,
    target: &ResolvedTarget,
    host_key: &PublicKey,
    initial_password: Option<Zeroizing<String>>,
    rpc_limit: Duration,
    material: &mut AuthMaterial,
    prompts: &mut P,
) -> VfsResult<()> {
    let Some(remaining) = probe_none(handle, &material.username, rpc_limit).await? else {
        return Ok(());
    };
    let mut state = AuthState::new(rpc_limit, remaining);
    if try_publickey_interactive(handle, target, material, &mut state, prompts).await? {
        return Ok(());
    }
    if let Some(saved_password) = initial_password
        && try_secret_auth(
            handle,
            &material.username,
            &saved_password,
            &mut state,
            None::<&mut P>,
            target.uri.as_str(),
        )
        .await?
    {
        material.password = Some(saved_password);
        return Ok(());
    }
    prompt_and_authenticate(handle, target, host_key, material, &mut state, prompts).await
}

async fn try_publickey_interactive<P: PromptSink + ?Sized>(
    handle: &mut Handle<ClientHandler>,
    target: &ResolvedTarget,
    material: &mut AuthMaterial,
    state: &mut AuthState,
    prompts: &mut P,
) -> VfsResult<bool> {
    if !method_allowed(&state.remaining, MethodKind::PublicKey) {
        return Ok(false);
    }
    if let Some(sock) = &material.agent_socket
        && try_agent_auth(handle, &material.username, sock, state).await?
    {
        return Ok(true);
    }
    try_identity_files_interactive(handle, target.uri.as_str(), material, state, prompts).await
}

pub async fn connect_pinned_and_authenticate(
    host: &str,
    port: u16,
    fallback_ips: &[IpAddr],
    expected_key: &PublicKey,
    connect_timeout: Duration,
    material: &AuthMaterial,
) -> VfsResult<Handle<ClientHandler>> {
    let mut handle =
        connect_pinned(host, port, fallback_ips, expected_key, connect_timeout).await?;
    let Some(remaining) = probe_none(&mut handle, &material.username, connect_timeout).await?
    else {
        return Ok(handle);
    };
    let mut state = AuthState::new(connect_timeout, remaining);
    if method_allowed(&state.remaining, MethodKind::PublicKey) {
        if let Some(sock) = &material.agent_socket
            && try_agent_auth(&mut handle, &material.username, sock, &mut state).await?
        {
            return Ok(handle);
        }
        if try_saved_key_files(&mut handle, material, &mut state).await? {
            return Ok(handle);
        }
    }
    if let Some(password) = &material.password
        && try_secret_auth(
            &mut handle,
            &material.username,
            password,
            &mut state,
            None::<&mut PromptChannel>,
            "",
        )
        .await?
    {
        return Ok(handle);
    }
    Err(VfsError::PermissionDenied)
}

async fn connect_tcp(
    host: &str,
    port: u16,
    fallback_ips: &[IpAddr],
    timeout: Duration,
) -> VfsResult<TcpStream> {
    let addrs = resolve_host_addrs(host, port, fallback_ips, timeout).await?;
    let mut last_err = VfsError::Io(format!("unable to reach SSH server {host}:{port}"));
    for addr in addrs {
        match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                if let Err(err) = stream.set_nodelay(true) {
                    debug!(%err, "failed to enable TCP_NODELAY on SSH socket");
                }
                return Ok(stream);
            }
            Ok(Err(err)) => last_err = VfsError::from_io(&err),
            Err(_) => last_err = VfsError::TimedOut,
        }
    }
    Err(last_err)
}

async fn connect_interactive<P: PromptSink + ?Sized>(
    target: &ResolvedTarget,
    timeout: Duration,
    prompts: &mut P,
) -> VfsResult<(Handle<ClientHandler>, PublicKey)> {
    let stream = connect_tcp(
        &target.connect_host,
        target.port,
        &target.fallback_ips,
        timeout,
    )
    .await?;
    let mut verifier = InteractiveVerifier::new(
        target.uri.as_str().to_owned(),
        target.connect_host.clone(),
        target.port,
        target.known_hosts_path.clone(),
    );
    let handler = ClientHandler {
        host_key: verifier.policy.clone(),
    };
    let connect_fut = client::connect_stream(build_client_config(), stream, handler);
    tokio::pin!(connect_fut);

    let outcome = loop {
        tokio::select! {
            res = tokio::time::timeout(timeout, &mut connect_fut) => {
                break res.map_err(|_| VfsError::TimedOut)?;
            }
            Some(pending) = verifier.prompt_rx.recv() => {
                forward_host_key_prompt(pending, prompts).await;
            }
        }
    };

    match outcome {
        Ok(handle) => {
            let key = verifier.accepted_key().ok_or(VfsError::PermissionDenied)?;
            Ok((handle, key))
        }
        Err(ClientError(err)) => Err(verifier
            .take_rejection()
            .unwrap_or_else(|| map_ssh_error(&err))),
    }
}

async fn connect_pinned(
    host: &str,
    port: u16,
    fallback_ips: &[IpAddr],
    expected_key: &PublicKey,
    timeout: Duration,
) -> VfsResult<Handle<ClientHandler>> {
    let stream = connect_tcp(host, port, fallback_ips, timeout).await?;
    let verifier = PinnedVerifier::new(expected_key.clone());
    let handler = ClientHandler {
        host_key: verifier.policy.clone(),
    };
    let outcome = tokio::time::timeout(
        timeout,
        client::connect_stream(build_client_config(), stream, handler),
    )
    .await
    .map_err(|_| VfsError::TimedOut)?;

    outcome.map_err(|ClientError(err)| {
        verifier
            .take_rejection()
            .unwrap_or_else(|| map_ssh_error(&err))
    })
}

fn resolve_initial_username(target: &ResolvedTarget, creds: Option<&Credentials>) -> String {
    if let Some(uri_user) = target.uri.username() {
        return uri_user.to_owned();
    }
    if let Some(cred_user) = creds
        .map(|item| item.username.as_str())
        .filter(|u| !u.is_empty())
    {
        return cred_user.to_owned();
    }
    target.user.clone().unwrap_or_default()
}

fn method_allowed(remaining: &MethodSet, kind: MethodKind) -> bool {
    remaining.is_empty() || remaining.contains(&kind)
}

async fn probe_none(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    timeout: Duration,
) -> VfsResult<Option<MethodSet>> {
    match rpc_timeout(timeout, handle.authenticate_none(username)).await? {
        AuthResult::Success => Ok(None),
        AuthResult::Failure {
            remaining_methods, ..
        } => Ok(Some(remaining_methods)),
    }
}

#[derive(Default)]
struct RsaHashCache {
    queried: bool,
    best: Option<HashAlg>,
}

impl RsaHashCache {
    async fn for_algorithm(
        &mut self,
        handle: &Handle<ClientHandler>,
        algorithm: &Algorithm,
        timeout: Duration,
    ) -> VfsResult<Option<HashAlg>> {
        if !matches!(algorithm, Algorithm::Rsa { .. }) {
            return Ok(None);
        }
        if !self.queried {
            self.queried = true;
            let queried = tokio::time::timeout(timeout, handle.best_supported_rsa_hash())
                .await
                .map_err(|_| VfsError::TimedOut)?;
            if let Ok(Some(best)) = queried {
                self.best = best;
            }
        }
        Ok(self.best)
    }
}

async fn connect_and_list_agent(
    handle: &Handle<ClientHandler>,
    socket_path: &Path,
) -> Option<(AgentClient<UnixStream>, Vec<AgentIdentity>)> {
    let Ok(Ok(mut agent)) =
        tokio::time::timeout(AGENT_CONNECT_TIMEOUT, AgentClient::connect_uds(socket_path)).await
    else {
        debug!(path = %socket_path.display(), "ssh agent socket unavailable");
        return None;
    };
    if let Some(binding) = handle.agent_session_binding() {
        match tokio::time::timeout(AGENT_CONNECT_TIMEOUT, agent.bind_session(binding, false)).await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => debug!(%err, "ssh agent declined session binding; continuing"),
            Err(_) => {
                debug!("ssh agent timed out during session binding");
                return None;
            }
        }
    }
    match tokio::time::timeout(AGENT_CONNECT_TIMEOUT, agent.request_identities()).await {
        Ok(Ok(list)) => Some((agent, list)),
        Ok(Err(err)) => {
            debug!(%err, "failed to list ssh agent identities");
            None
        }
        Err(_) => {
            debug!("ssh agent timed out listing identities");
            None
        }
    }
}

async fn authenticate_agent_identity(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    identity: AgentIdentity,
    agent: &mut AgentClient<UnixStream>,
    state: &mut AuthState,
) -> VfsResult<bool> {
    let limit = state.rpc_timeout;
    let outcome = match identity {
        AgentIdentity::PublicKey { key, .. } => {
            let hash = state
                .rsa_hash
                .for_algorithm(handle, &key.algorithm(), limit)
                .await?;
            tokio::time::timeout(
                limit,
                handle.authenticate_publickey_with(username, key, hash, agent),
            )
            .await
        }
        AgentIdentity::Certificate { certificate, .. } => {
            let hash = state
                .rsa_hash
                .for_algorithm(handle, &certificate.algorithm(), limit)
                .await?;
            tokio::time::timeout(
                limit,
                handle.authenticate_certificate_with(username, certificate, hash, agent),
            )
            .await
        }
    }
    .map_err(|_| VfsError::TimedOut)?;
    match outcome {
        Ok(AuthResult::Success) => Ok(true),
        Ok(AuthResult::Failure {
            remaining_methods, ..
        }) => {
            state.remaining = remaining_methods;
            Ok(false)
        }
        Err(err) => {
            debug!(%err, "ssh agent identity authentication failed");
            Ok(false)
        }
    }
}

async fn try_agent_auth(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    socket_path: &Path,
    state: &mut AuthState,
) -> VfsResult<bool> {
    let Some((mut agent, identities)) = connect_and_list_agent(handle, socket_path).await else {
        return Ok(false);
    };
    for identity in identities.into_iter().take(MAX_PUBLICKEY_ATTEMPTS) {
        if !state.can_try_pubkey(handle) {
            break;
        }
        let pub_data = identity.public_key().key_data().clone();
        if state.offered_keys.contains(&pub_data) {
            continue;
        }
        state.offered_keys.push(pub_data);
        if authenticate_agent_identity(handle, username, identity, &mut agent, state).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn try_unencrypted_identities(
    handle: &mut Handle<ClientHandler>,
    material: &AuthMaterial,
    state: &mut AuthState,
) -> VfsResult<Option<Vec<(PathBuf, Zeroizing<String>)>>> {
    let mut encrypted = Vec::new();
    for path in &material.identity_files {
        if !state.can_try_pubkey(handle) {
            break;
        }
        let Some(pem) = read_key_file(path) else {
            continue;
        };
        match decode_secret_key(&pem, None) {
            Ok(private_key) => {
                if try_private_key(handle, &material.username, private_key, state).await? {
                    return Ok(None);
                }
            }
            Err(russh::keys::Error::KeyIsEncrypted) => {
                if !sibling_pubkey_offered(path, &state.offered_keys) {
                    encrypted.push((path.clone(), pem));
                }
            }
            Err(err) => {
                debug!(path = %path.display(), %err, "skipping unreadable SSH identity file");
            }
        }
    }
    Ok(Some(encrypted))
}

async fn try_identity_files_interactive<P: PromptSink + ?Sized>(
    handle: &mut Handle<ClientHandler>,
    uri: &str,
    material: &mut AuthMaterial,
    state: &mut AuthState,
    prompts: &mut P,
) -> VfsResult<bool> {
    let Some(encrypted) = try_unencrypted_identities(handle, material, state).await? else {
        return Ok(true);
    };
    for (path, pem) in encrypted {
        if !state.can_try_pubkey(handle) {
            break;
        }
        if unlock_and_try_key(handle, uri, &path, &pem, material, state, prompts).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn unlock_and_try_key<P: PromptSink + ?Sized>(
    handle: &mut Handle<ClientHandler>,
    uri: &str,
    path: &Path,
    pem: &str,
    material: &mut AuthMaterial,
    state: &mut AuthState,
    prompts: &mut P,
) -> VfsResult<bool> {
    for round in 0..MAX_PASSPHRASE_ROUNDS {
        let message = if round == 0 {
            format!("Enter passphrase for SSH key {}", path.display())
        } else {
            format!(
                "Incorrect passphrase for SSH key {}. Try again.",
                path.display()
            )
        };
        let (_, passphrase) = prompt_credentials(
            prompts,
            uri,
            &message,
            &material.username,
            AuthScope::Forget,
        )
        .await?;
        if passphrase.is_empty() {
            return Ok(false);
        }
        match decode_secret_key(pem, Some(&passphrase)) {
            Ok(private_key) => {
                if try_private_key(handle, &material.username, private_key, state).await? {
                    material.record_passphrase(path.to_path_buf(), passphrase);
                    return Ok(true);
                }
                return Ok(false);
            }
            Err(err) => debug!(path = %path.display(), %err, "failed to decrypt SSH key"),
        }
    }
    Ok(false)
}

async fn try_saved_key_files(
    handle: &mut Handle<ClientHandler>,
    material: &AuthMaterial,
    state: &mut AuthState,
) -> VfsResult<bool> {
    for (path, passphrase) in material
        .passphrase_paths
        .iter()
        .zip(&material.passphrase_values)
    {
        if !state.can_try_pubkey(handle) {
            break;
        }
        if let Some(pem) = read_key_file(path)
            && let Ok(key) = decode_secret_key(&pem, Some(passphrase))
            && try_private_key(handle, &material.username, key, state).await?
        {
            return Ok(true);
        }
    }
    for path in &material.identity_files {
        if !state.can_try_pubkey(handle) {
            break;
        }
        if let Some(pem) = read_key_file(path)
            && let Ok(key) = decode_secret_key(&pem, None)
            && try_private_key(handle, &material.username, key, state).await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn try_private_key(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    private_key: PrivateKey,
    state: &mut AuthState,
) -> VfsResult<bool> {
    let pub_data = private_key.public_key().key_data().clone();
    if state.offered_keys.contains(&pub_data) {
        return Ok(false);
    }
    state.offered_keys.push(pub_data);
    let hash = state
        .rsa_hash
        .for_algorithm(handle, &private_key.algorithm(), state.rpc_timeout)
        .await?;
    let key_with_hash = PrivateKeyWithHashAlg::new(Arc::new(private_key), hash);
    match rpc_timeout(
        state.rpc_timeout,
        handle.authenticate_publickey(username, key_with_hash),
    )
    .await?
    {
        AuthResult::Success => Ok(true),
        AuthResult::Failure {
            remaining_methods, ..
        } => {
            state.remaining = remaining_methods;
            Ok(false)
        }
    }
}

fn read_key_file(path: &Path) -> Option<Zeroizing<String>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return None,
        Err(err) => {
            debug!(path = %path.display(), %err, "cannot open SSH identity file");
            return None;
        }
    };
    let mut contents = Zeroizing::new(String::new());
    let mut limited = file.take(MAX_KEY_FILE_BYTES + 1);
    if let Err(err) = limited.read_to_string(&mut contents) {
        debug!(path = %path.display(), %err, "cannot read SSH identity file");
        return None;
    }
    if contents.len() as u64 > MAX_KEY_FILE_BYTES {
        debug!(path = %path.display(), "skipping oversized SSH identity file");
        return None;
    }
    Some(contents)
}

fn sibling_pubkey_offered(private_path: &Path, offered_keys: &[KeyData]) -> bool {
    let mut pub_os = private_path.as_os_str().to_os_string();
    pub_os.push(".pub");
    let pub_path = PathBuf::from(pub_os);
    PublicKey::read_openssh_file(&pub_path)
        .is_ok_and(|key| offered_keys.iter().any(|offered| offered == key.key_data()))
}

async fn prompt_and_authenticate<P: PromptSink + ?Sized>(
    handle: &mut Handle<ClientHandler>,
    target: &ResolvedTarget,
    host_key: &PublicKey,
    material: &mut AuthMaterial,
    state: &mut AuthState,
    prompts: &mut P,
) -> VfsResult<()> {
    for round in 0..MAX_CREDENTIAL_ROUNDS {
        let can_password = method_allowed(&state.remaining, MethodKind::Password);
        let can_kbd = method_allowed(&state.remaining, MethodKind::KeyboardInteractive);
        if !can_password && !can_kbd {
            return Err(VfsError::PermissionDenied);
        }
        let message = if round == 0 {
            format!("Enter credentials for {}", target.connect_host)
        } else {
            "Authentication failed. Try again.".to_owned()
        };
        let (entered_user, password) = prompt_credentials(
            prompts,
            target.uri.as_str(),
            &message,
            &material.username,
            AuthScope::Session,
        )
        .await?;
        let user_changed = !entered_user.is_empty() && entered_user != material.username;
        if user_changed || handle.is_closed() {
            if user_changed {
                material.username = entered_user;
            }
            *handle = connect_pinned(
                &target.connect_host,
                target.port,
                &target.fallback_ips,
                host_key,
                state.rpc_timeout,
            )
            .await?;
            let Some(next_remaining) =
                probe_none(handle, &material.username, state.rpc_timeout).await?
            else {
                return Ok(());
            };
            state.remaining = next_remaining;
        }
        if try_secret_auth(
            handle,
            &material.username,
            &password,
            state,
            Some(prompts),
            target.uri.as_str(),
        )
        .await?
        {
            material.password = Some(password);
            return Ok(());
        }
    }
    Err(VfsError::PermissionDenied)
}

async fn try_secret_auth<P: PromptSink + ?Sized>(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    password: &str,
    state: &mut AuthState,
    prompts: Option<&mut P>,
    uri: &str,
) -> VfsResult<bool> {
    if method_allowed(&state.remaining, MethodKind::Password) && !handle.is_closed() {
        match rpc_timeout(
            state.rpc_timeout,
            handle.authenticate_password(username, password),
        )
        .await?
        {
            AuthResult::Success => return Ok(true),
            AuthResult::Failure {
                remaining_methods, ..
            } => state.remaining = remaining_methods,
        }
    }
    if method_allowed(&state.remaining, MethodKind::KeyboardInteractive) && !handle.is_closed() {
        return try_keyboard_interactive(handle, username, password, state, prompts, uri).await;
    }
    Ok(false)
}

async fn try_keyboard_interactive<P: PromptSink + ?Sized>(
    handle: &mut Handle<ClientHandler>,
    username: &str,
    password: &str,
    state: &mut AuthState,
    mut prompt_channel: Option<&mut P>,
    uri: &str,
) -> VfsResult<bool> {
    let mut response = rpc_timeout(
        state.rpc_timeout,
        handle.authenticate_keyboard_interactive_start(username, None),
    )
    .await?;
    let mut used_initial_password = false;

    for _ in 0..MAX_KBD_INTERACTIVE_STEPS {
        match response {
            KeyboardInteractiveAuthResponse::Success => return Ok(true),
            KeyboardInteractiveAuthResponse::Failure {
                remaining_methods, ..
            } => {
                state.remaining = remaining_methods;
                return Ok(false);
            }
            KeyboardInteractiveAuthResponse::InfoRequest {
                instructions,
                prompts,
                ..
            } => {
                let answers = if prompts.is_empty() {
                    Vec::new()
                } else if prompts.len() == 1 && !prompts[0].echo && !used_initial_password {
                    used_initial_password = true;
                    vec![password.to_owned()]
                } else if let Some(channel) = prompt_channel.as_deref_mut() {
                    collect_kbd_answers(channel, uri, username, &instructions, &prompts).await?
                } else {
                    return Ok(false);
                };
                response = rpc_timeout(
                    state.rpc_timeout,
                    handle.authenticate_keyboard_interactive_respond(answers),
                )
                .await?;
            }
        }
    }
    Ok(false)
}

async fn collect_kbd_answers<P: PromptSink + ?Sized>(
    channel: &mut P,
    uri: &str,
    username: &str,
    instructions: &str,
    server_prompts: &[client::Prompt],
) -> VfsResult<Vec<String>> {
    let mut answers = Zeroizing::new(Vec::with_capacity(server_prompts.len()));
    for item in server_prompts {
        let message = if instructions.trim().is_empty() {
            item.prompt.trim().to_owned()
        } else {
            format!("{}: {}", instructions.trim(), item.prompt.trim())
        };
        let (_, reply) =
            prompt_credentials(channel, uri, &message, username, AuthScope::Forget).await?;
        answers.push((*reply).clone());
    }
    Ok(std::mem::take(&mut *answers))
}

async fn prompt_credentials<P: PromptSink + ?Sized>(
    prompts: &mut P,
    uri: &str,
    message: &str,
    username: &str,
    default_scope: AuthScope,
) -> VfsResult<(String, Zeroizing<String>)> {
    let request = PromptRequest::Credentials {
        uri: uri.to_owned(),
        message: message.to_owned(),
        username: username.to_owned(),
        domain: String::new(),
        allow_anonymous: false,
        show_domain: false,
        default_scope,
    };
    let reply = prompts.prompt(request).await?;
    match &reply {
        PromptReply::Credentials {
            username, password, ..
        } => Ok((username.clone(), Zeroizing::new(password.clone()))),
        PromptReply::Cancel | PromptReply::Accept { .. } | PromptReply::Retry => {
            Err(VfsError::Canceled)
        }
    }
}
