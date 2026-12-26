use super::*;

#[test]
fn a_tag_another_program_wrote_is_read_without_control_characters() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note");
    std::fs::write(&file, b"").unwrap();
    rustix::fs::setxattr(
        &file,
        XATTR_NAME,
        b"Red\tfile:///etc\nBlue, Green",
        rustix::fs::XattrFlags::empty(),
    )
    .unwrap();
    assert_eq!(read_xattr(&file), ["Redfile:///etcBlue", "Green"]);
}

#[test]
fn a_file_carries_one_offered_tag_at_a_time_beside_another_program_s() {
    let offered = ["Red".to_owned(), "Blue".to_owned()];
    let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert_eq!(
        applied(names(&["Red", "draft"]), "Blue", true, &offered),
        names(&["draft", "Blue"])
    );
    assert_eq!(
        applied(names(&["Blue"]), "Blue", true, &offered),
        names(&["Blue"])
    );
    assert_eq!(
        applied(names(&["Blue", "draft"]), "Blue", false, &offered),
        names(&["draft"])
    );
}

#[test]
fn save_index_replaces_tag_index_atomically_without_leaving_temp_files() {
    use std::fs::{self, File};
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    let target = index_path();
    let parent = target.parent().expect("tags parent").to_path_buf();
    let _ = fs::remove_dir_all(&parent);

    let initial = Lines::new(vec!["Red\tfile:///tmp/alpha".to_owned()]);
    save_index(&initial);

    let mut old_handle = File::open(&target).expect("open initial tags index");
    let old_ino = old_handle.metadata().expect("old metadata").ino();

    let updated = Lines::new(vec![
        "Red\tfile:///tmp/alpha".to_owned(),
        "Blue\tfile:///tmp/beta".to_owned(),
    ]);
    save_index(&updated);

    let new_ino = fs::metadata(&target).expect("new metadata").ino();
    assert_ne!(
        old_ino, new_ino,
        "atomic save_index must replace tags index via rename instead of in-place truncation"
    );

    let mut old_contents = String::new();
    old_handle
        .read_to_string(&mut old_contents)
        .expect("read previous inode");
    assert_eq!(old_contents, "Red\tfile:///tmp/alpha\n");

    assert_eq!(
        fs::read_to_string(&target).expect("read updated tags index"),
        "Red\tfile:///tmp/alpha\nBlue\tfile:///tmp/beta\n"
    );

    let entries: Vec<_> = fs::read_dir(&parent)
        .expect("read tags parent dir")
        .map(|entry| entry.expect("dir entry").file_name())
        .collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("tags")]);

    let _ = fs::remove_dir_all(&parent);
}
