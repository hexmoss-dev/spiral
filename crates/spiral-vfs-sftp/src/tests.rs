use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::fs::{self, File as StdFile};
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PublicKey, key::safe_rng};
use russh::server::{Auth, Msg, Server as _, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::extensions::{self, LimitsExtension, PosixRenameExtension, Statvfs};
use russh_sftp::protocol::{
    Attrs, Data, ExtendedReply, File, FileAttributes, FileMode, Handle, Name, OpenFlags, Packet,
    SftpHandle, SftpString, Status, StatusCode, Version,
};
use russh_sftp::{de, ser};
use serde::Deserialize;
use spiral_vfs_common::{AuthScope, HostKeyStatus, PromptReply, PromptRequest, RemoteUri};
use spiral_vfs_fuse::{
    BackoffConfig, NodeKind, OpenHandle, RemoteId, SetAttr, Timestamp, VfsBackend, VfsError,
    VfsResult,
};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, oneshot};

use crate::auth::PromptSink;
use crate::backend::protocol::{build_set_attributes, resolve_chunk_limits};
use crate::backend::{COPY_DATA_EXTENSION, SftpBackend};
use crate::error::{is_transport_sftp_error, map_sftp_status, map_ssh_error};
use crate::host_key::{
    HostKeyDecision, build_host_key_prompt, check_known_hosts_file, encode_openssh_parts,
    hmac_sha1, verify_known_hosts,
};
use crate::path::{
    PathTable, expand_tilde, glob_match, initial_root_path, join_child_path, normalize_remote_path,
    remap_renamed_path,
};
use crate::ssh_config::{
    IdentityAgent, ResolvedTarget, SshHostConfig, load_ssh_config, parse_ssh_config,
};

struct ScriptedPrompter {
    seen: Vec<PromptRequest>,
    replies: VecDeque<PromptReply>,
}

impl ScriptedPrompter {
    fn new(replies: impl Into<VecDeque<PromptReply>>) -> Self {
        Self {
            seen: Vec::new(),
            replies: replies.into(),
        }
    }
}

#[async_trait]
impl PromptSink for ScriptedPrompter {
    async fn prompt(&mut self, request: PromptRequest) -> VfsResult<PromptReply> {
        self.seen.push(request);
        Ok(self.replies.pop_front().unwrap_or(PromptReply::Cancel))
    }
}

fn generate_ed25519() -> PrivateKey {
    PrivateKey::random(&mut safe_rng(), Algorithm::Ed25519).expect("ed25519 keygen")
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn hash_known_host(host_token: &str, salt: &[u8; 20]) -> String {
    let digest = hmac_sha1(salt, host_token.as_bytes());
    format!("|1|{}|{}", encode_base64(salt), encode_base64(&digest))
}

fn openssh_line(key: &PublicKey) -> String {
    let (alg, blob) = encode_openssh_parts(key).expect("encode key");
    format!("{alg} {blob}")
}

#[test]
fn ssh_config_precedence_wildcards_negation_and_tilde() {
    let raw = r#"
        # Global comment
        Host bastion.example.com
            HostName 10.0.0.1
            User jump

        Host *.example.com !bastion.example.com
            HostName=internal.example.net
            User alice
            Port 2222
            IdentityFile ~/.ssh/id_work
            IdentityFile "~/.ssh/id space"
            IdentityFile ~/.ssh/id_work
            IdentityAgent ~/run/agent.sock
            ProxyCommand ssh -W %h:%p bastion

        Match exec "touch /tmp/should-never-run"
            User evil
            Port 9999

        Host app-?.example.com
            User ignored_second_match
            Port 3333
            IdentityFile /etc/ssh/extra_key

        Host noagent
            IdentityAgent none

        Host envagent
            IdentityAgent SSH_AUTH_SOCK
    "#;
    let home = Path::new("/home/tester");

    let app = parse_ssh_config(raw, "app-1.example.com", Some(home));
    assert_eq!(app.host_name.as_deref(), Some("internal.example.net"));
    assert_eq!(app.user.as_deref(), Some("alice"));
    assert_eq!(app.port, Some(2222));
    assert_eq!(
        app.identity_files,
        vec![
            PathBuf::from("/home/tester/.ssh/id_work"),
            PathBuf::from("/home/tester/.ssh/id space"),
            PathBuf::from("/etc/ssh/extra_key"),
        ]
    );
    assert_eq!(
        app.identity_agent,
        Some(IdentityAgent::Path(PathBuf::from(
            "/home/tester/run/agent.sock"
        )))
    );

    let bastion = parse_ssh_config(raw, "bastion.example.com", Some(home));
    assert_eq!(bastion.host_name.as_deref(), Some("10.0.0.1"));
    assert_eq!(bastion.user.as_deref(), Some("jump"));
    assert_eq!(bastion.port, None);

    let noagent = parse_ssh_config(raw, "noagent", Some(home));
    assert_eq!(
        noagent
            .identity_agent
            .expect("ok")
            .resolve_with(|_| Some(OsString::from("/tmp/sock"))),
        None
    );

    let envagent = parse_ssh_config(raw, "envagent", Some(home));
    assert_eq!(
        envagent
            .identity_agent
            .expect("ok")
            .resolve_with(|name| (name == "SSH_AUTH_SOCK").then(|| OsString::from("/run/ssh.sock"))),
        Some(PathBuf::from("/run/ssh.sock"))
    );
}

#[test]
fn resolved_target_prefers_explicit_uri_user_and_port() {
    let home = Path::new("/home/tester");
    let cfg = parse_ssh_config(
        "Host alias\n  HostName 192.0.2.10\n  User cfguser\n  Port 2200\n",
        "alias",
        Some(home),
    );
    let uri = RemoteUri::parse("sftp://uriuser@alias:2400/srv/files").expect("parse uri");
    let target = ResolvedTarget::from_config(uri, cfg.clone(), Some(home), |_| None);
    assert_eq!(target.connect_host, "192.0.2.10");
    assert_eq!(target.user.as_deref(), Some("uriuser"));
    assert_eq!(target.port, 2400);
    assert_eq!(target.identity_files.len(), 3);

    let fallback_uri = RemoteUri::parse("sftp://alias/").expect("parse uri");
    let fallback = ResolvedTarget::from_config(fallback_uri, cfg, Some(home), |_| {
        Some(OsString::from("/run/agent"))
    });
    assert_eq!(fallback.user.as_deref(), Some("cfguser"));
    assert_eq!(fallback.port, 2200);
    assert_eq!(fallback.agent_socket, Some(PathBuf::from("/run/agent")));

    let missing_dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        load_ssh_config("alias", Some(missing_dir.path())).expect("missing config"),
        SshHostConfig::default()
    );
}

#[test]
fn load_ssh_config_rejects_oversized_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ssh_dir = dir.path().join(".ssh");
    fs::create_dir_all(&ssh_dir).expect("create .ssh");
    let mut huge = String::from("Host alias\n  HostName 192.0.2.10\n# ");
    huge.push_str(&"a".repeat(2 * 1024 * 1024));
    fs::write(ssh_dir.join("config"), huge).expect("write oversized ssh config");
    assert!(load_ssh_config("alias", Some(dir.path())).is_err());
}

#[test]
fn hmac_sha1_matches_rfc2202_vector() {
    let digest = hmac_sha1(&[0x0b; 20], b"Hi There");
    let expected = [
        0xb6, 0x17, 0x31, 0x86, 0x55, 0x05, 0x72, 0x64, 0xe2, 0x8b, 0xc0, 0xb6, 0xfb, 0x37, 0x8c,
        0x8e, 0xf1, 0x46, 0xbe, 0x00,
    ];
    assert_eq!(digest, expected);
}

