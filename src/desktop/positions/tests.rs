use std::collections::HashMap;
use std::os::unix::fs::MetadataExt as _;

use super::{Place, Point, Positions};

#[test]
fn save_does_not_clobber_predictable_tmp_file_and_replaces_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop-positions");
    let predictable_tmp = path.with_extension("tmp");
    std::fs::write(&predictable_tmp, "keep-me").unwrap();

    let mut positions = Positions::open(&path);
    let mut places = HashMap::new();
    places.insert(Place::File("notes.txt".to_owned()), Point::new(10.0, 20.0));
    positions.keep("DP-1", Point::new(1920.0, 1080.0), &places);
    positions.save();
    let inode_after_first = std::fs::metadata(&path).unwrap().ino();

    places.insert(Place::File("photo.png".to_owned()), Point::new(30.0, 40.0));
    positions.keep("DP-1", Point::new(1920.0, 1080.0), &places);
    positions.save();
    let inode_after_second = std::fs::metadata(&path).unwrap().ino();

    assert_ne!(
        inode_after_first, inode_after_second,
        "saving desktop positions must atomically replace the target inode"
    );
    assert_eq!(
        std::fs::read_to_string(&predictable_tmp).ok().as_deref(),
        Some("keep-me"),
        "Positions::save must not use or clobber a predictable .tmp sibling"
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
