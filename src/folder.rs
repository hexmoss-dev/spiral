//! Folder and virtual location listing, sorting, filtering, and smart view guessing.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::enums::{SortKey, ViewMode};
use crate::file_utils::{self, FileEntry};
use crate::location::Location;

#[derive(Debug, Clone)]
pub struct Listing {
    pub location: Location,
    pub entries: Vec<FileEntry>,
    pub error: Option<String>,
}

/// Load entries for any [`Location`], applying hidden filter and sorting.
pub fn load(
    location: &Location,
    show_hidden: bool,
    sort_key: SortKey,
    sort_reversed: bool,
) -> Listing {
    let read_tags = crate::prefs::use_tags();
    let count_items = crate::prefs::counts_for(location);

    let (mut entries, error) = match location {
        Location::Path(dir) => load_directory(dir, show_hidden, read_tags, count_items),
        Location::Trash => (crate::trash::list(), None),
        Location::Recent => {
            let list = crate::recent::list()
                .into_iter()
                .filter_map(|item| file_utils::inspect_path(&item.path, read_tags))
                .collect();
            (list, None)
        }
        Location::Favorites => {
            let list = crate::starred::paths()
                .into_iter()
                .filter_map(|p| file_utils::inspect_path(&p, read_tags))
                .collect();
            (list, None)
        }
        Location::Tag(tag) => {
            let list = crate::tags::files_with_tag(tag)
                .into_iter()
                .filter_map(|p| file_utils::inspect_path(&p, read_tags))
                .collect();
            (list, None)
        }
        Location::Network => (
            crate::vfs::discovered_file_entries(&crate::vfs::cached_discovered()),
            None,
        ),
        Location::Computer | Location::RemoteHost(_) | Location::Remote(_) => (Vec::new(), None),
    };

    let folders_first = crate::prefs::folders_first();
    file_utils::sort_entries(&mut entries, sort_key, sort_reversed, folders_first);

    Listing {
        location: location.clone(),
        entries,
        error,
    }
}

fn load_directory(
    dir: &Path,
    show_hidden: bool,
    read_tags: bool,
    count_items: bool,
) -> (Vec<FileEntry>, Option<String>) {
    let mut entries = Vec::new();
    let error = read_directory(
        dir,
        show_hidden,
        read_tags,
        count_items,
        &AtomicBool::new(false),
        |batch| entries.extend(batch),
    );
    (entries, error)
}

/// How many entries of a folder are read between hands-over.
const BATCH: usize = 64;

/// Reads `dir`, handing what it holds to `found` in batches as it comes,
/// until all is read or `cancel` is set; why it could not be opened.
pub fn read_directory(
    dir: &Path,
    show_hidden: bool,
    read_tags: bool,
    count_items: bool,
    cancel: &AtomicBool,
    mut found: impl FnMut(Vec<FileEntry>),
) -> Option<String> {
    let read = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => return Some(crate::ops::walk::describe(&e)),
    };
    let dir_xattrs = crate::disks::supports_xattrs(dir);
    let read_tags = read_tags && dir_xattrs;
    let parent_writable = rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_ok();
    let mime_db = file_utils::mime_db();
    let mut read = read.flatten().peekable();
    while read.peek().is_some() && !cancel.load(Ordering::Relaxed) {
        let batch: Vec<FileEntry> = (read.by_ref().take(BATCH))
            .filter_map(|item| {
                entry_of(
                    &item,
                    show_hidden,
                    read_tags,
                    dir_xattrs,
                    count_items,
                    parent_writable,
                    &mime_db,
                )
            })
            .collect();
        if !batch.is_empty() {
            found(batch);
        }
    }
    None
}

fn entry_of(
    item: &fs::DirEntry,
    show_hidden: bool,
    read_tags: bool,
    dir_xattrs: bool,
    count_items: bool,
    parent_writable: bool,
    mime_db: &meridian_desktop::mime::Database,
) -> Option<FileEntry> {
    let raw_name = item.file_name();
    let name = raw_name.to_string_lossy();
    if crate::ops::archive::is_work_folder_name(&name) || (!show_hidden && name.starts_with('.')) {
        return None;
    }
    let path = item.path();
    let mut entry = file_utils::inspect_dir_entry_prechecked(
        &path,
        parent_writable,
        read_tags,
        Some(dir_xattrs),
        mime_db,
        None,
        None,
    )?;
    if count_items
        && entry.is_dir
        && let Ok(sub) = fs::read_dir(&path)
    {
        let count = sub
            .flatten()
            .filter(|e| show_hidden || e.file_name().as_encoded_bytes().first() != Some(&b'.'))
            .count();
        entry.item_count = Some(count);
    }
    Some(entry)
}

/// Suggest grid view when a folder holds mostly images or videos.
pub fn guessed_view(entries: &[FileEntry], fallback: ViewMode) -> ViewMode {
    if !crate::prefs::guess_view() || entries.is_empty() {
        return fallback;
    }
    let files: Vec<&FileEntry> = entries.iter().filter(|e| !e.is_dir).collect();
    if files.len() < 3 {
        return fallback;
    }
    let visual = files
        .iter()
        .filter(|e| e.mime_type.starts_with("image/") || e.mime_type.starts_with("video/"))
        .count();
    if visual * 2 >= files.len() {
        ViewMode::Grid
    } else {
        fallback
    }
}