#[test]
fn known_hosts_matching_variants_and_revocation() {
    let key_a = generate_ed25519().public_key().clone();
    let key_b = generate_ed25519().public_key().clone();
    let key_hashed_port = generate_ed25519().public_key().clone();
    let key_vec = PublicKey::from_openssh(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILIG2T/B0l0gaqj3puu510tu9N1OkQ4znY3LYuEm5zCF",
    )
    .expect("parse fixture key");

    let hashed_2222 = hash_known_host("[hashed.example]:2222", &[7_u8; 20]);
    let contents = format!(
        "\
# comment line
plain.example,192.0.2.5 {}
[custom.example]:2202 {}
*.wild.example,!excluded.wild.example {}
|1|O33ESRMWPVkMYIwJ1Uw+n877jTo=|nuuC5vEqXlEZ/8BXQR7m619W6Ak= {}
{hashed_2222} {}
revoked.example {}
@revoked revoked.example {}
@cert-authority ca.example {}
malformed line without valid key
",
        openssh_line(&key_a),
        openssh_line(&key_a),
        openssh_line(&key_a),
        openssh_line(&key_vec),
        openssh_line(&key_hashed_port),
        openssh_line(&key_b),
        openssh_line(&key_b),
        openssh_line(&key_a),
    );

    assert_eq!(
        verify_known_hosts(&contents, "plain.example", 22, &key_a),
        HostKeyDecision::Trusted
    );
    assert_eq!(
        verify_known_hosts(&contents, "192.0.2.5", 22, &key_a),
        HostKeyDecision::Trusted
    );
    assert_eq!(
        verify_known_hosts(&contents, "plain.example", 2202, &key_a),
        HostKeyDecision::Unknown
    );
    assert_eq!(
        verify_known_hosts(&contents, "custom.example", 2202, &key_a),
        HostKeyDecision::Trusted
    );
    assert_eq!(
        verify_known_hosts(&contents, "custom.example", 22, &key_a),
        HostKeyDecision::Unknown
    );
    assert_eq!(
        verify_known_hosts(&contents, "node.wild.example", 22, &key_a),
        HostKeyDecision::Trusted
    );
    assert_eq!(
        verify_known_hosts(&contents, "excluded.wild.example", 22, &key_a),
        HostKeyDecision::Unknown
    );
    assert_eq!(
        verify_known_hosts(&contents, "example.com", 22, &key_vec),
        HostKeyDecision::Trusted
    );
    assert_eq!(
        verify_known_hosts(&contents, "hashed.example", 2222, &key_hashed_port),
        HostKeyDecision::Trusted
    );
    assert_eq!(
        verify_known_hosts(&contents, "plain.example", 22, &key_b),
        HostKeyDecision::Changed { line: 2 }
    );
    assert_eq!(
        verify_known_hosts(&contents, "revoked.example", 22, &key_b),
        HostKeyDecision::Revoked { line: 8 }
    );
    assert_eq!(
        verify_known_hosts(&contents, "ca.example", 22, &key_a),
        HostKeyDecision::Unknown
    );
}

#[test]
fn known_hosts_missing_file_and_prompt_wire_format() {
    let key_a = generate_ed25519().public_key().clone();
    let missing = tempfile::tempdir().expect("tempdir").path().join("missing");
    assert_eq!(
        check_known_hosts_file(Some(&missing), "plain.example", 22, &key_a).expect("missing"),
        HostKeyDecision::Unknown
    );

    let prompt = build_host_key_prompt(
        "sftp://plain.example/",
        "plain.example",
        22,
        HostKeyStatus::Unknown,
        &key_a,
    )
    .expect("build prompt");
    let PromptRequest::HostKey {
        algorithm,
        public_key,
        sha256_fingerprint,
        ..
    } = prompt
    else {
        panic!("expected HostKey prompt");
    };
    assert_eq!(algorithm, "ssh-ed25519");
    assert_ne!(public_key, "");
    assert!(!public_key.contains(char::is_whitespace));
    assert!(!public_key.starts_with("ssh-ed25519"));
    assert_eq!(
        sha256_fingerprint,
        key_a.fingerprint(HashAlg::Sha256).to_string()
    );
}

#[test]
fn path_helpers_and_monotonic_path_table() {
    assert_eq!(initial_root_path(""), None);
    assert_eq!(initial_root_path("/"), Some("/".to_owned()));
    assert_eq!(initial_root_path("/a//b/../c/"), Some("/a/c".to_owned()));
    assert_eq!(normalize_remote_path("/../../x"), "/x");
    assert_eq!(join_child_path("/", "file.txt").expect("ok"), "/file.txt");
    assert_eq!(join_child_path("/dir", "sub").expect("ok"), "/dir/sub");
    assert!(join_child_path("/dir", "").is_err());
    assert!(join_child_path("/dir", ".").is_err());
    assert!(join_child_path("/dir", "..").is_err());
    assert!(join_child_path("/dir", "a/b").is_err());
    assert!(join_child_path("/dir", "a\0b").is_err());
    assert!(join_child_path("relative", "a").is_err());

    let home = Path::new("/home/alice");
    assert_eq!(expand_tilde("~", Some(home)), PathBuf::from("/home/alice"));
    assert_eq!(
        expand_tilde("~/keys/id", Some(home)),
        PathBuf::from("/home/alice/keys/id")
    );
    assert_eq!(
        expand_tilde("~bob/id", Some(home)),
        PathBuf::from("~bob/id")
    );

    assert_eq!(
        remap_renamed_path("/data/file", "/data", "/moved").as_deref(),
        Some("/moved/file")
    );
    assert_eq!(
        remap_renamed_path("/database/file", "/data", "/moved"),
        None
    );
    assert!(glob_match("*.example.?", "a.b.example.1"));
    assert!(!glob_match("*.example.?", "a.b.example.12"));

    let mut table = PathTable::new("/".to_owned());
    let id_a = table.intern("/a".to_owned());
    let id_b = table.intern("/b".to_owned());
    table.rename("/a", "/b");
    assert_eq!(table.path_of(&id_a).expect("ok"), "/b");
    assert_eq!(table.path_of(&id_b), Err(VfsError::Stale));
    let id_new_a = table.allocate_fresh("/a".to_owned());
    assert_ne!(id_new_a, id_a);
    assert_ne!(id_new_a, id_b);
    assert_eq!(table.path_of(&id_new_a).expect("ok"), "/a");
    table.rename("/a", "/a");
    assert_eq!(table.path_of(&id_new_a).expect("ok"), "/a");
    assert!(matches!(
        table.path_of(&RemoteId::from_bytes(vec![1, 2])),
        Err(VfsError::InvalidInput(_))
    ));
}

#[test]
fn status_error_and_limit_mappings() {
    assert_eq!(
        map_sftp_status(StatusCode::NoSuchFile, ""),
        VfsError::NotFound
    );
    assert_eq!(
        map_sftp_status(StatusCode::PermissionDenied, ""),
        VfsError::PermissionDenied
    );
    assert_eq!(
        map_sftp_status(StatusCode::OpUnsupported, ""),
        VfsError::Unsupported
    );
    assert!(matches!(
        map_sftp_status(StatusCode::BadMessage, "bad"),
        VfsError::InvalidInput(_)
    ));
    assert_eq!(
        map_sftp_status(StatusCode::Failure, "File already exists"),
        VfsError::AlreadyExists
    );
    assert_eq!(
        map_sftp_status(StatusCode::Failure, "Directory not empty"),
        VfsError::DirectoryNotEmpty
    );
    assert_eq!(
        map_sftp_status(StatusCode::Failure, "No space left on device"),
        VfsError::NoSpace
    );
    assert_eq!(
        map_sftp_status(StatusCode::Failure, "Read-only file system"),
        VfsError::ReadOnly
    );
    assert_eq!(
        map_sftp_status(StatusCode::Failure, "Not a directory"),
        VfsError::NotDirectory
    );
    assert_eq!(
        map_sftp_status(StatusCode::Failure, "Is a directory"),
        VfsError::IsDirectory
    );
    assert!(is_transport_sftp_error(&SftpError::Timeout));
    assert!(is_transport_sftp_error(&SftpError::IO("reset".into())));
    assert!(is_transport_sftp_error(&SftpError::UnexpectedBehavior(
        "session closed".into()
    )));
    assert!(!is_transport_sftp_error(&SftpError::Limited(
        "limit".into()
    )));
    assert_eq!(
        map_ssh_error(&russh::Error::KeepaliveTimeout),
        VfsError::TimedOut
    );
    assert_eq!(
        map_ssh_error(&russh::Error::NotAuthenticated),
        VfsError::PermissionDenied
    );

    let (read_len, write_len) = resolve_chunk_limits(Some(&LimitsExtension {
        max_packet_len: 16 * 1024,
        max_read_len: 1024 * 1024,
        max_write_len: 4096,
        max_open_handles: 32,
    }));
    assert_eq!(read_len, 15 * 1024);
    assert_eq!(write_len, 4096);
}

