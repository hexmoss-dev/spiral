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

#[cfg(test)]
mod tests {
    use zvariant::serialized::Context;
    use zvariant::{LE, to_bytes};

    use super::*;

    fn assert_dbus_roundtrip<T>(value: &T)
    where
        T: Type + Serialize + for<'de> Deserialize<'de> + PartialEq + fmt::Debug,
    {
        let context = Context::new_dbus(LE, 0);
        let encoded = to_bytes(context, value).expect("encode dbus");
        let (decoded, _): (T, usize) = encoded.deserialize().expect("decode dbus");
        assert_eq!(&decoded, value);
    }

    #[test]
    fn dtos_round_trip_in_dbus_wire_format() {
        assert_dbus_roundtrip(&MountInfo {
            id: "abcd".to_owned(),
            uri: "smb://nas.local/media".to_owned(),
            mount_path: "/run/user/1000/spiral-vfs/smb-nas-local-media-abcd".to_owned(),
            display_name: "media on nas.local".to_owned(),
            icon_name: "folder-remote-symbolic".to_owned(),
            protocol_tag: "SMB".to_owned(),
            is_removable: false,
            can_copy_range: true,
            has_random_write: true,
            has_xattrs: false,
        });
        assert_dbus_roundtrip(&DiscoveredEntry {
            id: "mdns-1".to_owned(),
            uri: "sftp://box.local/".to_owned(),
            display_name: "box.local".to_owned(),
            icon_name: "folder-remote-symbolic".to_owned(),
            protocol_tag: "SFTP".to_owned(),
            is_removable: false,
            bus_device: String::new(),
        });
        assert_dbus_roundtrip(&ExportEntry {
            name: "media".to_owned(),
            uri: "smb://nas.local/media".to_owned(),
            comment: "Shared videos".to_owned(),
        });
        assert_dbus_roundtrip(&PromptRequest::HostKey {
            uri: "sftp://box.local/".to_owned(),
            host: "box.local".to_owned(),
            port: 22,
            status: HostKeyStatus::Changed,
            algorithm: "ssh-ed25519".to_owned(),
            public_key: "AAAAC3NzaC1lZDI1NTE5AAAAITest".to_owned(),
            sha256_fingerprint: "SHA256:deadbeef".to_owned(),
        });
        assert_dbus_roundtrip(&PromptRequest::TlsCertificate {
            uri: "davs://cloud.local/".to_owned(),
            host: "cloud.local".to_owned(),
            port: 443,
            subject: "CN=cloud.local".to_owned(),
            issuer: "CN=local-ca".to_owned(),
            sha256_fingerprint: "ab:cd".to_owned(),
            reason: "unknown issuer".to_owned(),
        });
        assert_dbus_roundtrip(&PromptRequest::DeviceTrust {
            uri: "mtp://usb-001-002/".to_owned(),
            device_name: "Phone".to_owned(),
            message: "Unlock device and select file transfer".to_owned(),
        });
        let reply = PromptReply::Credentials {
            username: "alice".to_owned(),
            domain: "WORKGROUP".to_owned(),
            password: "top-secret-password".to_owned(),
            anonymous: false,
            scope: AuthScope::Session,
        };
        assert!(!format!("{reply:?}").contains("top-secret-password"));
        assert_dbus_roundtrip(&reply);
    }
}
