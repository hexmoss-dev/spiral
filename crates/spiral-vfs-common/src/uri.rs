use std::fmt;
use std::str::FromStr;

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;
use url::{Host, Url};

use crate::scheme::{Scheme, SchemeParseError};

const MAX_DIR_PREFIX_LEN: usize = 64;
const DIR_HASH_HEX_LEN: usize = 16;
const MOUNT_ID_BYTES: usize = 16;

const PATH_SEGMENT_ENCODE_SET: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'/')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'`')
    .add(b'{')
    .add(b'}');

const USERINFO_ENCODE_SET: &AsciiSet = &PATH_SEGMENT_ENCODE_SET
    .add(b':')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'|');

#[derive(Debug, Error, PartialEq, Eq)]
pub enum UriError {
    #[error("URI contains a NUL byte")]
    NullByte,
    #[error("invalid URI syntax: {0}")]
    InvalidSyntax(String),
    #[error(transparent)]
    UnsupportedScheme(#[from] SchemeParseError),
    #[error("URI is missing a host")]
    MissingHost,
    #[error("URI host contains invalid characters: {0}")]
    InvalidHost(String),
    #[error("URI must not embed a password")]
    EmbeddedPassword,
    #[error("URI component is not valid UTF-8 after percent-decoding")]
    InvalidUtf8,
    #[error("URI path segment contains an encoded slash")]
    EncodedSeparator,
    #[error("URI must not include a query string")]
    UnexpectedQuery,
    #[error("URI must not include a fragment")]
    UnexpectedFragment,
}

#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemoteUri {
    scheme: Scheme,
    username: Option<String>,
    host: String,
    port: Option<u16>,
    path: String,
    canonical: String,
}

impl RemoteUri {
    pub fn parse(input: &str) -> Result<Self, UriError> {
        if input.contains('\0') {
            return Err(UriError::NullByte);
        }
        let parsed = Url::parse(input).map_err(|err| UriError::InvalidSyntax(err.to_string()))?;
        let scheme = Scheme::from_str(parsed.scheme())?;
        if parsed.password().is_some() {
            return Err(UriError::EmbeddedPassword);
        }
        if parsed.query().is_some() {
            return Err(UriError::UnexpectedQuery);
        }
        if parsed.fragment().is_some() {
            return Err(UriError::UnexpectedFragment);
        }
        let username = decode_username(parsed.username())?;
        let host = canonicalize_host(parsed.host())?;
        let port = parsed
            .port()
            .filter(|&port| Some(port) != scheme.default_port());
        let path = normalize_encoded_path(parsed.path())?;
        Ok(Self::from_parts(scheme, username, host, port, path))
    }

    fn from_parts(
        scheme: Scheme,
        username: Option<String>,
        host: String,
        port: Option<u16>,
        path: String,
    ) -> Self {
        let canonical = format_canonical(scheme, username.as_deref(), &host, port, &path);
        Self {
            scheme,
            username,
            host,
            port,
            path,
            canonical,
        }
    }

    pub const fn scheme(&self) -> Scheme {
        self.scheme
    }

    pub fn username(&self) -> Option<&str> {
        self.username.as_deref()
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub const fn port(&self) -> Option<u16> {
        self.port
    }

    pub const fn effective_port(&self) -> Option<u16> {
        match self.port {
            Some(port) => Some(port),
            None => self.scheme.default_port(),
        }
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn as_str(&self) -> &str {
        &self.canonical
    }

    pub fn is_host_only(&self) -> bool {
        matches!(self.scheme, Scheme::Smb | Scheme::Nfs) && self.path == "/"
    }

    #[must_use]
    pub fn host_only_uri(&self) -> Self {
        Self::from_parts(
            self.scheme,
            self.username.clone(),
            self.host.clone(),
            self.port,
            "/".to_owned(),
        )
    }

    pub fn display_label(&self) -> String {
        let host_label = match self.port {
            Some(port) if self.host.contains(':') => format!("[{}]:{port}", self.host),
            Some(port) => format!("{}:{port}", self.host),
            None => self.host.clone(),
        };
        match self.path.rsplit('/').find(|segment| !segment.is_empty()) {
            Some(leaf) => format!("{leaf} on {host_label}"),
            None => host_label,
        }
    }

    pub fn join_relative(&self, relative: &str) -> Result<Self, UriError> {
        if relative.contains('\0') {
            return Err(UriError::NullByte);
        }
        let mut segments: Vec<&str> = self
            .path
            .split('/')
            .filter(|segment| !segment.is_empty())
            .collect();
        for segment in relative.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    segments.pop();
                }
                normal => segments.push(normal),
            }
        }
        let joined = join_segments(&segments);
        Ok(Self::from_parts(
            self.scheme,
            self.username.clone(),
            self.host.clone(),
            self.port,
            joined,
        ))
    }

    pub fn mount_id(&self) -> String {
        let digest = Sha256::digest(self.canonical.as_bytes());
        encode_lower_hex(&digest[..MOUNT_ID_BYTES])
    }

    pub fn mount_dir_name(&self) -> String {
        let id = self.mount_id();
        let suffix = &id[..DIR_HASH_HEX_LEN];
        let mut raw_label = format!("{}-{}", self.scheme.as_str(), self.host);
        if self.path != "/" {
            raw_label.push('-');
            raw_label.push_str(self.path.trim_start_matches('/'));
        }
        let prefix = sanitize_prefix(&raw_label, MAX_DIR_PREFIX_LEN);
        if prefix.is_empty() {
            format!("mount-{suffix}")
        } else {
            format!("{prefix}-{suffix}")
        }
    }
}

