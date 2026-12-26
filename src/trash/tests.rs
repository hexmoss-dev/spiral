use super::*;

#[test]
fn parses_trashinfo_path_and_date() {
    let dir = tempfile::tempdir().unwrap();
    let info = dir.path().join("doc.txt.trashinfo");
    fs::write(
        &info,
        "[Trash Info]\nPath=/home/user/My%20Doc.txt\nDeletionDate=2026-10-15T14:30:00\n",
    )
    .unwrap();
    let (orig, deleted) = parse_trashinfo(&info, None);
    assert_eq!(orig, Some(PathBuf::from("/home/user/My Doc.txt")));
    assert!(deleted.is_some());
}

#[test]
fn deepest_mount_selects_most_specific_bind_mount() {
    let tops = vec![
        PathBuf::from("/mnt/data-0"),
        PathBuf::from("/mnt/data-0/sub"),
        PathBuf::from("/media/usb"),
    ];
    assert_eq!(
        deepest_mount(Path::new("/mnt/data-0/sub/dir/file.txt"), &tops),
        Some(Path::new("/mnt/data-0/sub"))
    );
    assert_eq!(
        deepest_mount(Path::new("/mnt/data-0/other.txt"), &tops),
        Some(Path::new("/mnt/data-0"))
    );
    assert_eq!(deepest_mount(Path::new("/mnt/data-0"), &tops), None);
    assert_eq!(deepest_mount(Path::new("/tmp/foo"), &tops), None);
}

#[test]
fn put_on_top_moves_file_and_writes_relative_trashinfo() {
    let top = tempfile::tempdir().unwrap();
    let sub = top.path().join("nested");
    fs::create_dir(&sub).unwrap();
    let src = sub.join("hello world.txt");
    fs::write(&src, "data").unwrap();
    let uid = rustix::process::getuid().as_raw();

    let trashed = put_on_top(&src, top.path(), uid).unwrap();
    assert!(!src.exists());
    assert!(trashed.exists());
    let info_path = top
        .path()
        .join(format!(".Trash-{uid}"))
        .join("info")
        .join("hello world.txt.trashinfo");
    let (orig, deleted) = parse_trashinfo(&info_path, Some(top.path()));
    assert_eq!(orig, Some(src));
    assert!(deleted.is_some());
}

#[test]
fn put_on_top_numbers_colliding_trashed_names() {
    let top = tempfile::tempdir().unwrap();
    let uid = rustix::process::getuid().as_raw();
    let src = top.path().join("dup.txt");
    fs::write(&src, "first").unwrap();
    let first = put_on_top(&src, top.path(), uid).unwrap();
    assert_eq!(first.file_name().unwrap(), "dup.txt");

    fs::write(&src, "second").unwrap();
    let second = put_on_top(&src, top.path(), uid).unwrap();
    assert_eq!(second.file_name().unwrap(), "dup.2.txt");
}

#[test]
fn absolute_keeping_name_rejects_root_without_file_name() {
    let err = absolute_keeping_name(Path::new("/")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn mount_trash_dir_rejects_symlink_at_trash_path() {
    let top = tempfile::tempdir().unwrap();
    let uid = rustix::process::getuid().as_raw();
    let outside = top.path().join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, top.path().join(format!(".Trash-{uid}"))).unwrap();

    let err = mount_trash_dir(top.path(), uid).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn parse_trashinfo_rejects_traversal_and_nul_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let traversal = dir.path().join("escape.trashinfo");
    fs::write(
        &traversal,
        "[Trash Info]\nPath=../../etc/passwd\nDeletionDate=2026-10-15T14:30:00\n",
    )
    .unwrap();
    assert_eq!(parse_trashinfo(&traversal, Some(dir.path())).0, None);

    let nul = dir.path().join("nul.trashinfo");
    fs::write(
        &nul,
        "[Trash Info]\nPath=/tmp/a%00b\nDeletionDate=2026-10-15T14:30:00\n",
    )
    .unwrap();
    assert_eq!(parse_trashinfo(&nul, None).0, None);
}

#[test]
fn restore_does_not_overwrite_dangling_symlink_at_original_path() {
    let dir = tempfile::tempdir().unwrap();
    let trashed_file = dir.path().join("trashed.txt");
    fs::write(&trashed_file, "restored").unwrap();
    let original = dir.path().join("target.txt");
    std::os::unix::fs::symlink(dir.path().join("missing"), &original).unwrap();

    let mut entry = entry::inspect_path(&trashed_file, false).unwrap();
    entry.trash_original = Some(original.clone());
    let landed = restore(&entry).unwrap();
    assert_ne!(landed, original);
    assert!(
        fs::symlink_metadata(&original)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(&landed).unwrap(), "restored");
}

#[test]
fn parse_trashinfo_resolves_relative_home_path_against_home_dir() {
    let dir = tempfile::tempdir().unwrap();
    let info = dir.path().join("relative.trashinfo");
    fs::write(
        &info,
        "[Trash Info]\nPath=Documents/report%201.txt\nDeletionDate=2026-10-15T14:30:00\n",
    )
    .unwrap();
    let (orig, _) = parse_trashinfo(&info, None);
    assert_eq!(
        orig,
        Some(meridian_dirs::home().join("Documents/report 1.txt"))
    );
}

#[test]
fn parse_trashinfo_rejects_oversized_file() {
    let dir = tempfile::tempdir().unwrap();
    let info = dir.path().join("huge.txt.trashinfo");
    let mut content =
        String::from("[Trash Info]\nPath=/home/user/huge.txt\nDeletionDate=2026-10-15T14:30:00\n#");
    content.push_str(&"a".repeat(128 * 1024));
    fs::write(&info, content).unwrap();
    assert_eq!(parse_trashinfo(&info, None), (None, None));
}
