//! Async session-bus client and presentation cache for `org.hexmoss.Spiral.Vfs1`.

mod cache;
mod client;
mod signals;

use std::path::PathBuf;
use std::rc::Rc;

use futures_channel::oneshot;
use spiral_vfs_common::{PromptReply, PromptRequest, RemoteUri, Scheme, UriError};

use crate::tr;

pub use cache::{
    cached_discovered, cached_mount_for_path, cached_mount_for_uri, cached_mounts,
    discovered_file_entries, export_file_entries, friendly_crumbs_for_path, friendly_crumbs_in,
    friendly_display_name_for_path, friendly_icon_for_path, has_xattrs_for_path, mount_for_path_in,
    mount_for_uri_in, parent_for_managed_root, remote_uri_for_path, remote_uri_for_path_in,
    set_cached_discovered, set_cached_mounts,
};
pub use client::{
    DiscoveryLease, forget_credentials, has_active_discovery_lease, list_discovered,
    list_discovered_if_running, list_exports, list_mounts, list_mounts_if_running, mount, unmount,
};
pub use signals::watch_signals;

const MAX_SAVED_SERVERS: usize = 10;
const NETWORK_PROTOCOL_TAGS: [&str; 5] = ["SMB", "NFS", "SFTP", "DAV", "DAVS"];

pub type PromptHandler = Rc<dyn Fn(PromptRequest) -> oneshot::Receiver<PromptReply>>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VfsError {
    #[error("{0}")]
    Bus(String),
    #[error("failed to start {}: {detail}", binary.display())]
    SpawnDaemon { binary: PathBuf, detail: String },
    #[error("{}", tr!("vfs-service-unavailable"))]
    ServiceUnavailable,
    #[error("{0}")]
    Method(String),
}

impl From<zbus::Error> for VfsError {
    fn from(err: zbus::Error) -> Self {
        match err {
            zbus::Error::MethodError(_, Some(detail), _) => Self::Method(detail),
            other => Self::Bus(other.to_string()),
        }
    }
}

impl From<zbus::names::Error> for VfsError {
    fn from(err: zbus::names::Error) -> Self {
        Self::Bus(err.to_string())
    }
}

impl From<zbus::zvariant::Error> for VfsError {
    fn from(err: zbus::zvariant::Error) -> Self {
        Self::Bus(err.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsEvent {
    MountsChanged,
    MountLost { id: String, reason: String },
    DiscoveryChanged,
    DaemonRestarted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    Empty,
    UnsupportedScheme(String),
    EmbeddedPassword,
    MissingHost,
    Invalid(String),
}

impl AddressError {
    pub fn message(&self) -> String {
        match self {
            Self::Empty => String::new(),
            Self::UnsupportedScheme(scheme) => {
                tr!("unsupported-server-scheme", scheme = scheme.as_str())
            }
            Self::EmbeddedPassword => tr!("server-address-cannot-include-password"),
            Self::MissingHost => tr!("server-address-needs-host"),
            Self::Invalid(detail) => tr!("invalid-server-address", detail = detail.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAddress {
    pub uri: RemoteUri,
    pub is_cleartext: bool,
}

pub fn validate_server_address(raw: &str) -> Result<ParsedAddress, AddressError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AddressError::Empty);
    }
    let Some((scheme_raw, _)) = trimmed.split_once("://") else {
        return Err(AddressError::Invalid(trimmed.to_owned()));
    };
    if scheme_raw.is_empty() {
        return Err(AddressError::Invalid(trimmed.to_owned()));
    }
    match RemoteUri::parse(trimmed) {
        Ok(uri) => Ok(ParsedAddress {
            is_cleartext: uri.scheme() == Scheme::Dav,
            uri,
        }),
        Err(UriError::UnsupportedScheme(err)) => Err(AddressError::UnsupportedScheme(err.0)),
        Err(UriError::EmbeddedPassword) => Err(AddressError::EmbeddedPassword),
        Err(UriError::MissingHost) => Err(AddressError::MissingHost),
        Err(err) => Err(AddressError::Invalid(err.to_string())),
    }
}

pub fn network_protocol_tag(raw: &str) -> Option<&'static str> {
    NETWORK_PROTOCOL_TAGS
        .into_iter()
        .find(|&tag| tag.eq_ignore_ascii_case(raw))
}

pub fn saved_servers() -> Vec<String> {
    crate::prefs::with_views(|views| views.network_servers.clone())
}

pub fn remember_server(raw_uri: &str) {
    let Ok(parsed) = RemoteUri::parse(raw_uri) else {
        return;
    };
    if parsed.scheme().is_removable() {
        return;
    }
    let canonical = parsed.as_str().to_owned();
    crate::prefs::change_views(|views| {
        views.network_servers.retain(|entry| {
            entry != &canonical
                && RemoteUri::parse(entry).map_or(true, |existing| existing != parsed)
        });
        views.network_servers.insert(0, canonical);
        views.network_servers.truncate(MAX_SAVED_SERVERS);
    });
}

pub fn forget_server(raw_uri: &str) {
    let parsed = RemoteUri::parse(raw_uri).ok();
    crate::prefs::change_views(|views| {
        views.network_servers.retain(|entry| {
            entry != raw_uri
                && parsed
                    .as_ref()
                    .is_none_or(|target| RemoteUri::parse(entry).ok().as_ref() != Some(target))
        });
    });
}

/// Removes `raw_uri` from saved servers and clears any matching daemon-stored credentials.
pub fn forget_server_and_credentials(raw_uri: &str) {
    forget_server(raw_uri);
    let uri = raw_uri.to_owned();
    meridian_loop::Task::start(async move {
        if let Err(err) = forget_credentials(&uri).await {
            tracing::debug!("could not clear stored credentials: {err}");
        }
    })
    .detach();
}

pub fn saved_server_label(uri: &RemoteUri) -> String {
    let has_path = uri.path() != "/";
    if has_path {
        return uri.display_label();
    }
    let host = uri.display_label();
    match uri.username() {
        Some(user) => tr!("user-on-host", user = user, host = host),
        None => host,
    }
}

pub fn mount_subtitle(uri: &RemoteUri) -> String {
    let host = match uri.port() {
        Some(port) if uri.host().contains(':') => format!("[{}]:{port}", uri.host()),
        Some(port) => format!("{}:{port}", uri.host()),
        None => uri.host().to_owned(),
    };
    match uri.username() {
        Some(user) => tr!("user-on-host", user = user, host = host),
        None => host,
    }
}

#[cfg(test)]
mod tests;