impl fmt::Display for RemoteUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical)
    }
}

impl fmt::Debug for RemoteUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RemoteUri").field(&self.canonical).finish()
    }
}

impl FromStr for RemoteUri {
    type Err = UriError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Self::parse(raw)
    }
}

impl Serialize for RemoteUri {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical)
    }
}

impl<'de> Deserialize<'de> for RemoteUri {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

fn decode_username(raw: &str) -> Result<Option<String>, UriError> {
    if raw.is_empty() {
        return Ok(None);
    }
    let decoded = decode_utf8_no_nul(raw)?;
    Ok((!decoded.is_empty()).then_some(decoded))
}

fn canonicalize_host(host: Option<Host<&str>>) -> Result<String, UriError> {
    let Some(host) = host else {
        return Err(UriError::MissingHost);
    };
    let normalized = match host {
        Host::Domain(domain) => domain.to_ascii_lowercase(),
        Host::Ipv4(addr) => addr.to_string(),
        Host::Ipv6(addr) => addr.to_string(),
    };
    if normalized.is_empty() {
        return Err(UriError::MissingHost);
    }
    if normalized
        .bytes()
        .any(|byte| byte <= 0x20 || byte == 0x7f || byte == b'/')
    {
        return Err(UriError::InvalidHost(normalized));
    }
    Ok(normalized)
}

fn normalize_encoded_path(raw_path: &str) -> Result<String, UriError> {
    let mut segments = Vec::new();
    for raw_segment in raw_path.split('/') {
        if raw_segment.is_empty() {
            continue;
        }
        let decoded = decode_utf8_no_nul(raw_segment)?;
        if decoded.contains('/') {
            return Err(UriError::EncodedSeparator);
        }
        match decoded.as_str() {
            "." => {}
            ".." => {
                segments.pop();
            }
            _ => segments.push(decoded),
        }
    }
    let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
    Ok(join_segments(&refs))
}

fn decode_utf8_no_nul(raw: &str) -> Result<String, UriError> {
    let decoded = percent_decode_str(raw)
        .decode_utf8()
        .map_err(|_| UriError::InvalidUtf8)?
        .into_owned();
    if decoded.contains('\0') {
        return Err(UriError::NullByte);
    }
    Ok(decoded)
}

fn join_segments(segments: &[&str]) -> String {
    if segments.is_empty() {
        return "/".to_owned();
    }
    let mut path = String::new();
    for segment in segments {
        path.push('/');
        path.push_str(segment);
    }
    path
}

fn format_canonical(
    scheme: Scheme,
    username: Option<&str>,
    host: &str,
    port: Option<u16>,
    path: &str,
) -> String {
    let mut out = format!("{}://", scheme.as_str());
    if let Some(user) = username {
        out.push_str(&utf8_percent_encode(user, USERINFO_ENCODE_SET).to_string());
        out.push('@');
    }
    if host.contains(':') {
        out.push('[');
        out.push_str(host);
        out.push(']');
    } else {
        out.push_str(host);
    }
    if let Some(port) = port {
        out.push(':');
        out.push_str(&port.to_string());
    }
    if path == "/" {
        out.push('/');
    } else {
        for segment in path.split('/').filter(|part| !part.is_empty()) {
            out.push('/');
            out.push_str(&utf8_percent_encode(segment, PATH_SEGMENT_ENCODE_SET).to_string());
        }
    }
    out
}

fn sanitize_prefix(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    let mut pending_dash = false;
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                if out.len() + 1 >= max_len {
                    break;
                }
                out.push('-');
            }
            if out.len() >= max_len {
                break;
            }
            out.push(byte.to_ascii_lowercase() as char);
            pending_dash = false;
        } else {
            pending_dash = true;
        }
    }
    out
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_scheme_host_default_port_and_path() {
        let uri = RemoteUri::parse("SSH://Alice@Files.EXAMPLE.com:22/srv//data/../My%20Docs/")
            .expect("valid uri");
        assert_eq!(uri.scheme(), Scheme::Sftp);
        assert_eq!(uri.username(), Some("Alice"));
        assert_eq!(uri.host(), "files.example.com");
        assert_eq!(uri.port(), None);
        assert_eq!(uri.effective_port(), Some(22));
        assert_eq!(uri.path(), "/srv/My Docs");
        assert_eq!(uri.as_str(), "sftp://Alice@files.example.com/srv/My%20Docs");
        assert_eq!(uri.display_label(), "My Docs on files.example.com");
    }

    #[test]
    fn preserves_non_default_port_and_ipv6_brackets() {
        let uri = RemoteUri::parse("DAVS://[2001:DB8::1]:8443/remote.php/dav").expect("ipv6 uri");
        assert_eq!(uri.host(), "2001:db8::1");
        assert_eq!(uri.port(), Some(8443));
        assert_eq!(uri.as_str(), "davs://[2001:db8::1]:8443/remote.php/dav");
        assert_eq!(uri.display_label(), "dav on [2001:db8::1]:8443");
    }

    #[test]
    fn host_only_applies_to_smb_and_nfs_root_only() {
        let smb_root = RemoteUri::parse("smb://NAS.local").expect("smb root");
        assert!(smb_root.is_host_only());
        assert_eq!(smb_root.as_str(), "smb://nas.local/");

        let smb_share = RemoteUri::parse("smb://nas.local/media").expect("smb share");
        assert!(!smb_share.is_host_only());
        assert_eq!(smb_share.host_only_uri(), smb_root);

        let nfs_root = RemoteUri::parse("nfs://nas.local/").expect("nfs root");
        assert!(nfs_root.is_host_only());

        let dav_root = RemoteUri::parse("dav://nas.local/").expect("dav root");
        assert!(!dav_root.is_host_only());
    }

    #[test]
    fn join_relative_normalizes_and_clamps_at_root() {
        let base = RemoteUri::parse("sftp://host/home/user").expect("base");
        let joined = base.join_relative("../shared/./notes.txt").expect("joined");
        assert_eq!(joined.path(), "/home/shared/notes.txt");
        let clamped = base.join_relative("../../../../etc").expect("clamped");
        assert_eq!(clamped.path(), "/etc");
        assert_eq!(base.join_relative("bad\0name"), Err(UriError::NullByte));
    }

    #[test]
    fn rejects_nul_encoded_slash_password_and_missing_host() {
        assert_eq!(RemoteUri::parse("smb://host/a\0b"), Err(UriError::NullByte));
        assert_eq!(
            RemoteUri::parse("smb://host/a%00b"),
            Err(UriError::NullByte)
        );
        assert_eq!(
            RemoteUri::parse("smb://host/a%2Fb"),
            Err(UriError::EncodedSeparator)
        );
        assert_eq!(
            RemoteUri::parse("smb://user:secret@host/share"),
            Err(UriError::EmbeddedPassword)
        );
        assert_eq!(RemoteUri::parse("smb:///share"), Err(UriError::MissingHost));
        assert_eq!(
            RemoteUri::parse("davs://host/path?raw=1"),
            Err(UriError::UnexpectedQuery)
        );
        assert_eq!(
            RemoteUri::parse("sftp://host/path#section"),
            Err(UriError::UnexpectedFragment)
        );
    }

    #[test]
    fn mount_dir_name_avoids_collisions_and_stays_bounded() {
        let first = RemoteUri::parse("smb://host/a-b").expect("first");
        let second = RemoteUri::parse("smb://host/a_b").expect("second");
        assert_ne!(first.mount_dir_name(), second.mount_dir_name());
        assert_ne!(first.mount_id(), second.mount_id());

        let long_segment = "x".repeat(400);
        let long_uri =
            RemoteUri::parse(&format!("davs://example.org/{long_segment}")).expect("long");
        let dir_name = long_uri.mount_dir_name();
        assert!(!dir_name.is_empty());
        assert_ne!(dir_name, ".");
        assert_ne!(dir_name, "..");
        assert!(!dir_name.contains('/'));
        assert!(!dir_name.contains('\0'));
        assert!(dir_name.len() <= MAX_DIR_PREFIX_LEN + 1 + DIR_HASH_HEX_LEN);
        assert!(dir_name.len() < 255);
    }
}