#[derive(Clone)]
struct MockNode {
    is_dir: bool,
    data: Vec<u8>,
    perm: u32,
    uid: u32,
    gid: u32,
    atime: u32,
    mtime: u32,
}

impl MockNode {
    fn dir() -> Self {
        Self {
            is_dir: true,
            data: Vec::new(),
            perm: FileMode::DIR.bits() | 0o755,
            uid: 1000,
            gid: 1000,
            atime: 100,
            mtime: 200,
        }
    }

    fn file(data: Vec<u8>, mode: u32) -> Self {
        Self {
            is_dir: false,
            data,
            perm: FileMode::REG.bits() | (mode & 0o7777),
            uid: 1000,
            gid: 1000,
            atime: 111,
            mtime: 222,
        }
    }

    fn attrs(&self) -> FileAttributes {
        FileAttributes {
            size: Some(self.data.len() as u64),
            uid: Some(self.uid),
            user: None,
            gid: Some(self.gid),
            group: None,
            permissions: Some(self.perm),
            atime: Some(self.atime),
            mtime: Some(self.mtime),
        }
    }
}

struct MockFs {
    nodes: HashMap<String, MockNode>,
    fsync_count: usize,
    posix_rename_count: usize,
    max_read_seen: u32,
    max_write_seen: usize,
    inject_bad_entries: bool,
    session_count: usize,
    auth_delay: Duration,
    open_delay: Duration,
    file_opens: usize,
    file_closes: usize,
    active_drops: Vec<oneshot::Sender<()>>,
}

impl MockFs {
    fn new() -> Self {
        let mut nodes = HashMap::new();
        nodes.insert("/".to_owned(), MockNode::dir());
        Self {
            nodes,
            fsync_count: 0,
            posix_rename_count: 0,
            max_read_seen: 0,
            max_write_seen: 0,
            inject_bad_entries: false,
            session_count: 0,
            auth_delay: Duration::ZERO,
            open_delay: Duration::ZERO,
            file_opens: 0,
            file_closes: 0,
            active_drops: Vec::new(),
        }
    }

    fn drop_connections(&mut self) {
        for tx in self.active_drops.drain(..) {
            let _ = tx.send(());
        }
    }
}

#[derive(Clone)]
enum ServerAuthMode {
    Password { user: String, password: String },
    PublicKey { user: String, key: PublicKey },
}

#[derive(Clone)]
struct MockSshServer {
    auth: ServerAuthMode,
    fs: Arc<StdMutex<MockFs>>,
}

impl russh::server::Server for MockSshServer {
    type Handler = MockSshSession;

    fn new_client(&mut self, _: Option<SocketAddr>) -> Self::Handler {
        MockSshSession {
            auth: self.auth.clone(),
            fs: Arc::clone(&self.fs),
            channels: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

struct MockSshSession {
    auth: ServerAuthMode,
    fs: Arc<StdMutex<MockFs>>,
    channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
}

impl MockSshSession {
    fn reject_methods(&self) -> Auth {
        let method = match self.auth {
            ServerAuthMode::Password { .. } => MethodKind::Password,
            ServerAuthMode::PublicKey { .. } => MethodKind::PublicKey,
        };
        Auth::Reject {
            proceed_with_methods: Some(MethodSet::from([method].as_slice())),
            partial_success: false,
        }
    }
}

impl russh::server::Handler for MockSshSession {
    type Error = russh::Error;

    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        let delay = self.fs.lock().expect("fs").auth_delay;
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        Ok(self.reject_methods())
    }

    fn auth_password(
        &mut self,
        user: &str,
        password: &str,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        let reply = match &self.auth {
            ServerAuthMode::Password {
                user: expected_user,
                password: expected_pass,
            } if user == expected_user && password == expected_pass => Ok(Auth::Accept),
            _ => Ok(self.reject_methods()),
        };
        std::future::ready(reply)
    }

    fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        let reply = match &self.auth {
            ServerAuthMode::PublicKey {
                user: expected_user,
                key: expected_key,
            } if user == expected_user && key.public_key.key_data() == expected_key.key_data() => {
                Ok(Auth::Accept)
            }
            _ => Ok(self.reject_methods()),
        };
        std::future::ready(reply)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().await.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name != "sftp" {
            session.channel_failure(channel_id)?;
            return Ok(());
        }
        let channel = self
            .channels
            .lock()
            .await
            .remove(&channel_id)
            .expect("chan");
        let (drop_tx, drop_rx) = oneshot::channel();
        {
            let mut fs = self.fs.lock().expect("fs");
            fs.session_count += 1;
            fs.active_drops.push(drop_tx);
        }
        let handler = MockSftpHandler {
            fs: Arc::clone(&self.fs),
            next_handle: 1,
            open_files: HashMap::new(),
            open_dirs: HashMap::new(),
        };
        let handle = session.handle();
        russh_sftp::server::run(channel.into_stream(), handler).await;
        tokio::spawn(async move {
            if drop_rx.await.is_ok() {
                let _ = handle
                    .disconnect(
                        russh::Disconnect::ByApplication,
                        "drop".into(),
                        String::new(),
                    )
                    .await;
            }
        });
        session.channel_success(channel_id)?;
        Ok(())
    }
}

struct MockSftpHandler {
    fs: Arc<StdMutex<MockFs>>,
    next_handle: u64,
    open_files: HashMap<SftpHandle, String>,
    open_dirs: HashMap<SftpHandle, (String, bool)>,
}

impl MockSftpHandler {
    fn alloc_handle(&mut self) -> SftpHandle {
        let id = self.next_handle;
        self.next_handle += 1;
        SftpHandle::from(format!("h{id}"))
    }
}

fn ok_status(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: String::new(),
        language_tag: String::new(),
    }
}

#[derive(Deserialize)]
struct WireCopyData {
    src: SftpHandle,
    src_off: u64,
    len: u64,
    dst: SftpHandle,
    dst_off: u64,
}

impl russh_sftp::server::Handler for MockSftpHandler {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> impl Future<Output = Result<Version, Self::Error>> + Send {
        let mut version = Version::new();
        for (name, val) in [
            (extensions::LIMITS, "1"),
            (extensions::STATVFS, "2"),
            (extensions::POSIX_RENAME, "1"),
            (extensions::FSYNC, "1"),
            (COPY_DATA_EXTENSION, "1"),
        ] {
            version.extensions.insert(name.to_owned(), val.to_owned());
        }
        std::future::ready(Ok(version))
    }

    fn stat(
        &mut self,
        id: u32,
        path: SftpString,
    ) -> impl Future<Output = Result<Attrs, Self::Error>> + Send {
        self.lstat(id, path)
    }

    fn lstat(
        &mut self,
        id: u32,
        path: SftpString,
    ) -> impl Future<Output = Result<Attrs, Self::Error>> + Send {
        let result = (|| {
            let fs = self.fs.lock().expect("fs");
            let node = fs.nodes.get(&path).ok_or(StatusCode::NoSuchFile)?;
            Ok(Attrs {
                id,
                attrs: node.attrs(),
            })
        })();
        std::future::ready(result)
    }

    fn fstat(
        &mut self,
        id: u32,
        handle: SftpHandle,
    ) -> impl Future<Output = Result<Attrs, Self::Error>> + Send {
        let result = (|| {
            let path = self.open_files.get(&handle).ok_or(StatusCode::Failure)?;
            let fs = self.fs.lock().expect("fs");
            let node = fs.nodes.get(path).ok_or(StatusCode::NoSuchFile)?;
            Ok(Attrs {
                id,
                attrs: node.attrs(),
            })
        })();
        std::future::ready(result)
    }

