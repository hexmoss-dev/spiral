//! The GTK bookmarks file (`~/.config/gtk-3.0/bookmarks`): `"uri [label]"` per line,
//! shared with other file managers and file dialogs.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use meridian_files::{WriteOptions, write_whole};

use crate::location::Location;

pub type Entry = (Location, Option<String>);

/// Ample for thousands of sidebar bookmark entries while bounding malformed files.
const MAX_BOOKMARKS_BYTES: u64 = 1024 * 1024;

#[cfg(not(test))]
pub fn path() -> PathBuf {
    meridian_dirs::config_home()
        .join("gtk-3.0")
        .join("bookmarks")
}

#[cfg(test)]
pub fn path() -> PathBuf {
    std::env::temp_dir()
        .join(format!(
            "spiral-test-bookmarks-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
        .join("bookmarks")
}

thread_local! {
    static CACHE: RefCell<Option<Vec<Entry>>> = const { RefCell::new(None) };
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Revision counter bumped whenever the bookmark list is modified.
pub fn generation() -> u64 {
    GENERATION.with(Cell::get)
}

pub fn load() -> Vec<Entry> {
    if let Some(entries) = CACHE.with(|c| c.borrow().clone()) {
        return entries;
    }
    let entries = read();
    CACHE.with(|c| c.replace(Some(entries.clone())));
    entries
}

fn read() -> Vec<Entry> {
    spiral_vfs_common::read_to_string_bounded(&path(), MAX_BOOKMARKS_BYTES)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            let (uri, label) = match line.split_once(' ') {
                Some((u, lab)) => (u, Some(lab.trim().to_owned()).filter(|s| !s.is_empty())),
                None => (line, None),
            };
            Some((Location::from_uri(uri)?, label))
        })
        .collect()
}

fn save(entries: &[Entry]) {
    let text: String = entries
        .iter()
        .map(|(loc, label)| match label {
            Some(l) => format!("{} {l}\n", loc.to_uri()),
            None => format!("{}\n", loc.to_uri()),
        })
        .collect();
    let p = path();
    if let Err(e) = write_whole(&p, text.as_bytes(), WriteOptions::DEFAULT_SYNCED) {
        tracing::warn!("cannot save bookmarks: {e}");
        return;
    }
    CACHE.with(|c| c.replace(Some(entries.to_vec())));
    GENERATION.with(|g| g.set(g.get().wrapping_add(1)));
}

fn canonical_bookmark(location: &Location) -> Location {
    match location {
        Location::Path(path) => crate::vfs::remote_uri_for_path(path)
            .map_or_else(|| location.clone(), Location::from_remote_uri),
        other => other.clone(),
    }
}

pub fn contains(location: &Location) -> bool {
    let target = canonical_bookmark(location);
    load()
        .iter()
        .any(|(loc, _)| canonical_bookmark(loc) == target)
}

pub fn add(location: &Location) {
    let target = canonical_bookmark(location);
    let mut entries = load();
    if entries
        .iter()
        .any(|(loc, _)| canonical_bookmark(loc) == target)
    {
        return;
    }
    entries.push((target, None));
    save(&entries);
}

pub fn remove(location: &Location) {
    let target = canonical_bookmark(location);
    let mut entries = load();
    entries.retain(|(loc, _)| canonical_bookmark(loc) != target);
    save(&entries);
}

/// Put the bookmark of `location` before or after `anchor`, or last without one.
pub fn move_to(location: &Location, anchor: Option<(&Location, bool)>) {
    if anchor.is_some_and(|(anchor, _)| anchor == location) {
        return;
    }
    let mut entries = load();
    let Some(from) = entries.iter().position(|(loc, _)| loc == location) else {
        return;
    };
    let entry = entries.remove(from);
    let to = anchor
        .and_then(|(anchor, after)| {
            entries
                .iter()
                .position(|(loc, _)| loc == anchor)
                .map(|at| at + usize::from(after))
        })
        .unwrap_or(entries.len());
    entries.insert(to, entry);
    save(&entries);
}

/// Show the bookmark as `label`, or by its folder's name for none.
pub fn set_label(location: &Location, label: Option<String>) {
    let mut entries = load();
    if let Some(entry) = entries.iter_mut().find(|(loc, _)| loc == location) {
        entry.1 = label;
        save(&entries);
    }
}

pub fn relocate(from: &Path, to: &Path) {
    let mut entries = load();
    let mut moved = false;
    for (loc, _) in &mut entries {
        if let Location::Path(p) = loc {
            if *p == from {
                *p = to.to_path_buf();
                moved = true;
            } else if let Ok(rest) = p.strip_prefix(from) {
                *p = to.join(rest);
                moved = true;
            }
        }
    }
    if moved {
        save(&entries);
    }
}

#[cfg(test)]
mod tests;
