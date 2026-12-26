use std::fs::{self, File, Permissions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;

use super::*;

struct BookmarksDirGuard(PathBuf);

impl BookmarksDirGuard {
    fn new() -> Self {
        let dir = path().parent().expect("bookmarks parent").to_path_buf();
        let _ = fs::set_permissions(&dir, Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&dir);
        CACHE.with(|c| c.replace(None));
        GENERATION.with(|g| g.set(0));
        Self(dir)
    }
}

impl Drop for BookmarksDirGuard {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, Permissions::from_mode(0o700));
        let target = self.0.join("bookmarks");
        let _ = fs::set_permissions(&target, Permissions::from_mode(0o600));
        let _ = fs::remove_dir_all(&self.0);
        CACHE.with(|c| c.replace(None));
        GENERATION.with(|g| g.set(0));
    }
}

#[test]
fn save_replaces_bookmarks_atomically_without_leaving_temp_files() {
    let guard = BookmarksDirGuard::new();
    let alpha = Location::Path(PathBuf::from("/tmp/spiral-bookmark-alpha"));
    let beta = Location::Path(PathBuf::from("/tmp/spiral-bookmark-beta"));

    add(&alpha);
    let bookmarks_path = path();
    let mut old_handle = File::open(&bookmarks_path).expect("open initial bookmarks");
    let old_ino = old_handle.metadata().expect("old metadata").ino();

    add(&beta);
    let new_ino = fs::metadata(&bookmarks_path).expect("new metadata").ino();
    assert_ne!(
        old_ino, new_ino,
        "atomic save must replace bookmarks via rename instead of in-place truncation"
    );

    let mut old_contents = String::new();
    old_handle
        .read_to_string(&mut old_contents)
        .expect("read previous inode");
    assert_eq!(old_contents, format!("{}\n", alpha.to_uri()));

    let updated = fs::read_to_string(&bookmarks_path).expect("read updated bookmarks");
    assert_eq!(updated, format!("{}\n{}\n", alpha.to_uri(), beta.to_uri()));

    let entries: Vec<_> = fs::read_dir(&guard.0)
        .expect("read bookmarks parent dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("bookmarks")]);
}

#[test]
fn save_failure_preserves_existing_file_cache_and_generation() {
    let guard = BookmarksDirGuard::new();
    let alpha = Location::Path(PathBuf::from("/tmp/spiral-bookmark-keep"));
    let beta = Location::Path(PathBuf::from("/tmp/spiral-bookmark-fail"));

    add(&alpha);
    let bookmarks_path = path();
    let before_gen = generation();
    let before_disk = fs::read_to_string(&bookmarks_path).expect("initial bookmarks on disk");

    fs::set_permissions(&bookmarks_path, Permissions::from_mode(0o400)).expect("readonly file");
    fs::set_permissions(&guard.0, Permissions::from_mode(0o500)).expect("readonly dir");

    add(&beta);

    assert_eq!(
        generation(),
        before_gen,
        "generation must not advance when bookmark save fails"
    );
    assert_eq!(
        load(),
        vec![(alpha, None)],
        "in-memory cache must remain unchanged when bookmark save fails"
    );
    assert_eq!(
        fs::read_to_string(&bookmarks_path).expect("bookmarks on disk after failed save"),
        before_disk
    );
}
