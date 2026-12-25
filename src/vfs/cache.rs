use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, RwLock};

use spiral_vfs_common::{DiscoveredEntry, ExportEntry, MountInfo, RemoteUri, Scheme};

use super::network_protocol_tag;
use crate::disks::normalize_lexical;
use crate::location::Location;

static MOUNTS_CACHE: LazyLock<RwLock<Vec<MountInfo>>> = LazyLock::new(|| RwLock::new(Vec::new()));
static DISCOVERED_CACHE: LazyLock<RwLock<Vec<DiscoveredEntry>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));

pub fn set_cached_mounts(mounts: Vec<MountInfo>) {
    *MOUNTS_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = mounts;
}

pub fn cached_mounts() -> Vec<MountInfo> {
    MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn set_cached_discovered(entries: Vec<DiscoveredEntry>) {
    *DISCOVERED_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = entries;
}

pub fn cached_discovered() -> Vec<DiscoveredEntry> {
    DISCOVERED_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn cached_mount_for_path(path: &Path) -> Option<MountInfo> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    mount_for_path_in(path, &mounts).cloned()
}

pub fn has_xattrs_for_path(path: &Path) -> Option<bool> {
    cached_mount_for_path(path).map(|mount| mount.has_xattrs)
}

pub fn cached_mount_for_uri(uri: &RemoteUri) -> Option<(MountInfo, PathBuf)> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    mount_for_uri_in(uri, &mounts)
}

pub fn remote_uri_for_path(path: &Path) -> Option<RemoteUri> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    remote_uri_for_path_in(path, &mounts)
}

pub fn friendly_display_name_for_path(path: &Path) -> Option<String> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let normalized = normalize_lexical(path);
    let mount = mount_for_path_in(&normalized, &mounts)?;
    (normalized == normalize_lexical(Path::new(&mount.mount_path)))
        .then(|| mount.display_name.clone())
}

pub fn friendly_icon_for_path(path: &Path) -> Option<&'static str> {
    let mount = cached_mount_for_path(path)?;
    Some(if mount.is_removable {
        "phone-symbolic"
    } else {
        "folder-remote-symbolic"
    })
}

pub fn friendly_crumbs_for_path(path: &Path) -> Option<Vec<(Option<String>, String, Location)>> {
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    friendly_crumbs_in(path, &mounts)
}

pub fn parent_for_managed_root(path: &Path) -> Option<Option<Location>> {
    let normalized = normalize_lexical(path);
    let mounts = MOUNTS_CACHE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(mount) = mount_for_path_in(&normalized, &mounts)
        && normalized == normalize_lexical(Path::new(&mount.mount_path))
    {
        let host = RemoteUri::parse(&mount.uri)
            .ok()
            .filter(|uri| matches!(uri.scheme(), Scheme::Smb | Scheme::Nfs))
            .map(|uri| Location::RemoteHost(uri.host_only_uri()));
        return Some(host);
    }
    let root = spiral_vfs_common::mount_root().ok()?;
    let rel = normalized.strip_prefix(normalize_lexical(&root)).ok()?;
    (rel.components().count() == 1).then_some(None)
}

pub fn mount_for_path_in<'a>(path: &Path, mounts: &'a [MountInfo]) -> Option<&'a MountInfo> {
    let normalized = normalize_lexical(path);
    mounts
        .iter()
        .filter_map(|mount| {
            let root = normalize_lexical(Path::new(&mount.mount_path));
            normalized
                .starts_with(&root)
                .then_some((root.as_os_str().len(), mount))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, mount)| mount)
}

pub fn remote_uri_for_path_in(path: &Path, mounts: &[MountInfo]) -> Option<RemoteUri> {
    let normalized = normalize_lexical(path);
    let mount = mount_for_path_in(&normalized, mounts)?;
    let root = normalize_lexical(Path::new(&mount.mount_path));
    let base = RemoteUri::parse(&mount.uri).ok()?;
    let rel = normalized.strip_prefix(&root).ok()?;
    let mut joined = base;
    for component in rel.components() {
        let Component::Normal(segment) = component else {
            continue;
        };
        joined = joined.join_relative(&segment.to_string_lossy()).ok()?;
    }
    Some(joined)
}

