use super::*;

#[test]
fn only_7_zip_is_told_a_password_away_from_its_arguments() {
    assert!(!takes_password_in_arguments(Tool::SevenZip));
    for tool in [Tool::Bsdtar, Tool::Unzip, Tool::Unrar, Tool::Unar] {
        assert!(takes_password_in_arguments(tool), "{tool:?}");
    }
}

#[test]
fn archives_are_told_by_their_types() {
    assert!(is_archive("application/zip"));
    assert!(is_archive("application/x-compressed-tar"));
    assert!(!is_archive("text/plain"));
    assert!(!is_archive("inode/directory"));
    assert_eq!(stem("a.tar.gz"), "a");
    assert_eq!(stem("b.zip"), "b");
}

#[test]
fn what_tar_says_and_is_told() {
    assert_eq!(checkpoint("/usr/bin/tar: #300"), Some(300));
    assert_eq!(checkpoint("tar: a #1: Cannot open"), None);
    assert_eq!(in_tar(0), 512);
    assert_eq!(in_tar(513), 512 + 1024);
    assert_eq!(
        tar_filter("application/x-xz-compressed-tar"),
        Some(&["-J"][..])
    );
    assert_eq!(tar_filter("application/x-tar"), Some(&[][..]));
    assert_eq!(tar_filter("application/zip"), None);
}

#[test]
fn a_tools_lines_end_at_returns_and_backspaces() {
    let lines = read_lines(std::io::Cursor::new(
        b"10%\x08\x08\x0820%\rdone\nlast".to_vec(),
    ));
    let got: Vec<String> = lines.iter().collect();
    assert_eq!(got, ["10%", "20%", "done", "last"]);
}

#[test]
fn error_tail_keeps_newest_lines_in_order_and_skips_noise() {
    let mut tail = VecDeque::with_capacity(ERROR_TAIL_LIMIT);
    for index in 0..(ERROR_TAIL_LIMIT + 5) {
        push_error_tail(&mut tail, format!("line {index}"));
    }
    assert_eq!(tail.len(), ERROR_TAIL_LIMIT);
    let expected: Vec<String> = (5..(ERROR_TAIL_LIMIT + 5))
        .map(|index| format!("line {index}"))
        .collect();
    let actual: Vec<String> = tail.iter().cloned().collect();
    assert_eq!(actual, expected);
    assert_eq!(last_error_line(&tail), Some("line 24"));

    push_error_tail(&mut tail, "Scanning the drive for archives:".to_owned());
    push_error_tail(&mut tail, "12345".to_owned());
    assert_eq!(last_error_line(&tail), Some("line 24"));

    let mut noise_only = VecDeque::new();
    push_error_tail(&mut noise_only, "Scanning".to_owned());
    push_error_tail(&mut noise_only, "42".to_owned());
    assert_eq!(last_error_line(&noise_only), None);
}

#[test]
fn work_dirs_are_distinct_and_percent_rejects_out_of_range_values() {
    let dir = tempfile::tempdir().unwrap();
    let a = WorkDir::create(dir.path(), COMPRESS_WORK).unwrap();
    let b = WorkDir::create(dir.path(), COMPRESS_WORK).unwrap();
    assert_ne!(a.0, b.0);
    assert!(a.0.is_dir() && b.0.is_dir());
    assert_eq!(percent("42%"), Some(42.0));
    assert_eq!(percent("-5%"), None);
    assert_eq!(percent("150%"), None);
    assert_eq!(percent("NaN%"), None);
}

#[test]
fn wants_password_ignores_filenames_and_catches_real_prompts() {
    for benign in [
        "  inflating: /tmp/out/passwords.txt",
        " extracting: encrypted_notes.md",
        "   creating: passphrase_backup/",
        "    storing: my_password_list.csv",
        "    testing: encrypted.dat  OK",
    ] {
        assert!(
            !wants_password(benign),
            "progress line must not trigger password prompt: {benign:?}"
        );
    }
    for prompt in [
        "skipping: secret.txt  incorrect password",
        "ERROR: Wrong password : secret.txt",
        "Enter password (will not be echoed):",
        "bsdtar: Passphrase required for this entry",
        "The specified password is incorrect.",
        "This archive requires a password to unpack.",
        "Can not open encrypted archive. Wrong password?",
    ] {
        assert!(
            wants_password(prompt),
            "password error must trigger prompt: {prompt:?}"
        );
    }
}

