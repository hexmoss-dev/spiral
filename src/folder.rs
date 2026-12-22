//! Folder and virtual location listing, sorting, filtering, and smart view guessing.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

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
        Location::Trash => {
            crate::thumbnails::warm_index();
            (crate::trash::list(), None)
        }
        Location::Recent => {
            crate::thumbnails::warm_index();
            let list = crate::recent::list()
                .into_iter()
                .filter_map(|item| file_utils::inspect_path(&item.path, read_tags))
                .collect();
            (list, None)
        }
        Location::Favorites => {
            crate::thumbnails::warm_index();
            let list = crate::starred::paths()
                .into_iter()
                .filter_map(|p| file_utils::inspect_path(&p, read_tags))
                .collect();
            (list, None)
        }
        Location::Tag(tag) => {
            crate::thumbnails::warm_index();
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

/// Maximum entries probed inline for already-cached freedesktop thumbnails per
/// directory read (covers several initial viewports without slowing down huge folders).
const INLINE_THUMBNAIL_CHECK_LIMIT: usize = 256;

/// Maximum wall-clock time spent preloading an initial local directory before
/// falling back to the streaming async reader.
pub(crate) const STARTUP_PRELOAD_BUDGET: Duration = Duration::from_millis(25);

/// Maximum entries preloaded synchronously before the initial frame; larger
/// folders hand off to the streaming async reader.
pub(crate) const STARTUP_PRELOAD_LIMIT: usize = 512;

/// Outcome of a bounded synchronous preload of a local directory.
pub(crate) enum PreloadOutcome {
    Complete(Vec<FileEntry>, Option<String>),
    TimedOut,
}

struct DirReadCtx {
    show_hidden: bool,
    read_tags: bool,
    dir_xattrs: bool,
    count_items: bool,
    parent_writable: bool,
    check_thumbnails: bool,
    mime_db: std::sync::Arc<meridian_desktop::mime::Database>,
    thumb_checks: usize,
}

impl DirReadCtx {
    fn new(dir: &Path, show_hidden: bool, read_tags: bool, count_items: bool) -> Self {
        let dir_xattrs = crate::disks::supports_xattrs(dir);
        let parent_writable = rustix::fs::access(dir, rustix::fs::Access::WRITE_OK).is_ok();
        let check_thumbnails = crate::prefs::thumbnails_for(&Location::Path(dir.to_path_buf()));
        Self {
            show_hidden,
            read_tags: read_tags && dir_xattrs,
            dir_xattrs,
            count_items,
            parent_writable,
            check_thumbnails,
            mime_db: file_utils::mime_db(),
            thumb_checks: 0,
        }
    }

    fn read_entry(&mut self, item: &fs::DirEntry) -> Option<FileEntry> {
        let mut entry = entry_of(
            item,
            self.show_hidden,
            self.read_tags,
            self.dir_xattrs,
            self.count_items,
            self.parent_writable,
            &self.mime_db,
        )?;
        if self.check_thumbnails
            && !entry.is_dir
            && !entry.is_broken_symlink
            && entry.thumbnail.is_none()
            && self.thumb_checks < INLINE_THUMBNAIL_CHECK_LIMIT
            && crate::thumbnails::can_thumbnail(&entry.mime_type)
        {
            self.thumb_checks += 1;
            entry.thumbnail = crate::thumbnails::cached_png_for_entry(&entry);
        }
        Some(entry)
    }
}

/// Attempts to preload a local directory synchronously within `budget` and
/// `limit` entries so initial startup populates the first frame before falling
/// back to the async reader.
pub(crate) fn preload_directory(
    dir: &Path,
    show_hidden: bool,
    read_tags: bool,
    count_items: bool,
    budget: Duration,
    limit: usize,
) -> PreloadOutcome {
    if budget.is_zero() || limit == 0 || !crate::disks::is_local_path(dir) {
        return PreloadOutcome::TimedOut;
    }
    let started = Instant::now();
    let read = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) => {
            return PreloadOutcome::Complete(Vec::new(), Some(crate::ops::walk::describe(&e)));
        }
    };
    let mut ctx = DirReadCtx::new(dir, show_hidden, read_tags, count_items);
    let mut entries = Vec::new();
    for item in read.flatten() {
        if entries.len() >= limit || started.elapsed() >= budget {
            return PreloadOutcome::TimedOut;
        }
        if let Some(entry) = ctx.read_entry(&item) {
            entries.push(entry);
        }
    }
    PreloadOutcome::Complete(entries, None)
}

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
    let mut ctx = DirReadCtx::new(dir, show_hidden, read_tags, count_items);
    let mut read = read.flatten().peekable();
    while read.peek().is_some() && !cancel.load(Ordering::Relaxed) {
        let batch: Vec<FileEntry> = (read.by_ref().take(BATCH))
            .filter_map(|item| ctx.read_entry(&item))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preload_directory_populates_inline_cached_thumbnails_and_respects_bounds() {
        struct RemoveOnDrop(std::path::PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("photo.png");
        let note = dir.path().join("note.txt");
        fs::write(&photo, b"img").unwrap();
        fs::write(&note, b"txt").unwrap();

        let inspected = file_utils::inspect_path(&photo, false).unwrap();
        let mtime = crate::thumbnails::mtime_of(&inspected);
        let uri = meridian_desktop::exec::uri_of_path(&photo);
        let cached_png = crate::thumbnails::cache_path(&uri);
        fs::create_dir_all(cached_png.parent().unwrap()).unwrap();
        let mut raw = Vec::new();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([0x11, 0x22, 0x33, 0xff]))
            .write_to(&mut std::io::Cursor::new(&mut raw), image::ImageFormat::Png)
            .unwrap();
        // Stamp via the public thumbnail path helper using the existing PNG writer.
        fs::write(&cached_png, raw).unwrap();
        let _cleanup = RemoveOnDrop(cached_png.clone());

        assert!(matches!(
            preload_directory(dir.path(), false, false, false, Duration::ZERO, 64),
            PreloadOutcome::TimedOut
        ));
        assert!(matches!(
            preload_directory(dir.path(), false, false, false, Duration::from_secs(1), 1),
            PreloadOutcome::TimedOut
        ));

        let PreloadOutcome::Complete(entries, err) =
            preload_directory(dir.path(), false, false, false, Duration::from_secs(1), 64)
        else {
            panic!("expected local directory preload to complete within bounds");
        };
        assert!(err.is_none());
        assert_eq!(entries.len(), 2);
        // Unstamped PNG must not be accepted as a valid cached thumbnail.
        let photo_entry = entries.iter().find(|e| e.path == photo).unwrap();
        assert!(photo_entry.thumbnail.is_none());

        // Write a properly stamped freedesktop thumbnail and verify inline hit.
        assert!(crate::thumbnails::stamp_for_test(&cached_png, &uri, mtime));
        let PreloadOutcome::Complete(entries, err) =
            preload_directory(dir.path(), false, false, false, Duration::from_secs(1), 64)
        else {
            panic!("expected preloaded entries with cached thumbnail");
        };
        assert!(err.is_none());
        let photo_entry = entries.iter().find(|e| e.path == photo).unwrap();
        assert_eq!(photo_entry.thumbnail.as_deref(), Some(cached_png.as_path()));
    }
}
