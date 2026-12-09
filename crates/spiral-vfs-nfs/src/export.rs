use spiral_vfs_common::{ExportEntry, RemoteUri};
use spiral_vfs_fuse::validate_entry_name;
use tracing::debug;

pub fn decode_valid_name(raw: &[u8]) -> Option<String> {
    let Ok(name) = std::str::from_utf8(raw) else {
        debug!(len = raw.len(), "skipped non-UTF-8 NFS directory entry");
        return None;
    };
    if validate_entry_name(name).is_err() {
        return None;
    }
    Some(name.to_owned())
}

pub fn parse_export_path(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        validate_entry_name(segment).ok()?;
    }
    Some(normalize_export_path(path))
}

pub fn normalize_export_path(path: &str) -> String {
    let mut normalized = String::new();
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        normalized.push('/');
        normalized.push_str(segment);
    }
    if normalized.is_empty() {
        "/".to_owned()
    } else {
        normalized
    }
}

pub fn resolve_export_prefix(
    requested_path: &str,
    advertised_exports: &[&str],
) -> (String, Vec<String>) {
    let requested = normalize_export_path(requested_path);
    let matched = advertised_exports
        .iter()
        .filter_map(|candidate| parse_export_path(candidate))
        .filter(|candidate| is_path_prefix(candidate, &requested))
        .max_by_key(String::len);

    let Some(export_root) = matched else {
        return (requested, Vec::new());
    };
    let tail = relative_tail(&export_root, &requested);
    let subpath = tail
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect();
    (export_root, subpath)
}

pub fn build_export_entry(
    base_uri: &RemoteUri,
    raw_dir: &[u8],
    raw_groups: &[&[u8]],
) -> Option<ExportEntry> {
    let dir_text = std::str::from_utf8(raw_dir).ok()?;
    let normalized = parse_export_path(dir_text)?;
    let relative = normalized.trim_start_matches('/');
    let uri = base_uri.host_only_uri().join_relative(relative).ok()?;
    let groups: Vec<String> = raw_groups
        .iter()
        .map(|group| String::from_utf8_lossy(group).trim().to_owned())
        .filter(|group| !group.is_empty())
        .collect();
    Some(ExportEntry {
        name: normalized,
        uri: uri.as_str().to_owned(),
        comment: groups.join(", "),
    })
}

pub fn build_pseudoroot_export_entry(
    base_uri: &RemoteUri,
    raw_name: &[u8],
    is_dir: bool,
) -> Option<ExportEntry> {
    if !is_dir {
        return None;
    }
    let name = decode_valid_name(raw_name)?;
    let uri = base_uri.host_only_uri().join_relative(&name).ok()?;
    Some(ExportEntry {
        name: format!("/{name}"),
        uri: uri.as_str().to_owned(),
        comment: String::new(),
    })
}

pub fn sort_and_dedup_exports(entries: &mut Vec<ExportEntry>) {
    entries.sort_by(|left, right| left.uri.cmp(&right.uri));
    entries.dedup_by(|left, right| left.uri == right.uri);
}

fn is_path_prefix(prefix: &str, path: &str) -> bool {
    if prefix == "/" {
        return path.starts_with('/');
    }
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn relative_tail<'a>(prefix: &str, path: &'a str) -> &'a str {
    if prefix == "/" {
        path.trim_start_matches('/')
    } else {
        path.strip_prefix(prefix)
            .map_or("", |rest| rest.trim_start_matches('/'))
    }
}