    fn setstat(
        &mut self,
        id: u32,
        path: SftpString,
        attrs: FileAttributes,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let result = (|| {
            let mut fs = self.fs.lock().expect("fs");
            let node = fs.nodes.get_mut(&path).ok_or(StatusCode::NoSuchFile)?;
            if let Some(size) = attrs.size {
                node.data.resize(usize::try_from(size).unwrap_or(0), 0);
            }
            if let Some(uid) = attrs.uid {
                node.uid = uid;
            }
            if let Some(gid) = attrs.gid {
                node.gid = gid;
            }
            if let Some(perm) = attrs.permissions {
                let kind_bits = node.perm & 0o17_0000;
                node.perm = kind_bits | (perm & 0o7777);
            }
            if let Some(atime) = attrs.atime {
                node.atime = atime;
            }
            if let Some(mtime) = attrs.mtime {
                node.mtime = mtime;
            }
            Ok(ok_status(id))
        })();
        std::future::ready(result)
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        pflags: OpenFlags,
        attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = filename;
        let open_delay = self.fs.lock().expect("fs").open_delay;
        if !open_delay.is_zero() {
            tokio::time::sleep(open_delay).await;
        }
        {
            let mut fs = self.fs.lock().expect("fs");
            fs.file_opens += 1;
            let exists = fs.nodes.contains_key(&path);
            if pflags.contains(OpenFlags::CREATE | OpenFlags::EXCLUDE) && exists {
                return Err(StatusCode::Failure);
            }
            if !exists {
                if !pflags.contains(OpenFlags::CREATE) {
                    return Err(StatusCode::NoSuchFile);
                }
                fs.nodes.insert(
                    path.clone(),
                    MockNode::file(Vec::new(), attrs.permissions.unwrap_or(0o644)),
                );
            } else if pflags.contains(OpenFlags::TRUNCATE)
                && let Some(node) = fs.nodes.get_mut(&path)
            {
                node.data.clear();
            }
        }
        let handle = self.alloc_handle();
        self.open_files.insert(handle.clone(), path);
        Ok(Handle { id, handle })
    }

    fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> impl Future<Output = Result<Data, Self::Error>> + Send {
        let result = (|| {
            let path = self.open_files.get(&handle).ok_or(StatusCode::Failure)?;
            let mut fs = self.fs.lock().expect("fs");
            fs.max_read_seen = fs.max_read_seen.max(len);
            let node = fs.nodes.get(path).ok_or(StatusCode::NoSuchFile)?;
            let start = usize::try_from(offset).unwrap_or(usize::MAX);
            if start >= node.data.len() {
                return Err(StatusCode::Eof);
            }
            let end = start.saturating_add(len as usize).min(node.data.len());
            Ok(Data {
                id,
                data: node.data[start..end].to_vec(),
            })
        })();
        std::future::ready(result)
    }

    fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let result = (|| {
            let path = self.open_files.get(&handle).ok_or(StatusCode::Failure)?;
            let mut fs = self.fs.lock().expect("fs");
            fs.max_write_seen = fs.max_write_seen.max(data.len());
            let node = fs.nodes.get_mut(path).ok_or(StatusCode::NoSuchFile)?;
            let start = usize::try_from(offset).map_err(|_| StatusCode::Failure)?;
            let end = start.saturating_add(data.len());
            if node.data.len() < end {
                node.data.resize(end, 0);
            }
            node.data[start..end].copy_from_slice(&data);
            Ok(ok_status(id))
        })();
        std::future::ready(result)
    }

    fn close(
        &mut self,
        id: u32,
        handle: SftpHandle,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        if self.open_files.remove(&handle).is_some() {
            self.fs.lock().expect("fs").file_closes += 1;
        }
        self.open_dirs.remove(&handle);
        std::future::ready(Ok(ok_status(id)))
    }

    fn opendir(
        &mut self,
        id: u32,
        path: SftpString,
    ) -> impl Future<Output = Result<Handle, Self::Error>> + Send {
        let result = (|| {
            let dir = path;
            if !self
                .fs
                .lock()
                .expect("fs")
                .nodes
                .get(&dir)
                .is_some_and(|n| n.is_dir)
            {
                return Err(StatusCode::NoSuchFile);
            }
            let handle = self.alloc_handle();
            self.open_dirs.insert(handle.clone(), (dir, false));
            Ok(Handle { id, handle })
        })();
        std::future::ready(result)
    }

    fn readdir(
        &mut self,
        id: u32,
        handle: SftpHandle,
    ) -> impl Future<Output = Result<Name, Self::Error>> + Send {
        let result = (|| {
            let entry = self.open_dirs.get_mut(&handle).ok_or(StatusCode::Failure)?;
            if entry.1 {
                return Err(StatusCode::Eof);
            }
            entry.1 = true;
            let dir = entry.0.clone();
            let fs = self.fs.lock().expect("fs");
            let mut files = vec![
                File::new(".", MockNode::dir().attrs()),
                File::new("..", MockNode::dir().attrs()),
            ];
            if fs.inject_bad_entries && dir == "/" {
                files.push(File::new("../evil", MockNode::file(vec![], 0o644).attrs()));
                files.push(File::new("sub/bad", MockNode::file(vec![], 0o644).attrs()));
            }
            for (path, node) in &fs.nodes {
                if path == &dir {
                    continue;
                }
                let suffix = if dir == "/" {
                    path.strip_prefix('/')
                } else {
                    path.strip_prefix(&dir)
                        .and_then(|rest| rest.strip_prefix('/'))
                };
                if let Some(name) = suffix.filter(|name| !name.contains('/')) {
                    files.push(File::new(name, node.attrs()));
                }
            }
            Ok(Name { id, files })
        })();
        std::future::ready(result)
    }

    fn remove(
        &mut self,
        id: u32,
        filename: SftpString,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let result = self
            .fs
            .lock()
            .expect("fs")
            .nodes
            .remove(&filename)
            .ok_or(StatusCode::NoSuchFile)
            .map(|_| ok_status(id));
        std::future::ready(result)
    }

    fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _attrs: FileAttributes,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let result = (|| {
            let key = path;
            let mut fs = self.fs.lock().expect("fs");
            if fs.nodes.contains_key(&key) {
                return Err(StatusCode::Failure);
            }
            fs.nodes.insert(key, MockNode::dir());
            Ok(ok_status(id))
        })();
        std::future::ready(result)
    }

    fn rmdir(
        &mut self,
        id: u32,
        path: SftpString,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let result = (|| {
            let mut fs = self.fs.lock().expect("fs");
            let prefix = format!("{path}/");
            if fs
                .nodes
                .keys()
                .any(|existing| existing.starts_with(&prefix))
            {
                return Err(StatusCode::Failure);
            }
            fs.nodes.remove(&path).ok_or(StatusCode::NoSuchFile)?;
            Ok(ok_status(id))
        })();
        std::future::ready(result)
    }

    fn rename(
        &mut self,
        id: u32,
        oldpath: SftpString,
        newpath: SftpString,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let result = (|| {
            let mut fs = self.fs.lock().expect("fs");
            if fs.nodes.contains_key(&newpath) {
                return Err(StatusCode::Failure);
            }
            let node = fs.nodes.remove(&oldpath).ok_or(StatusCode::NoSuchFile)?;
            fs.nodes.insert(newpath, node);
            Ok(ok_status(id))
        })();
        std::future::ready(result)
    }

    fn extended(
        &mut self,
        id: u32,
        request: String,
        data: Vec<u8>,
    ) -> impl Future<Output = Result<Packet, Self::Error>> + Send {
        let result = (|| {
            let mut raw = Bytes::from(data);
            match request.as_str() {
                extensions::LIMITS => {
                    let payload = ser::to_bytes(&LimitsExtension {
                        max_packet_len: 65_536,
                        max_read_len: 4,
                        max_write_len: 5,
                        max_open_handles: 32,
                    })
                    .map_err(|_| StatusCode::Failure)?;
                    Ok(Packet::ExtendedReply(ExtendedReply {
                        id,
                        data: payload.to_vec(),
                    }))
                }
                extensions::STATVFS => {
                    let payload = ser::to_bytes(&Statvfs {
                        block_size: 4096,
                        fragment_size: 4096,
                        blocks: 1000,
                        blocks_free: 600,
                        blocks_avail: 500,
                        inodes: 200,
                        inodes_free: 150,
                        inodes_avail: 150,
                        fs_id: 1,
                        flags: 0,
                        name_max: 255,
                    })
                    .map_err(|_| StatusCode::Failure)?;
                    Ok(Packet::ExtendedReply(ExtendedReply {
                        id,
                        data: payload.to_vec(),
                    }))
                }
                extensions::POSIX_RENAME => {
                    let req: PosixRenameExtension =
                        de::from_bytes(&mut raw).map_err(|_| StatusCode::BadMessage)?;
                    let mut fs = self.fs.lock().expect("fs");
                    let node = fs
                        .nodes
                        .remove(&req.oldpath)
                        .ok_or(StatusCode::NoSuchFile)?;
                    fs.nodes.insert(req.newpath, node);
                    fs.posix_rename_count += 1;
                    Ok(Packet::Status(ok_status(id)))
                }
                extensions::FSYNC => {
                    self.fs.lock().expect("fs").fsync_count += 1;
                    Ok(Packet::Status(ok_status(id)))
                }
                COPY_DATA_EXTENSION => {
                    let req: WireCopyData =
                        de::from_bytes(&mut raw).map_err(|_| StatusCode::BadMessage)?;
                    let src_path = self.open_files.get(&req.src).ok_or(StatusCode::Failure)?;
                    let dst_path = self.open_files.get(&req.dst).ok_or(StatusCode::Failure)?;
                    let mut fs = self.fs.lock().expect("fs");
                    let start = usize::try_from(req.src_off).map_err(|_| StatusCode::Failure)?;
                    let len = usize::try_from(req.len).map_err(|_| StatusCode::Failure)?;
                    let slice = fs
                        .nodes
                        .get(src_path)
                        .ok_or(StatusCode::NoSuchFile)?
                        .data
                        .get(start..start + len)
                        .ok_or(StatusCode::Eof)?
                        .to_vec();
                    let dst_node = fs.nodes.get_mut(dst_path).ok_or(StatusCode::NoSuchFile)?;
                    let dst_start =
                        usize::try_from(req.dst_off).map_err(|_| StatusCode::Failure)?;
                    let dst_end = dst_start + slice.len();
                    if dst_node.data.len() < dst_end {
                        dst_node.data.resize(dst_end, 0);
                    }
                    dst_node.data[dst_start..dst_end].copy_from_slice(&slice);
                    Ok(Packet::Status(ok_status(id)))
                }
                _ => Err(StatusCode::OpUnsupported),
            }
        })();
        std::future::ready(result)
    }
}

