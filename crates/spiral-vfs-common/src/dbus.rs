use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::{Zeroize, ZeroizeOnDrop};
use zvariant::{Signature, Type};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MountInfo {
    pub id: String,
    pub uri: String,
    pub mount_path: String,
    pub display_name: String,
    pub icon_name: String,
    pub protocol_tag: String,
    pub is_removable: bool,
    pub can_copy_range: bool,
    pub has_random_write: bool,
    pub has_xattrs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DiscoveredEntry {
    pub id: String,
    pub uri: String,
    pub display_name: String,
    pub icon_name: String,
    pub protocol_tag: String,
    pub is_removable: bool,
    pub bus_device: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ExportEntry {
    pub name: String,
    pub uri: String,
    pub comment: String,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Type, Zeroize,
)]
#[zvariant(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum AuthScope {
    #[default]
    Forget,
    Session,
    Remember,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zvariant(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum PromptKind {
    Credentials,
    HostKey,
    TlsCertificate,
    DeviceTrust,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zvariant(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum HostKeyStatus {
    #[default]
    Unknown,
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptRequest {
    Credentials {
        uri: String,
        message: String,
        username: String,
        domain: String,
        allow_anonymous: bool,
        show_domain: bool,
        default_scope: AuthScope,
    },
    HostKey {
        uri: String,
        host: String,
        port: u16,
        status: HostKeyStatus,
        algorithm: String,
        public_key: String,
        sha256_fingerprint: String,
    },
    TlsCertificate {
        uri: String,
        host: String,
        port: u16,
        subject: String,
        issuer: String,
        sha256_fingerprint: String,
        reason: String,
    },
    DeviceTrust {
        uri: String,
        device_name: String,
        message: String,
    },
}

impl PromptRequest {
    pub const fn kind(&self) -> PromptKind {
        match self {
            Self::Credentials { .. } => PromptKind::Credentials,
            Self::HostKey { .. } => PromptKind::HostKey,
            Self::TlsCertificate { .. } => PromptKind::TlsCertificate,
            Self::DeviceTrust { .. } => PromptKind::DeviceTrust,
        }
    }
}

#[derive(Serialize, Deserialize, Type)]
struct PromptRequestWire {
    kind: PromptKind,
    uri: String,
    message: String,
    username: String,
    domain: String,
    host: String,
    port: u16,
    host_key_status: HostKeyStatus,
    algorithm: String,
    public_key: String,
    sha256_fingerprint: String,
    subject: String,
    issuer: String,
    device_name: String,
    allow_anonymous: bool,
    show_domain: bool,
    default_scope: AuthScope,
}

impl PromptRequestWire {
    fn empty(kind: PromptKind, uri: &str) -> Self {
        Self {
            kind,
            uri: uri.to_owned(),
            message: String::new(),
            username: String::new(),
            domain: String::new(),
            host: String::new(),
            port: 0,
            host_key_status: HostKeyStatus::Unknown,
            algorithm: String::new(),
            public_key: String::new(),
            sha256_fingerprint: String::new(),
            subject: String::new(),
            issuer: String::new(),
            device_name: String::new(),
            allow_anonymous: false,
            show_domain: false,
            default_scope: AuthScope::Forget,
        }
    }
}

impl From<&PromptRequest> for PromptRequestWire {
    fn from(request: &PromptRequest) -> Self {
        match request {
            PromptRequest::Credentials {
                uri,
                message,
                username,
                domain,
                allow_anonymous,
                show_domain,
                default_scope,
            } => Self {
                message: message.clone(),
                username: username.clone(),
                domain: domain.clone(),
                allow_anonymous: *allow_anonymous,
                show_domain: *show_domain,
                default_scope: *default_scope,
                ..Self::empty(PromptKind::Credentials, uri)
            },
            PromptRequest::HostKey {
                uri,
                host,
                port,
                status,
                algorithm,
                public_key,
                sha256_fingerprint,
            } => Self {
                host: host.clone(),
                port: *port,
                host_key_status: *status,
                algorithm: algorithm.clone(),
                public_key: public_key.clone(),
                sha256_fingerprint: sha256_fingerprint.clone(),
                ..Self::empty(PromptKind::HostKey, uri)
            },
            PromptRequest::TlsCertificate {
                uri,
                host,
                port,
                subject,
                issuer,
                sha256_fingerprint,
                reason,
            } => Self {
                host: host.clone(),
                port: *port,
                subject: subject.clone(),
                issuer: issuer.clone(),
                sha256_fingerprint: sha256_fingerprint.clone(),
                message: reason.clone(),
                ..Self::empty(PromptKind::TlsCertificate, uri)
            },
            PromptRequest::DeviceTrust {
                uri,
                device_name,
                message,
            } => Self {
                device_name: device_name.clone(),
                message: message.clone(),
                ..Self::empty(PromptKind::DeviceTrust, uri)
            },
        }
    }
}

impl From<PromptRequestWire> for PromptRequest {
    fn from(wire: PromptRequestWire) -> Self {
        match wire.kind {
            PromptKind::Credentials => Self::Credentials {
                uri: wire.uri,
                message: wire.message,
                username: wire.username,
                domain: wire.domain,
                allow_anonymous: wire.allow_anonymous,
                show_domain: wire.show_domain,
                default_scope: wire.default_scope,
            },
            PromptKind::HostKey => Self::HostKey {
                uri: wire.uri,
                host: wire.host,
                port: wire.port,
                status: wire.host_key_status,
                algorithm: wire.algorithm,
                public_key: wire.public_key,
                sha256_fingerprint: wire.sha256_fingerprint,
            },
            PromptKind::TlsCertificate => Self::TlsCertificate {
                uri: wire.uri,
                host: wire.host,
                port: wire.port,
                subject: wire.subject,
                issuer: wire.issuer,
                sha256_fingerprint: wire.sha256_fingerprint,
                reason: wire.message,
            },
            PromptKind::DeviceTrust => Self::DeviceTrust {
                uri: wire.uri,
                device_name: wire.device_name,
                message: wire.message,
            },
        }
    }
}

// Flat tuple wire shape keeps D-Bus signatures unambiguous across zbus 5 and JSON framing.
impl Type for PromptRequest {
    const SIGNATURE: &'static Signature = PromptRequestWire::SIGNATURE;
}

impl Serialize for PromptRequest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        PromptRequestWire::from(self).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PromptRequest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        PromptRequestWire::deserialize(deserializer).map(Self::from)
    }
}

#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub enum PromptReply {
    Credentials {
        username: String,
        domain: String,
        password: String,
        anonymous: bool,
        scope: AuthScope,
    },
    Accept {
        remember: bool,
    },
    Retry,
    Cancel,
}

impl fmt::Debug for PromptReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Credentials {
                username,
                domain,
                password: _,
                anonymous,
                scope,
            } => f
                .debug_struct("Credentials")
                .field("username", username)
                .field("domain", domain)
                .field("password", &"[redacted]")
                .field("anonymous", anonymous)
                .field("scope", scope)
                .finish(),
            Self::Accept { remember } => f
                .debug_struct("Accept")
                .field("remember", remember)
                .finish(),
            Self::Retry => f.write_str("Retry"),
            Self::Cancel => f.write_str("Cancel"),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize, Type)]
