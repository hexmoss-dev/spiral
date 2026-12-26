use std::os::unix::fs::MetadataExt as _;

use super::{Displays, Place};

#[test]
fn save_does_not_clobber_predictable_tmp_file_and_replaces_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop-displays");
    let predictable_tmp = path.with_extension("tmp");
    std::fs::write(&predictable_tmp, "keep-me").unwrap();

    let mut displays = Displays::open(&path);
    displays.set_home(Place::File("notes.txt".to_owned()), "DP-1".to_owned());
    displays.save();
    let inode_after_first = std::fs::metadata(&path).unwrap().ino();

    displays.set_home(Place::File("photo.png".to_owned()), "HDMI-A-1".to_owned());
    displays.save();
    let inode_after_second = std::fs::metadata(&path).unwrap().ino();

    assert_ne!(
        inode_after_first, inode_after_second,
        "saving desktop displays must atomically replace the target inode"
    );
    assert_eq!(
        std::fs::read_to_string(&predictable_tmp).ok().as_deref(),
        Some("keep-me"),
        "Displays::save must not use or clobber a predictable .tmp sibling"
    );
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        entries.len(),
        2,
        "no temporary files may remain: {entries:?}"
    );
}