async fn spawn_mock_server(
    auth: ServerAuthMode,
) -> (
    u16,
    PublicKey,
    Arc<StdMutex<MockFs>>,
    tokio::task::JoinHandle<()>,
) {
    let server_key = generate_ed25519();
    let pub_key = server_key.public_key().clone();
    let config = Arc::new(russh::server::Config {
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        keys: vec![server_key],
        ..russh::server::Config::default()
    });
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let fs_state = Arc::new(StdMutex::new(MockFs::new()));
    let mut server = MockSshServer {
        auth,
        fs: Arc::clone(&fs_state),
    };
    let task = tokio::spawn(async move {
        let _ = server.run_on_socket(config, &listener).await;
    });
    (port, pub_key, fs_state, task)
}

fn target_for(port: u16, known_hosts: PathBuf, identity_files: Vec<PathBuf>) -> ResolvedTarget {
    let uri = RemoteUri::parse(&format!("sftp://alice@127.0.0.1:{port}/")).expect("uri");
    ResolvedTarget {
        uri,
        connect_host: "127.0.0.1".to_owned(),
        port,
        fallback_ips: Vec::new(),
        user: Some("alice".to_owned()),
        identity_files,
        agent_socket: None,
        known_hosts_path: Some(known_hosts),
    }
}

fn fast_backoff() -> BackoffConfig {
    BackoffConfig {
        initial: Duration::from_millis(20),
        max: Duration::from_millis(100),
        max_attempts: 3,
    }
}

fn cred_reply(password: &str) -> PromptReply {
    PromptReply::Credentials {
        username: "alice".to_owned(),
        domain: String::new(),
        password: password.to_owned(),
        anonymous: false,
        scope: AuthScope::Forget,
    }
}

#[tokio::test]
async fn loopback_host_key_tofu_accept_and_cancel() {
    let (port, server_pub, _fs, task) = spawn_mock_server(ServerAuthMode::Password {
        user: "alice".into(),
        password: "secret".into(),
    })
    .await;
    let dir = tempfile::tempdir().expect("tempdir");
    let known_hosts = dir.path().join("known_hosts");
    let target = target_for(port, known_hosts.clone(), Vec::new());

    let mut cancel_prompter = ScriptedPrompter::new([PromptReply::Cancel]);
    let err = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut cancel_prompter,
    )
    .await
    .err()
    .expect("canceled TOFU must fail");
    assert_eq!(err, VfsError::Canceled);
    assert!(matches!(
        cancel_prompter.seen.first(),
        Some(PromptRequest::HostKey {
            status: HostKeyStatus::Unknown,
            ..
        })
    ));
    assert!(!known_hosts.exists());

    let mut accept_prompter =
        ScriptedPrompter::new([PromptReply::Accept { remember: true }, cred_reply("secret")]);
    let _backend = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut accept_prompter,
    )
    .await
    .expect("accepted TOFU should connect");
    let (expected_alg, expected_blob) = encode_openssh_parts(&server_pub).expect("parts");
    assert_eq!(
        accept_prompter.seen[0],
        PromptRequest::HostKey {
            uri: target.uri.as_str().to_owned(),
            host: "127.0.0.1".to_owned(),
            port,
            status: HostKeyStatus::Unknown,
            algorithm: expected_alg,
            public_key: expected_blob,
            sha256_fingerprint: server_pub.fingerprint(HashAlg::Sha256).to_string(),
        }
    );
    // Worker must leave known_hosts writes strictly to spiral-vfsd.
    assert!(!known_hosts.exists());
    task.abort();
}

#[tokio::test]
async fn loopback_host_key_changed_and_revoked_rejected() {
    let (port, server_pub, _fs, task) = spawn_mock_server(ServerAuthMode::Password {
        user: "alice".into(),
        password: "secret".into(),
    })
    .await;
    let other_pub = generate_ed25519().public_key().clone();
    let dir = tempfile::tempdir().expect("tempdir");
    let known_hosts = dir.path().join("known_hosts");
    let original_line = format!("[127.0.0.1]:{port} {}\n", openssh_line(&other_pub));
    fs::write(&known_hosts, &original_line).expect("write known_hosts");
    let target = target_for(port, known_hosts.clone(), Vec::new());

    let mut accept_changed = ScriptedPrompter::new([PromptReply::Accept { remember: true }]);
    let err = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut accept_changed,
    )
    .await
    .err()
    .expect("changed host key must be rejected");
    assert_eq!(err, VfsError::PermissionDenied);
    assert!(matches!(
        accept_changed.seen.first(),
        Some(PromptRequest::HostKey {
            status: HostKeyStatus::Changed,
            ..
        })
    ));
    assert_eq!(fs::read_to_string(&known_hosts).expect("ok"), original_line);

    let revoked_line = format!(
        "@revoked [127.0.0.1]:{port} {}\n",
        openssh_line(&server_pub)
    );
    fs::write(&known_hosts, revoked_line).expect("write revoked");
    let mut revoked_prompter = ScriptedPrompter::new([]);
    let revoked_err = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut revoked_prompter,
    )
    .await
    .err()
    .expect("revoked host key must be rejected");
    assert_eq!(revoked_err, VfsError::PermissionDenied);
    assert_eq!(revoked_prompter.seen, Vec::new());
    task.abort();
}

#[tokio::test]
async fn loopback_password_auth_retry_and_bound() {
    let (port, server_pub, _fs, task) = spawn_mock_server(ServerAuthMode::Password {
        user: "alice".into(),
        password: "correct".into(),
    })
    .await;
    let dir = tempfile::tempdir().expect("tempdir");
    let known_hosts = dir.path().join("known_hosts");
    fs::write(
        &known_hosts,
        format!("[127.0.0.1]:{port} {}\n", openssh_line(&server_pub)),
    )
    .expect("write known_hosts");
    let target = target_for(port, known_hosts, Vec::new());

    let mut retry_ok = ScriptedPrompter::new([cred_reply("wrong"), cred_reply("correct")]);
    SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut retry_ok,
    )
    .await
    .expect("second password attempt should succeed");
    assert_eq!(retry_ok.seen.len(), 2);

    let mut exhausted = ScriptedPrompter::new([
        cred_reply("bad1"),
        cred_reply("bad2"),
        cred_reply("bad3"),
        cred_reply("correct"),
    ]);
    let err = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut exhausted,
    )
    .await
    .err()
    .expect("three rejections must abort");
    assert_eq!(err, VfsError::PermissionDenied);
    assert_eq!(exhausted.seen.len(), 3);
    task.abort();
}