#[zvariant(signature = "s")]
#[serde(rename_all = "snake_case")]
enum PromptReplyTag {
    Credentials,
    Accept,
    Retry,
    Cancel,
}

#[derive(Serialize)]
struct PromptReplyWireRef<'a> {
    tag: PromptReplyTag,
    username: &'a str,
    domain: &'a str,
    password: &'a str,
    anonymous: bool,
    remember: bool,
    scope: AuthScope,
}

#[derive(Deserialize, Type, Zeroize, ZeroizeOnDrop)]
struct PromptReplyWire {
    #[zeroize(skip)]
    tag: PromptReplyTag,
    username: String,
    domain: String,
    password: String,
    anonymous: bool,
    remember: bool,
    scope: AuthScope,
}

impl Type for PromptReply {
    const SIGNATURE: &'static Signature = PromptReplyWire::SIGNATURE;
}

impl Serialize for PromptReply {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match self {
            Self::Credentials {
                username,
                domain,
                password,
                anonymous,
                scope,
            } => PromptReplyWireRef {
                tag: PromptReplyTag::Credentials,
                username,
                domain,
                password,
                anonymous: *anonymous,
                remember: false,
                scope: *scope,
            },
            Self::Accept { remember } => PromptReplyWireRef {
                tag: PromptReplyTag::Accept,
                username: "",
                domain: "",
                password: "",
                anonymous: false,
                remember: *remember,
                scope: AuthScope::Forget,
            },
            Self::Retry => PromptReplyWireRef {
                tag: PromptReplyTag::Retry,
                username: "",
                domain: "",
                password: "",
                anonymous: false,
                remember: false,
                scope: AuthScope::Forget,
            },
            Self::Cancel => PromptReplyWireRef {
                tag: PromptReplyTag::Cancel,
                username: "",
                domain: "",
                password: "",
                anonymous: false,
                remember: false,
                scope: AuthScope::Forget,
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PromptReply {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut wire = PromptReplyWire::deserialize(deserializer)?;
        Ok(match wire.tag {
            PromptReplyTag::Credentials => Self::Credentials {
                username: std::mem::take(&mut wire.username),
                domain: std::mem::take(&mut wire.domain),
                password: std::mem::take(&mut wire.password),
                anonymous: wire.anonymous,
                scope: wire.scope,
            },
            PromptReplyTag::Accept => Self::Accept {
                remember: wire.remember,
            },
            PromptReplyTag::Retry => Self::Retry,
            PromptReplyTag::Cancel => Self::Cancel,
        })
    }
}

/// Caps `/proc/<pid>` `status` and `cgroup` reads during peer sandbox verification.
const MAX_PROC_META_BYTES: u64 = 64 * 1024;
/// Caps `/proc/<pid>/mountinfo` reads so mount-heavy hosts still verify peers.
const MAX_PROC_MOUNTINFO_BYTES: u64 = 4 * 1024 * 1024;

fn read_proc_meta(path: &std::path::Path, limit: u64) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > limit {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn has_child_pid_namespace(status: &str) -> bool {
    status.lines().any(|line| {
        line.strip_prefix("NSpid:")
            .is_some_and(|pids| pids.split_whitespace().count() > 1)
    })
}

fn has_flatpak_mount(mountinfo: &str) -> bool {
    mountinfo
        .lines()
        .any(|line| line.split_whitespace().nth(4) == Some("/.flatpak-info"))
}

fn has_sandbox_cgroup(cgroup: &str) -> bool {
    cgroup.lines().any(|line| {
        line.split('/')
            .any(|segment| segment.starts_with("app-flatpak-") || segment.starts_with("snap."))
    })
}

/// Returns whether the process represented by `process` (`/proc/<pid>`) runs
/// inside a sandbox, returning `fail_closed` when metadata cannot be read.
pub fn is_sandboxed_at(process: &std::path::Path, fail_closed: bool) -> bool {
    let Some(status) = read_proc_meta(&process.join("status"), MAX_PROC_META_BYTES) else {
        return fail_closed;
    };
    if has_child_pid_namespace(&status) {
        return true;
    }
    let Some(mountinfo) = read_proc_meta(&process.join("mountinfo"), MAX_PROC_MOUNTINFO_BYTES)
    else {
        return fail_closed;
    };
    if has_flatpak_mount(&mountinfo) {
        return true;
    }
    let Some(cgroup) = read_proc_meta(&process.join("cgroup"), MAX_PROC_META_BYTES) else {
        return fail_closed;
    };
    if has_sandbox_cgroup(&cgroup) {
        return true;
    }
    matches!(process.join("root").try_exists(), Ok(true))
        && process
            .join("root/.flatpak-info")
            .try_exists()
            .unwrap_or(fail_closed)
}

/// Returns whether `pid` runs inside a sandbox, failing closed if unreadable.
pub fn is_sandboxed_pid(pid: u32) -> bool {
    is_sandboxed_at(&std::path::Path::new("/proc").join(pid.to_string()), true)
}

/// Returns whether this process runs inside a sandbox, failing safe (`false`)
/// if `/proc` is unreadable so peer checks never fail open.
pub fn is_own_process_sandboxed() -> bool {
    is_sandboxed_at(
        &std::path::Path::new("/proc").join(std::process::id().to_string()),
        false,
    )
}

/// Decides whether a D-Bus caller with `peer_pid` is allowed to invoke
/// privileged VFS supervisor methods.
pub fn caller_allowed(
    own_sandboxed: bool,
    peer_pid: u32,
    check_sandboxed: impl FnOnce(u32) -> bool,
) -> bool {
    if peer_pid == 0 {
        return false;
    }
    if own_sandboxed {
        return true;
    }
    !check_sandboxed(peer_pid)
}

/// Decides whether a UNIX control-socket peer is allowed to command a FUSE
/// worker process.
pub fn control_peer_allowed(
    own_uid: u32,
    own_sandboxed: bool,
    supervisor_pid: Option<u32>,
    caller_uid: u32,
    process_id: Option<i32>,
    check_sandboxed: impl FnOnce(u32) -> bool,
) -> bool {
    if caller_uid != own_uid {
        return false;
    }
    let Some(pid) = process_id
        .and_then(|raw| u32::try_from(raw).ok())
        .filter(|&pid| pid > 0)
    else {
        return false;
    };
    if own_sandboxed || supervisor_pid == Some(pid) {
        return true;
    }
    !check_sandboxed(pid)
}

#[cfg(test)]
mod tests;