pub fn mount_for_uri_in(target: &RemoteUri, mounts: &[MountInfo]) -> Option<(MountInfo, PathBuf)> {
    mounts
        .iter()
        .filter_map(|mount| {
            let base = RemoteUri::parse(&mount.uri).ok()?;
            if base.scheme() != target.scheme()
                || base.username() != target.username()
                || base.host() != target.host()
                || base.effective_port() != target.effective_port()
            {
                return None;
            }
            let suffix = relative_uri_suffix(base.path(), target.path())?;
            let mut full = PathBuf::from(&mount.mount_path);
            for segment in suffix.split('/').filter(|part| !part.is_empty()) {
                full.push(segment);
            }
            Some((base.path().len(), mount.clone(), full))
        })
        .max_by_key(|(len, _, _)| *len)
        .map(|(_, mount, full)| (mount, full))
}

fn relative_uri_suffix<'a>(base_path: &str, target_path: &'a str) -> Option<&'a str> {
    if base_path == target_path {
        return Some("");
    }
    if base_path == "/" {
        return target_path.strip_prefix('/');
    }
    target_path.strip_prefix(base_path)?.strip_prefix('/')
}

pub fn friendly_crumbs_in(
    path: &Path,
    mounts: &[MountInfo],
) -> Option<Vec<(Option<String>, String, Location)>> {
    let normalized = normalize_lexical(path);
    let mount = mount_for_path_in(&normalized, mounts)?;
    let root = normalize_lexical(Path::new(&mount.mount_path));
    let rel = normalized.strip_prefix(&root).ok()?;
    let icon = if mount.is_removable {
        "phone-symbolic"
    } else {
        "folder-remote-symbolic"
    };
    let mut crumbs = vec![(
        Some(icon.to_owned()),
        mount.display_name.clone(),
        Location::Path(root.clone()),
    )];
    let mut acc = root;
    for component in rel.components() {
        acc.push(component);
        crumbs.push((
            None,
            component.as_os_str().to_string_lossy().into_owned(),
            Location::Path(acc.clone()),
        ));
    }
    Some(crumbs)
}

fn discovered_icon_name(entry: &DiscoveredEntry) -> String {
    let base = entry
        .icon_name
        .strip_suffix("-symbolic")
        .unwrap_or(&entry.icon_name);
    let is_root = RemoteUri::parse(&entry.uri).is_ok_and(|uri| uri.path() == "/");
    if base.is_empty() || (is_root && base == "folder-remote") {
        "network-server".to_owned()
    } else {
        base.to_owned()
    }
}

pub fn discovered_file_entries(entries: &[DiscoveredEntry]) -> Vec<crate::entry::FileEntry> {
    entries
        .iter()
        .filter(|entry| !entry.is_removable)
        .filter_map(|entry| {
            let tag = network_protocol_tag(&entry.protocol_tag)?;
            let icon = discovered_icon_name(entry);
            Some(crate::entry::FileEntry {
                path: PathBuf::from(format!("/network/{}", entry.id)),
                name: entry.display_name.clone(),
                display_name: entry.display_name.clone(),
                is_dir: true,
                mime_type: meridian_desktop::mime::FOLDER.to_owned(),
                icon_name: icon,
                target_uri: Some(entry.uri.clone()),
                protocol_tag: Some(tag.to_owned()),
                ..Default::default()
            })
        })
        .collect()
}

pub fn export_file_entries(exports: &[ExportEntry]) -> Vec<crate::entry::FileEntry> {
    exports
        .iter()
        .map(|export| crate::entry::FileEntry {
            path: PathBuf::from(format!("/network-export/{}", export.uri)),
            name: export.name.clone(),
            display_name: export.name.clone(),
            is_dir: true,
            mime_type: meridian_desktop::mime::FOLDER.to_owned(),
            icon_name: "folder-remote".to_owned(),
            target_uri: Some(export.uri.clone()),
            ..Default::default()
        })
        .collect()
}