#[tokio::test]
async fn loopback_pubkey_file_auth() {
    let client_key = generate_ed25519();
    let (port, server_pub, _fs, task) = spawn_mock_server(ServerAuthMode::PublicKey {
        user: "alice".into(),
        key: client_key.public_key().clone(),
    })
    .await;
    let dir = tempfile::tempdir().expect("tempdir");
    let known_hosts = dir.path().join("known_hosts");
    let key_path = dir.path().join("id_ed25519");
    fs::write(
        &known_hosts,
        format!("[127.0.0.1]:{port} {}\n", openssh_line(&server_pub)),
    )
    .expect("write known_hosts");
    fs::write(
        &key_path,
        client_key.to_openssh(LineEnding::LF).expect("pem"),
    )
    .expect("write key");

    let target = target_for(port, known_hosts, vec![key_path]);
    let mut prompter = ScriptedPrompter::new([]);
    SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut prompter,
    )
    .await
    .expect("unencrypted key should authenticate");
    assert_eq!(prompter.seen, Vec::new());
    task.abort();
}

async fn connect_pubkey_backend(
    inject_bad_entries: bool,
) -> (
    SftpBackend,
    Arc<StdMutex<MockFs>>,
    tempfile::TempDir,
    tokio::task::JoinHandle<()>,
) {
    let client_key = generate_ed25519();
    let (port, server_pub, fs_state, task) = spawn_mock_server(ServerAuthMode::PublicKey {
        user: "alice".into(),
        key: client_key.public_key().clone(),
    })
    .await;
    fs_state.lock().expect("fs").inject_bad_entries = inject_bad_entries;
    let dir = tempfile::tempdir().expect("tempdir");
    let known_hosts = dir.path().join("known_hosts");
    let key_path = dir.path().join("id_ed25519");
    fs::write(
        &known_hosts,
        format!("[127.0.0.1]:{port} {}\n", openssh_line(&server_pub)),
    )
    .expect("write known_hosts");
    fs::write(
        &key_path,
        client_key.to_openssh(LineEnding::LF).expect("pem"),
    )
    .expect("write key");
    let target = target_for(port, known_hosts, vec![key_path]);
    let mut prompter = ScriptedPrompter::new([]);
    let backend = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut prompter,
    )
    .await
    .expect("connect");
    (backend, fs_state, dir, task)
}

#[tokio::test]
async fn loopback_sftp_operations_and_extensions() {
    let (backend, fs_state, _dir, task) = connect_pubkey_backend(true).await;

    assert!(backend.capabilities().can_copy_range);
    let stats = backend.statfs().await.expect("statfs");
    assert_eq!(stats.blocks, 1000);
    assert_eq!(stats.bavail, 500);

    let root = backend.root_id();
    let (src_attr, src_write) = backend
        .create(&root, "alpha.txt", 0o640, 0)
        .await
        .expect("ok");
    assert_eq!(src_attr.kind, NodeKind::File);
    let payload = Bytes::from_static(b"hello-world-chunked");
    assert_eq!(
        backend
            .write(src_write, 0, payload.clone())
            .await
            .expect("ok"),
        u32::try_from(payload.len()).expect("len")
    );
    backend.flush(src_write).await.expect("ok");
    backend.fsync(src_write, false).await.expect("ok");
    backend
        .release(OpenHandle::Write(src_write))
        .await
        .expect("ok");

    let updated = backend
        .setattr(
            &src_attr.id,
            SetAttr {
                uid: Some(2000),
                mtime: Some(Timestamp::new(999, 0)),
                ..SetAttr::default()
            },
        )
        .await
        .expect("ok");
    assert_eq!(updated.uid, 2000);
    assert_eq!(updated.gid, 1000);
    assert_eq!(updated.atime.secs, 111);
    assert_eq!(updated.mtime.secs, 999);

    let src_read = backend.open_read(&src_attr.id).await.expect("ok");
    assert_eq!(backend.read(src_read, 0, 64).await.expect("ok"), payload);
    assert_eq!(fs_state.lock().expect("fs").session_count, 1);
    assert_eq!(
        backend.read(src_read, 100, 16).await.expect("ok"),
        Bytes::new()
    );

    let (dst_attr, dst_write) = backend
        .create(&root, "copy.txt", 0o644, 0)
        .await
        .expect("ok");
    assert_eq!(
        backend
            .copy_file_range(src_read, 6, dst_write, 0, 50)
            .await
            .expect("ok"),
        (payload.len() - 6) as u64
    );
    backend
        .release(OpenHandle::Write(dst_write))
        .await
        .expect("ok");
    let copy_read = backend.open_read(&dst_attr.id).await.expect("ok");
    assert_eq!(
        backend.read(copy_read, 0, 32).await.expect("ok"),
        Bytes::from_static(b"world-chunked")
    );
    backend
        .release(OpenHandle::Read(copy_read))
        .await
        .expect("ok");
    backend
        .release(OpenHandle::Read(src_read))
        .await
        .expect("ok");
    let snapshot = fs_state.lock().expect("fs");
    assert_eq!(snapshot.max_read_seen, 4);
    assert_eq!(snapshot.max_write_seen, 5);
    assert_eq!(snapshot.fsync_count, 1);
    drop(snapshot);
    task.abort();
}

#[tokio::test]
async fn loopback_rename_dirs_and_readdir_sanitization() {
    let (backend, fs_state, _dir, task) = connect_pubkey_backend(true).await;
    let root = backend.root_id();
    let payload = Bytes::from_static(b"hello-world");
    let (src_attr, src_write) = backend
        .create(&root, "alpha.txt", 0o644, 0)
        .await
        .expect("ok");
    backend
        .write(src_write, 0, payload.clone())
        .await
        .expect("ok");
    backend
        .release(OpenHandle::Write(src_write))
        .await
        .expect("ok");
    let (_, dst_write) = backend
        .create(&root, "copy.txt", 0o644, 0)
        .await
        .expect("ok");
    backend
        .release(OpenHandle::Write(dst_write))
        .await
        .expect("ok");

    let entries = backend.readdir(&root).await.expect("ok");
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert!(names.contains(&"alpha.txt"));
    assert!(names.contains(&"copy.txt"));
    assert!(!names.iter().any(|name| name.contains('/')));

    assert_eq!(
        backend
            .rename(
                &root,
                "alpha.txt",
                &root,
                "copy.txt",
                libc::RENAME_NOREPLACE
            )
            .await,
        Err(VfsError::AlreadyExists)
    );
    assert_eq!(
        backend
            .rename(&root, "alpha.txt", &root, "copy.txt", libc::RENAME_EXCHANGE)
            .await,
        Err(VfsError::Unsupported)
    );
    backend
        .rename(&root, "alpha.txt", &root, "copy.txt", 0)
        .await
        .expect("ok");
    let recreated = backend
        .create(&root, "alpha.txt", 0o644, 0)
        .await
        .expect("ok");
    assert_ne!(recreated.0.id, src_attr.id);
    assert_eq!(
        backend.getattr(&src_attr.id).await.expect("ok").size,
        payload.len() as u64
    );

    let sub = backend.mkdir(&root, "sub", 0o755).await.expect("ok");
    assert_eq!(backend.lookup(&root, "sub").await.expect("ok").id, sub.id);
    backend.rmdir(&root, "sub").await.expect("ok");
    backend.unlink(&root, "copy.txt").await.expect("ok");
    backend
        .release(OpenHandle::Write(recreated.1))
        .await
        .expect("ok");
    assert_eq!(fs_state.lock().expect("fs").posix_rename_count, 1);
    task.abort();
}

#[tokio::test]
async fn loopback_reconnect_recovers_clean_read_and_invalidates_dirty_write() {
    let (backend, fs_state, _dir, task) = connect_pubkey_backend(false).await;
    let root = backend.root_id();
    let payload = Bytes::from_static(b"hello-world-chunked");
    let (src_attr, src_write) = backend
        .create(&root, "alpha.txt", 0o644, 0)
        .await
        .expect("ok");
    backend
        .write(src_write, 0, payload.clone())
        .await
        .expect("ok");
    backend
        .release(OpenHandle::Write(src_write))
        .await
        .expect("ok");

    let src_read = backend.open_read(&src_attr.id).await.expect("ok");
    backend
        .rename(&root, "alpha.txt", &root, "renamed.txt", 0)
        .await
        .expect("ok");
    let (_, dirty_write) = backend
        .create(&root, "dirty.txt", 0o644, 0)
        .await
        .expect("ok");
    backend
        .write(dirty_write, 0, Bytes::from_static(b"dirty"))
        .await
        .expect("ok");

    fs_state.lock().expect("fs").drop_connections();
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(backend.read(src_read, 0, 64).await.expect("ok"), payload);
    assert_eq!(fs_state.lock().expect("fs").session_count, 2);
    assert_eq!(
        backend
            .write(dirty_write, 5, Bytes::from_static(b"!"))
            .await,
        Err(VfsError::Stale)
    );
    assert_eq!(backend.flush(dirty_write).await, Err(VfsError::Stale));
    backend
        .release(OpenHandle::Read(src_read))
        .await
        .expect("ok");
    assert_eq!(
        backend.release(OpenHandle::Write(dirty_write)).await,
        Err(VfsError::Stale)
    );
    task.abort();
}

