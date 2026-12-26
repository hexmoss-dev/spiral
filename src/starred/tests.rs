use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use super::*;

struct StarredDirGuard(PathBuf);

impl StarredDirGuard {
    fn new() -> Self {
        let dir = path().parent().expect("starred parent").to_path_buf();
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for StarredDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn save_replaces_starred_atomically_without_leaving_temp_files() {
    let guard = StarredDirGuard::new();
    let initial = Lines::new(vec!["file:///tmp/alpha".to_owned()]);
    save(&initial);

    let starred_path = path();
    let mut old_handle = File::open(&starred_path).expect("open initial starred");
    let old_ino = old_handle.metadata().expect("old metadata").ino();

    let updated = Lines::new(vec![
        "file:///tmp/alpha".to_owned(),
        "file:///tmp/beta".to_owned(),
    ]);
    save(&updated);

    let new_ino = fs::metadata(&starred_path).expect("new metadata").ino();
    assert_ne!(
        old_ino, new_ino,
        "atomic save must replace starred via rename instead of in-place truncation"
    );

    let mut old_contents = String::new();
    old_handle
        .read_to_string(&mut old_contents)
        .expect("read previous inode");
    assert_eq!(old_contents, "file:///tmp/alpha\n");

    assert_eq!(
        fs::read_to_string(&starred_path).expect("read updated starred"),
        "file:///tmp/alpha\nfile:///tmp/beta\n"
    );

    let entries: Vec<_> = fs::read_dir(&guard.0)
        .expect("read starred parent dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("starred")]);
}
