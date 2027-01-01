use std::net::IpAddr;

use smb2::Tree;
use smb2::rpc::srvsvc::{STYPE_DISKTREE, STYPE_SPECIAL, ShareInfo};
use spiral_vfs_common::{ExportEntry, RemoteUri, Scheme};
use spiral_vfs_fuse::{VfsError, VfsResult, validate_entry_name};

const SMB_DEFAULT_PORT: u16 = 445;
const SHARE_TYPE_MASK: u32 = 0x0FFF_FFFF;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmbHost {
    pub addr: String,
    pub server_name: String,
    pub port: u16,
    pub fallback_ips: Vec<IpAddr>,
    pub host_uri: RemoteUri,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmbTarget {
    pub addr: String,
    pub server_name: String,
    pub port: u16,
    pub fallback_ips: Vec<IpAddr>,
    pub share: String,
    pub base_prefix: String,
}

pub fn parse_host_target(uri: &RemoteUri) -> VfsResult<SmbHost> {
    ensure_smb_scheme(uri)?;
    let port = uri.effective_port().unwrap_or(SMB_DEFAULT_PORT);
    let server_name = uri.host().to_owned();
    Ok(SmbHost {
        addr: format_socket_addr(&server_name, port),
        server_name,
        port,
        fallback_ips: Vec::new(),
        host_uri: uri.host_only_uri(),
    })
}

pub fn parse_mount_target(uri: &RemoteUri) -> VfsResult<SmbTarget> {
    let host = parse_host_target(uri)?;
    let mut segments = uri.path().split('/').filter(|segment| !segment.is_empty());
    let share = segments
        .next()
        .ok_or_else(|| VfsError::InvalidInput("SMB URI is missing a share name".to_owned()))?;
    validate_smb_segment(share, "share name")?;

    let mut prefix_parts = Vec::new();
    for segment in segments {
        validate_smb_segment(segment, "path segment")?;
        prefix_parts.push(segment);
    }

    Ok(SmbTarget {
        addr: host.addr,
        server_name: host.server_name,
        port: host.port,
        fallback_ips: host.fallback_ips,
        share: share.to_owned(),
        base_prefix: prefix_parts.join("/"),
    })
}

pub fn format_socket_addr(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn validate_smb_segment<'a>(segment: &'a str, label: &str) -> VfsResult<&'a str> {
    validate_entry_name(segment)?;
    if segment.contains('\\') {
        return Err(VfsError::InvalidInput(format!(
            "SMB {label} must not contain backslashes: {segment:?}"
        )));
    }
    Ok(segment)
}

pub fn join_relative(parent: &str, name: &str) -> VfsResult<String> {
    let valid_name = validate_smb_segment(name, "entry name")?;
    let clean_parent = validate_relative_path(parent)?;
    if clean_parent.is_empty() {
        Ok(valid_name.to_owned())
    } else {
        Ok(format!("{clean_parent}/{valid_name}"))
    }
}

pub fn validate_relative_path(path: &str) -> VfsResult<String> {
    if path.is_empty() {
        return Ok(String::new());
    }
    if path.starts_with(['/', '\\']) {
        return Err(VfsError::InvalidInput(format!(
            "SMB relative path must not be rooted: {path:?}"
        )));
    }
    let mut parts = Vec::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            return Err(VfsError::InvalidInput(format!(
                "SMB relative path contains an empty segment: {path:?}"
            )));
        }
        parts.push(validate_smb_segment(segment, "path segment")?);
    }
    Ok(parts.join("/"))
}

pub fn share_relative_path(base_prefix: &str, mount_rel: &str) -> VfsResult<String> {
    let clean_base = validate_relative_path(base_prefix)?;
    let clean_rel = validate_relative_path(mount_rel)?;
    match (clean_base.is_empty(), clean_rel.is_empty()) {
        (true, true) => Ok(String::new()),
        (true, false) => Ok(clean_rel),
        (false, true) => Ok(clean_base),
        (false, false) => Ok(format!("{clean_base}/{clean_rel}")),
    }
}

pub fn format_tree_wire_path(tree: &Tree, server_name: &str, share_rel: &str) -> String {
    let encoded = smb2::encode_path(share_rel);
    if !tree.is_dfs {
        return encoded;
    }
    if encoded.is_empty() {
        format!("{server_name}\\{}", tree.share_name)
    } else {
        format!("{server_name}\\{}\\{encoded}", tree.share_name)
    }
}

pub fn normalize_case_key(path: &str) -> String {
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join("/")
}

pub fn filter_export_shares(host_uri: &RemoteUri, shares: Vec<ShareInfo>) -> Vec<ExportEntry> {
    let base = host_uri.host_only_uri();
    let mut exports = Vec::new();
    for share in shares {
        if !is_browsable_disk_share(&share) {
            continue;
        }
        let Ok(canonical) = base.join_relative(&share.name) else {
            continue;
        };
        exports.push(ExportEntry {
            name: share.name,
            uri: canonical.as_str().to_owned(),
            comment: share.comment,
        });
    }
    exports.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    });
    exports.dedup_by(|right, left| left.name == right.name);
    exports
}

fn is_browsable_disk_share(share: &ShareInfo) -> bool {
    let is_disk = (share.share_type & SHARE_TYPE_MASK) == STYPE_DISKTREE;
    let is_special = (share.share_type & STYPE_SPECIAL) != 0;
    is_disk
        && !is_special
        && !share.name.ends_with('$')
        && validate_smb_segment(&share.name, "share name").is_ok()
}

pub fn split_domain_user<'a>(username: &'a str, domain: &'a str) -> (&'a str, &'a str) {
    if !domain.is_empty() {
        return (domain, username);
    }
    match username.split_once('\\') {
        Some((parsed_domain, parsed_user))
            if !parsed_domain.is_empty() && !parsed_user.is_empty() =>
        {
            (parsed_domain, parsed_user)
        }
        _ => ("", username),
    }
}

fn ensure_smb_scheme(uri: &RemoteUri) -> VfsResult<()> {
    if uri.scheme() != Scheme::Smb {
        return Err(VfsError::InvalidInput(format!(
            "expected smb URI scheme, got {}",
            uri.scheme().as_str()
        )));
    }
    Ok(())
}