#[test]
fn setattr_rejects_partial_pair_when_server_omits_companion() {
    let empty = FileAttributes::empty();
    for attr in [
        SetAttr {
            uid: Some(1000),
            ..SetAttr::default()
        },
        SetAttr {
            gid: Some(1000),
            ..SetAttr::default()
        },
        SetAttr {
            atime: Some(Timestamp::new(100, 0)),
            ..SetAttr::default()
        },
        SetAttr {
            mtime: Some(Timestamp::new(200, 0)),
            ..SetAttr::default()
        },
    ] {
        assert_eq!(
            build_set_attributes(attr, Some(&empty)).err(),
            Some(VfsError::Unsupported)
        );
    }
    let paired = build_set_attributes(
        SetAttr {
            uid: Some(1000),
            gid: Some(2000),
            atime: Some(Timestamp::new(100, 0)),
            mtime: Some(Timestamp::new(200, 0)),
            ..SetAttr::default()
        },
        None,
    )
    .expect("paired fields")
    .expect("some attrs");
    assert_eq!(paired.uid, Some(1000));
    assert_eq!(paired.gid, Some(2000));
    assert_eq!(paired.atime, Some(100));
    assert_eq!(paired.mtime, Some(200));
}

#[tokio::test]
async fn loopback_auth_rpc_timeout() {
    let (port, server_pub, fs_state, task) = spawn_mock_server(ServerAuthMode::Password {
        user: "alice".into(),
        password: "secret".into(),
    })
    .await;
    fs_state.lock().expect("fs").auth_delay = Duration::from_secs(2);
    let dir = tempfile::tempdir().expect("tempdir");
    let known_hosts = dir.path().join("known_hosts");
    fs::write(
        &known_hosts,
        format!("[127.0.0.1]:{port} {}\n", openssh_line(&server_pub)),
    )
    .expect("write known_hosts");
    let target = target_for(port, known_hosts, Vec::new());
    let mut prompter = ScriptedPrompter::new([]);
    let err = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_millis(200),
        5,
        fast_backoff(),
        &mut prompter,
    )
    .await
    .err()
    .expect("hung auth_none must time out");
    assert_eq!(err, VfsError::TimedOut);
    task.abort();
}

#[tokio::test]
async fn loopback_concurrent_stale_read_reopen_closes_duplicate() {
    let (backend, fs_state, _dir, task) = connect_pubkey_backend(false).await;
    let root = backend.root_id();
    let payload = Bytes::from_static(b"concurrent-read");
    let (attr, write_handle) = backend
        .create(&root, "shared.txt", 0o644, 0)
        .await
        .expect("ok");
    backend
        .write(write_handle, 0, payload.clone())
        .await
        .expect("ok");
    backend
        .release(OpenHandle::Write(write_handle))
        .await
        .expect("ok");
    let read_handle = backend.open_read(&attr.id).await.expect("ok");

    {
        let mut fs = fs_state.lock().expect("fs");
        fs.file_opens = 0;
        fs.file_closes = 0;
        fs.open_delay = Duration::from_millis(40);
        fs.drop_connections();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let (first, second) = tokio::join!(
        backend.read(read_handle, 0, 64),
        backend.read(read_handle, 0, 64),
    );
    assert_eq!(first.expect("first read"), payload);
    assert_eq!(second.expect("second read"), payload);
    {
        let fs = fs_state.lock().expect("fs");
        assert_eq!(fs.file_opens, 2);
        assert_eq!(fs.file_closes, 1);
    }
    backend
        .release(OpenHandle::Read(read_handle))
        .await
        .expect("ok");
    assert_eq!(fs_state.lock().expect("fs").file_closes, 2);
    task.abort();
}

#[tokio::test]
async fn loopback_encrypted_key_prompt_defaults_to_forget_scope() {
    let client_key = generate_ed25519();
    let encrypted_key = client_key
        .encrypt(&mut safe_rng(), "key-pass")
        .expect("encrypt key");
    let (port, server_pub, _fs, task) = spawn_mock_server(ServerAuthMode::PublicKey {
        user: "alice".into(),
        key: client_key.public_key().clone(),
    })
    .await;
    let dir = tempfile::tempdir().expect("tempdir");
    let known_hosts = dir.path().join("known_hosts");
    let key_path = dir.path().join("id_ed25519");
    fs::write(
        &known_hosts,
        format!("[127.0.0.1]:{port} {}\n", openssh_line(&server_pub)),
    )
    .expect("write known_hosts");
    fs::write(
        &key_path,
        encrypted_key.to_openssh(LineEnding::LF).expect("pem"),
    )
    .expect("write key");

    let target = target_for(port, known_hosts, vec![key_path]);
    let mut prompter = ScriptedPrompter::new([cred_reply("key-pass")]);
    SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        5,
        fast_backoff(),
        &mut prompter,
    )
    .await
    .expect("encrypted key should authenticate");
    assert!(matches!(
        prompter.seen.as_slice(),
        [PromptRequest::Credentials {
            default_scope: AuthScope::Forget,
            ..
        }]
    ));
    task.abort();
}

const SSHD_BINARY: &str = "/usr/sbin/sshd";