#[test]
fn compress_preserves_duplicate_basenames_from_different_folders() {
    use crate::ops::job::{JobKind, JobStatus};
    use crate::ops::manager::JobManager;
    use crate::ops::walk::JobEvent;

    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    let out = dir.path().join("out");
    let extracted = dir.path().join("extracted");
    fs::create_dir_all(&a).unwrap();
    fs::create_dir_all(&b).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::create_dir_all(&extracted).unwrap();
    let file_a = a.join("report.txt");
    let file_b = b.join("report.txt");
    fs::write(&file_a, "from-a").unwrap();
    fs::write(&file_b, "from-b").unwrap();

    assert_eq!(
        archive_entry_paths(&[file_a.clone(), file_b.clone()]),
        vec![
            (file_a.clone(), PathBuf::from("a/report.txt")),
            (file_b.clone(), PathBuf::from("b/report.txt")),
        ]
    );
    if !crate::sandbox::available() {
        return;
    }

    let mut mgr = JobManager::new();
    let rx = mgr.receiver();
    let id = mgr.start(JobKind::Compress {
        files: vec![file_a, file_b],
        dest: out,
        file_name: "dups.tar.gz".into(),
        password: None,
    });
    let archive = loop {
        match rx.recv_blocking().unwrap() {
            JobEvent::Progress(s) => mgr.on_progress(s),
            JobEvent::Asked(q) => panic!("unexpected prompt: {q:?}"),
            JobEvent::Finished {
                snapshot,
                failure,
                outcome,
            } if snapshot.id == id => {
                let ended = mgr.on_finished(snapshot, failure, outcome).unwrap();
                assert_eq!(ended.status, JobStatus::Done, "{:?}", ended.failure);
                break ended.outcome.created[0].clone();
            }
            JobEvent::Finished { .. } => {}
        }
    };

    let id2 = mgr.start(JobKind::Extract {
        archives: vec![archive],
        dest: extracted,
    });
    let landed = loop {
        match rx.recv_blocking().unwrap() {
            JobEvent::Progress(s) => mgr.on_progress(s),
            JobEvent::Asked(q) => panic!("unexpected prompt: {q:?}"),
            JobEvent::Finished {
                snapshot,
                failure,
                outcome,
            } if snapshot.id == id2 => {
                let ended = mgr.on_finished(snapshot, failure, outcome).unwrap();
                assert_eq!(ended.status, JobStatus::Done, "{:?}", ended.failure);
                break ended.outcome.created[0].clone();
            }
            JobEvent::Finished { .. } => {}
        }
    };
    assert_eq!(
        fs::read_to_string(landed.join("a/report.txt")).unwrap(),
        "from-a"
    );
    assert_eq!(
        fs::read_to_string(landed.join("b/report.txt")).unwrap(),
        "from-b"
    );
}

#[test]
fn read_lines_bounds_overlong_lines_and_keeps_following_lines() {
    let mut payload = vec![b'x'; 256 * 1024];
    payload.extend_from_slice(b"\n50%\n");
    let rx = read_lines(std::io::Cursor::new(payload));
    let lines: Vec<String> = rx.into_iter().collect();
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].len() <= 16 * 1024,
        "overlong line must be capped, got {} bytes",
        lines[0].len()
    );
    assert_eq!(lines[1], "50%");
}

#[test]
fn work_dir_cleanup_removes_readonly_nested_directories() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let work = WorkDir::create(dir.path(), EXTRACT_WORK).unwrap();
    let work_path = work.0.clone();
    let nested = work_path.join("ro-dir");
    fs::create_dir(&nested).unwrap();
    fs::write(nested.join("inner.txt"), "data").unwrap();
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o555)).unwrap();

    drop(work);
    let gone = !work_path.exists();
    if !gone {
        let _ = fs::set_permissions(&nested, fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&work_path);
    }
    assert!(
        gone,
        "WorkDir::drop must remove read-only extracted subdirectories"
    );
}

#[test]
fn place_does_not_follow_single_symlink_extension_check() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    let dest = dir.path().join("dest");
    let outside = dir.path().join("outside.txt");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&dest).unwrap();
    fs::write(&outside, "target").unwrap();

    // Existing entry at dest/link.bak forces unique_name to use base/ext split.
    // A symlink is not a regular file, so place must not follow it with Path::is_file().
    fs::write(dest.join("link.bak"), "taken").unwrap();
    std::os::unix::fs::symlink(&outside, work.join("link.bak")).unwrap();

    let placed = place(&work, &dest, "arc.tar").unwrap();
    assert_eq!(
        placed.file_name().unwrap().to_string_lossy(),
        "link.bak (2)",
        "symlink must not be treated as a regular file by following its target"
    );
}
