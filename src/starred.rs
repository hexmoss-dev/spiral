//! Starred files: one URI per line under the user data dir, kept in [`Lines`].

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use meridian_desktop::exec::{path_of_uri, uri_of_path};

use crate::lines::Lines;

/// Holds ~100k starred file URI lines while bounding corrupted files.
const MAX_STARRED_BYTES: u64 = 16 * 1024 * 1024;

#[cfg(not(test))]
fn path() -> PathBuf {
    meridian_dirs::data_home().join("spiral").join("starred")
}

#[cfg(test)]
fn path() -> PathBuf {
    std::env::temp_dir()
        .join(format!("spiral-test-starred-{}", std::process::id()))
        .join("starred")
}

static LIST: OnceLock<Lines> = OnceLock::new();
static TRASHED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn list() -> &'static Lines {
    LIST.get_or_init(|| {
        let text = spiral_vfs_common::read_to_string_bounded(&path(), MAX_STARRED_BYTES)
            .unwrap_or_default();
        Lines::new(
            text.lines()
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect(),
        )
    })
}

pub fn paths() -> Vec<PathBuf> {
    list()
        .to_vec()
        .iter()
        .filter_map(|u| path_of_uri(u))
        .collect()
}

pub fn is_empty() -> bool {
    list().is_empty()
}

pub fn is_starred_uri(uri: &str) -> bool {
    list().contains(uri)
}

pub fn is_starred(file: &Path) -> bool {
    is_starred_uri(&uri_of_path(file))
}

/// Returns `(any_starred, any_unstarred)` for `paths` using a single snapshot
/// lock and early exit once both states are observed.
pub fn selection_flags(paths: &[PathBuf]) -> (bool, bool) {
    if paths.is_empty() {
        return (false, false);
    }
    let entries = list().to_vec();
    if entries.is_empty() {
        return (false, true);
    }
    let starred: std::collections::HashSet<&str> = entries.iter().map(String::as_str).collect();
    let mut any_starred = false;
    let mut any_unstarred = false;
    for path in paths {
        if starred.contains(uri_of_path(path).as_str()) {
            any_starred = true;
        } else {
            any_unstarred = true;
        }
        if any_starred && any_unstarred {
            break;
        }
    }
    (any_starred, any_unstarred)
}

pub fn toggle(file: &Path) -> bool {
    let next = !is_starred(file);
    set_starred(file, next);
    next
}

pub fn set_starred(file: &Path, starred: bool) {
    let uri = uri_of_path(file);
    let entries = list();
    match (entries.position(&uri), starred) {
        (None, true) => entries.push(uri),
        (None, false) | (Some(_), true) => return,
        (Some(i), false) => entries.remove(i),
    }
    save(entries);
}

pub fn forget_all(file: &Path) -> Vec<String> {
    let uri = uri_of_path(file);
    let below = format!("{uri}/");
    let entries = list();
    let (gone, kept): (Vec<String>, Vec<String>) = entries
        .to_vec()
        .into_iter()
        .partition(|u| *u == uri || u.starts_with(&below));
    if !gone.is_empty() {
        entries.replace(kept);
        save(entries);
    }
    gone
}

pub fn trashed(file: &Path) {
    let gone = forget_all(file);
    TRASHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend(gone);
}

pub fn restored(original: &Path, at: &Path) {
    let (from, to) = (uri_of_path(original), uri_of_path(at));
    let below = format!("{from}/");
    let back: Vec<String> = {
        let mut trashed = TRASHED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (back, kept): (Vec<String>, Vec<String>) = std::mem::take(&mut *trashed)
            .into_iter()
            .partition(|u| *u == from || u.starts_with(&below));
        *trashed = kept;
        back
    };
    let entries = list();
    let lines: Vec<String> = back
        .iter()
        .map(|u| format!("{to}{}", &u[from.len()..]))
        .filter(|u| !entries.contains(u))
        .collect();
    if !lines.is_empty() {
        entries.extend(lines);
        save(entries);
    }
}

pub fn relocate(from: &Path, to: &Path) {
    let (from, to) = (uri_of_path(from), uri_of_path(to));
    let below = format!("{from}/");
    let entries = list();
    let lines = entries.to_vec();
    if !lines.iter().any(|u| *u == from || u.starts_with(&below)) {
        return;
    }
    let moved = lines
        .into_iter()
        .map(|u| match u.strip_prefix(&below) {
            _ if u == from => to.clone(),
            Some(rest) => format!("{to}/{rest}"),
            None => u,
        })
        .collect();
    entries.replace(moved);
    save(entries);
}

fn save(list: &Lines) {
    use std::fmt::Write;
    let mut text = String::new();
    for line in list.to_vec() {
        let _ = writeln!(text, "{line}");
    }
    let p = path();
    if let Err(e) = meridian_files::write_whole(
        &p,
        text.as_bytes(),
        meridian_files::WriteOptions::DEFAULT_SYNCED,
    ) {
        tracing::warn!("cannot save starred list: {e}");
    }
}

#[cfg(test)]
mod tests;