struct SshdFixture {
    child: Child,
    port: u16,
    user: String,
    host_pub: PublicKey,
    client_key_path: PathBuf,
    known_hosts_path: PathBuf,
    root_dir: PathBuf,
    log_path: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for SshdFixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl SshdFixture {
    async fn spawn() -> Option<Self> {
        if !Path::new(SSHD_BINARY).is_file() {
            return None;
        }
        let dir = tempfile::tempdir().expect("sshd tempdir");
        let root_dir = dir.path().join("root");
        fs::create_dir(&root_dir).expect("create sftp root");
        let host_key = generate_ed25519();
        let host_pub = host_key.public_key().clone();
        let client_key = generate_ed25519();
        let host_key_path = dir.path().join("ssh_host_ed25519_key");
        let client_key_path = dir.path().join("id_ed25519");
        let auth_keys_path = dir.path().join("authorized_keys");
        let known_hosts_path = dir.path().join("known_hosts");
        let config_path = dir.path().join("sshd_config");
        let log_path = dir.path().join("sshd.log");

        write_mode_0600(
            &host_key_path,
            host_key
                .to_openssh(LineEnding::LF)
                .expect("host pem")
                .as_bytes(),
        );
        write_mode_0600(
            &client_key_path,
            client_key
                .to_openssh(LineEnding::LF)
                .expect("client pem")
                .as_bytes(),
        );
        write_mode_0600(
            &auth_keys_path,
            format!("{}\n", openssh_line(client_key.public_key())).as_bytes(),
        );

        let user = current_username();
        let listener = StdTcpListener::bind(("127.0.0.1", 0)).expect("reserve port");
        let port = listener.local_addr().expect("reserved addr").port();
        drop(listener);

        let config = format!(
            "ListenAddress 127.0.0.1\n\
             Port {port}\n\
             HostKey \"{}\"\n\
             AuthorizedKeysFile \"{}\"\n\
             AllowUsers {user}\n\
             StrictModes no\n\
             UsePAM no\n\
             PubkeyAuthentication yes\n\
             PasswordAuthentication no\n\
             KbdInteractiveAuthentication no\n\
             PidFile none\n\
             Subsystem sftp internal-sftp\n",
            host_key_path.display(),
            auth_keys_path.display(),
        );
        fs::write(&config_path, config).expect("write sshd_config");

        let stderr_file = StdFile::create(&log_path).expect("create sshd log");
        let child = Command::new(SSHD_BINARY)
            .args(["-D", "-e", "-f"])
            .arg(&config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .expect("spawn sshd");
        let mut fixture = Self {
            child,
            port,
            user,
            host_pub,
            client_key_path,
            known_hosts_path,
            root_dir,
            log_path,
            _dir: dir,
        };
        fixture.wait_ready().await;
        Some(fixture)
    }

    async fn wait_ready(&mut self) {
        for _ in 0..100 {
            if let Some(status) = self.child.try_wait().expect("poll sshd") {
                let log = fs::read_to_string(&self.log_path).unwrap_or_default();
                panic!("sshd exited early with {status}: {log}");
            }
            if tokio::net::TcpStream::connect(("127.0.0.1", self.port))
                .await
                .is_ok()
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let log = fs::read_to_string(&self.log_path).unwrap_or_default();
        panic!("sshd did not listen on 127.0.0.1:{}: {log}", self.port);
    }

    fn target(&self) -> ResolvedTarget {
        let uri_text = format!(
            "sftp://{}@127.0.0.1:{}{}",
            self.user,
            self.port,
            self.root_dir.display()
        );
        ResolvedTarget {
            uri: RemoteUri::parse(&uri_text).expect("sshd uri"),
            connect_host: "127.0.0.1".to_owned(),
            port: self.port,
            fallback_ips: Vec::new(),
            user: Some(self.user.clone()),
            identity_files: vec![self.client_key_path.clone()],
            agent_socket: None,
            known_hosts_path: Some(self.known_hosts_path.clone()),
        }
    }
}

fn write_mode_0600(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).expect("write private fixture file");
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("chmod 0600");
}

fn current_username() -> String {
    let output = Command::new("id")
        .arg("-un")
        .output()
        .expect("resolve current username via id -un");
    assert!(output.status.success(), "id -un failed");
    String::from_utf8(output.stdout)
        .expect("utf-8 username")
        .trim()
        .to_owned()
}

async fn verify_live_sshd_file_ops(backend: &SftpBackend, root_dir: &Path) {
    let root = backend.root_id();
    let stats = backend.statfs().await.expect("live statfs");
    assert!(stats.bsize > 0);

    // Exceeds typical SFTP chunk limits so reads and writes span multiple packets.
    let payload_vec: Vec<u8> = (0..300_000_usize)
        .map(|idx| u8::try_from(idx % 251).expect("byte"))
        .collect();
    let payload = Bytes::from(payload_vec);
    let (alpha_attr, alpha_write) = backend
        .create(&root, "alpha.bin", 0o640, 0)
        .await
        .expect("create alpha");
    let written = backend
        .write(alpha_write, 0, payload.clone())
        .await
        .expect("write alpha");
    assert_eq!(written, u32::try_from(payload.len()).expect("len"));
    backend.flush(alpha_write).await.expect("flush alpha");
    backend
        .fsync(alpha_write, false)
        .await
        .expect("fsync alpha");
    backend
        .release(OpenHandle::Write(alpha_write))
        .await
        .expect("release alpha write");

    let alpha_read = backend.open_read(&alpha_attr.id).await.expect("open alpha");
    let read_back = backend
        .read(alpha_read, 0, u32::try_from(payload.len()).expect("len"))
        .await
        .expect("read alpha");
    assert_eq!(read_back, payload);
    assert_eq!(
        fs::read(root_dir.join("alpha.bin")).expect("disk read"),
        payload
    );
    backend
        .release(OpenHandle::Read(alpha_read))
        .await
        .expect("release alpha read");

    let before_setattr = backend
        .getattr(&alpha_attr.id)
        .await
        .expect("getattr before setattr");
    let updated = backend
        .setattr(
            &alpha_attr.id,
            SetAttr {
                mode: Some(0o600),
                size: Some(4096),
                mtime: Some(Timestamp::new(1_700_000_000, 0)),
                ..SetAttr::default()
            },
        )
        .await
        .expect("setattr alpha");
    assert_eq!(updated.perm, 0o600);
    assert_eq!(updated.size, 4096);
    assert_eq!(updated.mtime.secs, 1_700_000_000);
    assert_eq!(updated.atime.secs, before_setattr.atime.secs);

    let (_, target_write) = backend
        .create(&root, "target.bin", 0o644, 0)
        .await
        .expect("create target");
    backend
        .write(target_write, 0, Bytes::from_static(b"stale"))
        .await
        .expect("write target");
    backend
        .release(OpenHandle::Write(target_write))
        .await
        .expect("release target");

    let entries = backend.readdir(&root).await.expect("readdir root");
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert!(names.contains(&"alpha.bin"));
    assert!(names.contains(&"target.bin"));
    assert!(!names.contains(&".") && !names.contains(&".."));

    backend
        .rename(&root, "alpha.bin", &root, "target.bin", 0)
        .await
        .expect("posix-rename overwrite");
    assert_eq!(
        backend.lookup(&root, "alpha.bin").await,
        Err(VfsError::NotFound)
    );
    assert_eq!(
        fs::read(root_dir.join("target.bin")).expect("disk renamed"),
        payload[..4096]
    );

    backend
        .unlink(&root, "target.bin")
        .await
        .expect("unlink target");
    assert_eq!(
        backend.lookup(&root, "target.bin").await,
        Err(VfsError::NotFound)
    );
    assert!(!root_dir.join("target.bin").exists());
}

#[tokio::test]
async fn live_sshd_tofu_pubkey_and_sftp_ops() {
    let Some(fixture) = SshdFixture::spawn().await else {
        return;
    };
    let target = fixture.target();
    let (expected_alg, expected_blob) = encode_openssh_parts(&fixture.host_pub).expect("parts");

    let mut tofu_prompter = ScriptedPrompter::new([PromptReply::Accept { remember: true }]);
    let tofu_backend = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        10,
        fast_backoff(),
        &mut tofu_prompter,
    )
    .await
    .expect("live sshd TOFU connect");
    assert_eq!(
        tofu_prompter.seen,
        vec![PromptRequest::HostKey {
            uri: target.uri.as_str().to_owned(),
            host: "127.0.0.1".to_owned(),
            port: fixture.port,
            status: HostKeyStatus::Unknown,
            algorithm: expected_alg,
            public_key: expected_blob,
            sha256_fingerprint: fixture.host_pub.fingerprint(HashAlg::Sha256).to_string(),
        }]
    );
    assert!(!fixture.known_hosts_path.exists());
    drop(tofu_backend);

    fs::write(
        &fixture.known_hosts_path,
        format!(
            "[127.0.0.1]:{} {}\n",
            fixture.port,
            openssh_line(&fixture.host_pub)
        ),
    )
    .expect("seed known_hosts");
    let mut trusted_prompter = ScriptedPrompter::new([]);
    let backend = SftpBackend::connect_target(
        &target,
        None,
        Duration::from_secs(5),
        10,
        fast_backoff(),
        &mut trusted_prompter,
    )
    .await
    .expect("live sshd known_hosts connect");
    assert_eq!(trusted_prompter.seen, Vec::new());

    verify_live_sshd_file_ops(&backend, &fixture.root_dir).await;

    // Fallback IPs resolve unresolvable .local-style hosts while known_hosts stays pinned to the logical host.
    let fallback_uri = RemoteUri::parse(&format!(
        "sftp://{}@nas-fallback.invalid:{}{}",
        fixture.user,
        fixture.port,
        fixture.root_dir.display()
    ))
    .expect("fallback sftp uri");
    let fallback_target = ResolvedTarget {
        uri: fallback_uri,
        connect_host: "nas-fallback.invalid".to_owned(),
        port: fixture.port,
        fallback_ips: vec![std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)],
        user: Some(fixture.user.clone()),
        identity_files: vec![fixture.client_key_path.clone()],
        agent_socket: None,
        known_hosts_path: Some(fixture.known_hosts_path.clone()),
    };
    let mut fallback_prompter = ScriptedPrompter::new([PromptReply::Accept { remember: false }]);
    let fallback_backend = SftpBackend::connect_target(
        &fallback_target,
        None,
        Duration::from_secs(5),
        10,
        fast_backoff(),
        &mut fallback_prompter,
    )
    .await
    .expect("live sshd fallback ip connect");
    assert!(matches!(
        fallback_prompter.seen.first(),
        Some(PromptRequest::HostKey { host, .. }) if host == "nas-fallback.invalid"
    ));
    let _ = fallback_backend
        .readdir(&fallback_backend.root_id())
        .await
        .expect("readdir via fallback ip");
}
