use std::os::unix::fs::PermissionsExt;

use super::*;

#[test]
fn writes_reads_lists_and_removes_mount_record() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join(".state");
    let uri = RemoteUri::parse("smb://nas.local/media").expect("uri");
    let record = MountRecord {
        id: uri.mount_id(),
        pid: 4242,
        start_ticks: 987_654,
        uri,
        mount_path: PathBuf::from("/run/user/1000/spiral-vfs/smb-nas-local-media-1234"),
        control_socket: PathBuf::from("/run/user/1000/spiral-vfs/.state/ctl.sock"),
    };
    let path = write_mount_record(&state, &record).expect("write record");
    assert_eq!(
        fs::metadata(&state).expect("dir meta").permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&path).expect("file meta").permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(read_mount_record(&path).expect("read record"), record);
    assert_eq!(
        list_mount_records(&state).expect("list"),
        vec![record.clone()]
    );
    remove_mount_record(&state, &record.id).expect("remove");
    assert_eq!(
        list_mount_records(&state).expect("list after remove"),
        Vec::new()
    );
}

#[test]
fn rejects_traversal_in_record_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(matches!(
        remove_mount_record(dir.path(), "../escape"),
        Err(StateError::InvalidId(_))
    ));
}

#[test]
fn parses_proc_stat_with_spaces_and_parens_in_comm() {
    let fake = "1234 (spiral (worker) 1) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 556677 99";
    assert_eq!(parse_proc_stat_start_ticks(fake), Some(556_677));
    assert!(process_start_ticks(std::process::id()).is_ok());
}

#[test]
fn read_mount_record_rejects_oversized_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state = dir.path().join(".state");
    let uri = RemoteUri::parse("smb://nas.local/media").expect("uri");
    let record = MountRecord {
        id: uri.mount_id(),
        pid: 4242,
        start_ticks: 987_654,
        uri,
        mount_path: PathBuf::from("/run/user/1000/spiral-vfs/smb-nas-local-media-1234"),
        control_socket: PathBuf::from("/run/user/1000/spiral-vfs/.state/ctl.sock"),
    };
    let path = write_mount_record(&state, &record).expect("write record");
    let mut oversized = fs::read_to_string(&path).expect("read record");
    oversized.push_str("\n# ");
    oversized.push_str(&"x".repeat(128 * 1024));
    fs::write(&path, oversized).expect("write oversized record");
    assert!(matches!(
        read_mount_record(&path),
        Err(StateError::Io { .. })
    ));
}
