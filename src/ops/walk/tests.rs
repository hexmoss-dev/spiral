use super::*;

/// What keeps a walk from being led elsewhere: a folder put in place of by a link is
/// not opened, and removing it removes the link.
#[test]
fn a_link_in_place_of_a_folder_is_not_walked_into_and_is_removed_itself() {
    let s = tempfile::tempdir().unwrap();
    let target = s.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("kept"), "kept").unwrap();
    std::os::unix::fs::symlink(&target, s.path().join("link")).unwrap();
    fs::create_dir(s.path().join("folder")).unwrap();
    let (parent, _) = opened_parent(&s.path().join("link")).unwrap();
    assert!(opened_folder(parent.as_fd(), OsStr::new("link")).is_none());
    let folder = opened_folder(parent.as_fd(), OsStr::new("folder")).unwrap();
    assert_eq!(names_in(&folder), Vec::<OsString>::new());
    remove_at(parent.as_fd(), OsStr::new("link")).unwrap();
    remove_at(parent.as_fd(), OsStr::new("folder")).unwrap();
    assert!(target.join("kept").exists());
    assert!(!s.path().join("folder").exists());
}

#[test]
fn copying_a_tree_preserves_symlinks_without_following_targets() {
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret.txt"), "secret").unwrap();

    let src = root.path().join("src");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("plain.txt"), "hello").unwrap();
    std::os::unix::fs::symlink(&outside, src.join("dir_link")).unwrap();
    std::os::unix::fs::symlink(outside.join("secret.txt"), src.join("file_link")).unwrap();

    let dest_parent = root.path().join("dest");
    fs::create_dir(&dest_parent).unwrap();

    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(1),
        String::new(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    let copied = run
        .transfer_one(&src, &dest_parent, "src", false)
        .ok()
        .flatten()
        .unwrap()
        .path;

    assert_eq!(
        fs::read_to_string(copied.join("plain.txt")).unwrap(),
        "hello"
    );
    assert!(
        fs::symlink_metadata(copied.join("dir_link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_link(copied.join("dir_link")).unwrap(), outside);
    assert!(
        fs::symlink_metadata(copied.join("file_link"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_link(copied.join("file_link")).unwrap(),
        outside.join("secret.txt")
    );
}

#[test]
fn copy_file_at_refuses_to_follow_a_symlink() {
    let root = tempfile::tempdir().unwrap();
    let secret = root.path().join("secret.txt");
    fs::write(&secret, "secret").unwrap();
    let link = root.path().join("link.txt");
    std::os::unix::fs::symlink(&secret, &link).unwrap();

    let dest_dir = root.path().join("dest");
    fs::create_dir(&dest_dir).unwrap();

    let (src_parent, src_name) = opened_parent(&link).unwrap();
    let dest_fd = rustix::fs::open(
        &dest_dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap();
    let stat =
        rustix::fs::statat(src_parent.as_fd(), &src_name, AtFlags::SYMLINK_NOFOLLOW).unwrap();
    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(2),
        String::new(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    let err = run
        .copy_file_at(
            src_parent.as_fd(),
            &src_name,
            dest_fd.as_fd(),
            OsStr::new("out.txt"),
            &stat,
            ReplaceTarget::Fresh,
            0,
            false,
            false,
        )
        .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
    assert!(!dest_dir.join("out.txt").exists());
}

#[test]
fn overwriting_a_directory_with_a_file_replaces_it_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("note.txt");
    fs::write(&src, "replacement").unwrap();

    let dest_dir = root.path().join("dest");
    let existing_dir = dest_dir.join("note.txt");
    fs::create_dir_all(existing_dir.join("nested")).unwrap();
    fs::write(existing_dir.join("nested").join("old.txt"), "old").unwrap();

    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(3),
        String::new(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    run.apply_all = Some(Resolution::Replace);
    let written = run
        .transfer_one(&src, &dest_dir, "note.txt", false)
        .ok()
        .flatten()
        .unwrap()
        .path;
    assert!(written.is_file());
    assert_eq!(fs::read_to_string(&written).unwrap(), "replacement");
}

#[test]
fn copying_a_read_only_file_preserves_user_xattrs() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("readonly.txt");
    fs::write(&src, "content").unwrap();
    if rustix::fs::setxattr(
        &src,
        "user.spiral.test",
        b"tagged",
        rustix::fs::XattrFlags::empty(),
    )
    .is_err()
    {
        return;
    }
    fs::set_permissions(&src, fs::Permissions::from_mode(0o444)).unwrap();
    let dest_dir = root.path().join("dest");
    fs::create_dir(&dest_dir).unwrap();

    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(4),
        String::new(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    let copied = run
        .transfer_one(&src, &dest_dir, "readonly.txt", false)
        .ok()
        .flatten()
        .unwrap()
        .path;
    let mut buf = [0u8; 32];
    let len = rustix::fs::getxattr(&copied, "user.spiral.test", &mut buf).unwrap();
    assert_eq!(&buf[..len], b"tagged");
}

#[test]
fn symlink_destination_inside_source_is_detected_and_same_dir_symlink_matches() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("tree");
    let sub = dir.join("sub");
    fs::create_dir_all(&sub).unwrap();
    let link_into = root.path().join("link-into");
    std::os::unix::fs::symlink(&sub, &link_into).unwrap();
    let link_parent = root.path().join("link-root");
    std::os::unix::fs::symlink(root.path(), &link_parent).unwrap();

    assert!(into_itself(&dir, &link_into));
    assert!(same_dir(dir.parent(), &link_parent));
}

#[test]
fn invalid_entry_names_are_rejected_for_create_and_rename() {
    assert!(valid_entry_name("ok.txt").is_ok());
    for bad in ["", ".", "..", "a/b", "../x", "a\0b"] {
        assert!(valid_entry_name(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn close_checked_succeeds_on_valid_file_and_close_raw_checked_surfaces_ebadf() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("checked.txt");
    let mut file = File::create_new(&path).unwrap();
    file.write_all(b"payload").unwrap();
    close_checked(file).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "payload");

    #[expect(unsafe_code, reason = "tests close_raw_checked with invalid fd -1")]
    // SAFETY: `-1` is a guaranteed invalid file descriptor and cannot collide with live fds.
    let err = unsafe { close_raw_checked(-1) }.unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EBADF));
}

#[test]
fn link_job_stops_when_cancelled() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("target.txt");
    let dest = root.path().join("dest");
    fs::write(&src, "hello").unwrap();
    fs::create_dir(&dest).unwrap();

    let cancel = CancelToken::default();
    cancel.cancel();
    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(JobId(5), String::new(), false, cancel, tx, false);
    let res = run.run(&JobKind::Link {
        files: vec![src],
        dest: dest.clone(),
    });
    assert!(matches!(res, Err(Fail::Cancelled)));
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
}

#[test]
fn aside_put_back_falls_back_to_unique_name_when_original_taken() {
    let root = tempfile::tempdir().unwrap();
    let temp = root.path().join(".spiral-renaming-1-0-0");
    let old = root.path().join("photo.jpg");
    fs::write(&temp, "original-bytes").unwrap();
    fs::write(&old, "colliding-bytes").unwrap();

    let mut aside = Aside(vec![(temp.clone(), old.clone())]);
    aside.put_back();

    assert!(
        !temp.exists(),
        "stepped-aside file must not be abandoned under a hidden temporary name"
    );
    assert_eq!(fs::read_to_string(&old).unwrap(), "colliding-bytes");
    let restored: Vec<PathBuf> = fs::read_dir(root.path())
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p != &old)
        .collect();
    assert_eq!(restored.len(), 1);
    assert_eq!(fs::read_to_string(&restored[0]).unwrap(), "original-bytes");
}

#[test]
fn restore_surfaces_parent_creation_failure_and_retries_creating_parent() {
    let root = tempfile::tempdir().unwrap();
    let item = root.path().join("trashed.txt");
    let blocker = root.path().join("not-a-dir");
    fs::write(&item, "payload").unwrap();
    fs::write(&blocker, "blocking file").unwrap();
    let original = blocker.join("sub/restored.txt");

    let blocker_to_clear = blocker.clone();
    let (tx, rx) = async_channel::unbounded();
    let responder = std::thread::spawn(move || {
        let mut asked_for_parent = false;
        while let Ok(ev) = rx.recv_blocking() {
            if let JobEvent::Asked(asked) = ev
                && let Question::Error {
                    verb: Verb::Moving,
                    file,
                    reply,
                    ..
                } = asked.question
            {
                asked_for_parent = file == blocker_to_clear.join("sub");
                // Remove the blocking file before retrying so create_dir_all succeeds.
                fs::remove_file(&blocker_to_clear).unwrap();
                let _ = reply.send(ErrorChoice::Retry);
                break;
            }
        }
        asked_for_parent
    });

    let mut run = Run::new(
        JobId(6),
        String::new(),
        false,
        CancelToken::default(),
        tx,
        false,
    );
    assert!(run.restore(&[(item.clone(), original.clone())]).is_ok());
    drop(run);
    assert!(
        responder.join().unwrap(),
        "restore must prompt about parent directory creation error"
    );
    assert_eq!(fs::read_to_string(&original).unwrap(), "payload");
}

#[test]
fn copy_contents_reuses_single_buffer_across_multiple_files() {
    let root = tempfile::tempdir().unwrap();
    let expected = fs::read("/proc/self/comm").unwrap();
    assert_ne!(expected, Vec::<u8>::new());

    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(7),
        String::new(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    assert_eq!(run.copy_buf, Vec::<u8>::new());

    let first = root.path().join("first");
    let mut src1 = File::open("/proc/self/comm").unwrap();
    let mut dst1 = File::create(&first).unwrap();
    run.copy_contents(&mut src1, &mut dst1, 0, false).unwrap();
    assert_eq!(fs::read(&first).unwrap(), expected);
    assert_eq!(run.copy_buf.len(), 1024 * 1024);
    let buf_ptr = run.copy_buf.as_ptr();

    let second = root.path().join("second");
    let mut src2 = File::open("/proc/self/comm").unwrap();
    let mut dst2 = File::create(&second).unwrap();
    run.copy_contents(&mut src2, &mut dst2, expected.len() as u64, false)
        .unwrap();
    assert_eq!(fs::read(&second).unwrap(), expected);
    assert_eq!(
        run.copy_buf.as_ptr(),
        buf_ptr,
        "second fallback copy must reuse the existing 1 MiB buffer"
    );
}

fn wait_for_status(rx: &async_channel::Receiver<JobEvent>, wanted: JobStatus) -> JobSnapshot {
    loop {
        match rx.recv_blocking().unwrap() {
            JobEvent::Progress(snap) if snap.status == wanted => return snap,
            JobEvent::Progress(_) => {}
            other => panic!("unexpected event while waiting for {wanted:?}: {other:?}"),
        }
    }
}

struct PausedCopyRun {
    cancel: CancelToken,
    rx: async_channel::Receiver<JobEvent>,
    worker: std::thread::JoinHandle<(Res<()>, Duration)>,
}

fn spawn_pause_after_first_chunk(id: JobId, src: PathBuf, dest_dir: PathBuf) -> PausedCopyRun {
    let cancel = CancelToken::default();
    let pause_token = cancel.clone();
    let paused_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (tx, rx) = async_channel::unbounded();
    let worker_cancel = cancel.clone();
    let worker = std::thread::spawn(move || {
        let mut run = Run::new(id, "Copying file".into(), true, worker_cancel, tx, false);
        run.on_chunk = Some(Box::new(move |_| {
            if !paused_once.swap(true, Ordering::SeqCst) {
                pause_token.pause();
            }
        }));
        let res = run.transfer(&[(src, dest_dir)], false);
        (res, run.started.elapsed())
    });
    PausedCopyRun { cancel, rx, worker }
}

#[test]
fn multi_chunk_copy_pauses_blocks_progress_resumes_identically_and_excludes_pause_from_clock() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("payload.bin");
    let dest_dir = root.path().join("dest");
    fs::create_dir(&dest_dir).unwrap();

    let payload: Vec<u8> = (0..(COPY_CHUNK * 3))
        .map(|i| ((i.wrapping_mul(31) ^ (i >> 8)) & 0xff) as u8)
        .collect();
    fs::write(&src, &payload).unwrap();

    let run = spawn_pause_after_first_chunk(JobId(10), src, dest_dir.clone());
    let paused = wait_for_status(&run.rx, JobStatus::Paused);
    assert!(paused.pausable);
    assert!(paused.fraction > 0.0 && paused.fraction < 1.0);
    assert!(paused.detail.contains(&tr!("paused")));
    assert!(!paused.detail.contains("/s"));

    let dest_file = dest_dir.join("payload.bin");
    assert_eq!(fs::metadata(&dest_file).unwrap().len(), COPY_CHUNK as u64);

    let pause_sleep = Duration::from_millis(250);
    std::thread::sleep(pause_sleep);
    assert!(run.rx.try_recv().is_err());
    assert_eq!(fs::metadata(&dest_file).unwrap().len(), COPY_CHUNK as u64);

    run.cancel.resume();
    assert!(wait_for_status(&run.rx, JobStatus::Running).pausable);
    let (res, effective_elapsed) = run.worker.join().unwrap();
    assert!(res.is_ok());
    assert_eq!(fs::read(&dest_file).unwrap(), payload);
    assert!(effective_elapsed < pause_sleep);
}

#[test]
fn cancelling_a_paused_copy_wakes_immediately_and_removes_partial_file() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("big.bin");
    let dest_dir = root.path().join("dest");
    fs::create_dir(&dest_dir).unwrap();
    fs::write(&src, vec![0xABu8; COPY_CHUNK * 3]).unwrap();

    let run = spawn_pause_after_first_chunk(JobId(11), src, dest_dir.clone());
    let _ = wait_for_status(&run.rx, JobStatus::Paused);
    assert!(dest_dir.join("big.bin").exists());

    let cancel_at = Instant::now();
    run.cancel.cancel();
    let (res, _) = run.worker.join().unwrap();
    assert!(matches!(res, Err(Fail::Cancelled)));
    assert!(cancel_at.elapsed() < Duration::from_millis(500));
    assert_eq!(fs::read_dir(&dest_dir).unwrap().count(), 0);
}

#[test]
fn paced_large_copy_credits_after_range_waits_and_emits_syncing_phase() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("iso.bin");
    let dest_dir = root.path().join("usb");
    fs::create_dir(&dest_dir).unwrap();
    let payload = vec![0x3Cu8; sync_pace::REMOVABLE_CHUNK * 3];
    fs::write(&src, &payload).unwrap();

    let (tx, rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(20),
        "Copying iso.bin".into(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    run.pacing.forced = Some(true);
    let mut chunk_bytes = Vec::new();
    run.on_chunk = Some(Box::new({
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_ref = std::sync::Arc::clone(&seen);
        chunk_bytes.push(seen);
        move |done| seen_ref.lock().unwrap().push(done)
    }));
    let kind = JobKind::Transfer {
        pairs: vec![(src, dest_dir.clone())],
        is_move: false,
    };
    assert!(run.run(&kind).is_ok());
    assert!(run.pacing.range_waits >= 2, "expected sliding-window waits");
    assert_eq!(run.pacing.syncfs_calls, 1, "expected end-of-job syncfs");
    assert_eq!(run.pacing.direct_syncs, 0);
    assert_eq!(
        chunk_bytes[0].lock().unwrap().as_slice(),
        &[
            sync_pace::REMOVABLE_CHUNK as u64,
            (sync_pace::REMOVABLE_CHUNK * 2) as u64,
            (sync_pace::REMOVABLE_CHUNK * 3) as u64,
        ]
    );
    assert_eq!(fs::read(dest_dir.join("iso.bin")).unwrap(), payload);

    let mut saw_syncing = false;
    while let Ok(ev) = rx.try_recv() {
        if let JobEvent::Progress(snap) = ev
            && snap.detail == tr!("syncing-to-drive")
        {
            saw_syncing = true;
            assert!(snap.fraction <= 0.99, "syncing phase must not show 100%");
        }
    }
    assert!(saw_syncing, "removable transfer must emit syncing phase");
}

#[test]
fn unpaced_copy_skips_range_waits_and_syncing_phase() {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("local.bin");
    let dest_dir = root.path().join("local-dest");
    fs::create_dir(&dest_dir).unwrap();
    fs::write(&src, vec![0x11u8; sync_pace::REMOVABLE_CHUNK * 2]).unwrap();

    let (tx, rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(21),
        "Copying local.bin".into(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    run.pacing.forced = Some(false);
    let kind = JobKind::Transfer {
        pairs: vec![(src, dest_dir)],
        is_move: false,
    };
    assert!(run.run(&kind).is_ok());
    assert_eq!(run.pacing.range_waits, 0);
    assert_eq!(run.pacing.syncfs_calls, 0);
    while let Ok(ev) = rx.try_recv() {
        if let JobEvent::Progress(snap) = ev {
            assert_ne!(snap.detail, tr!("syncing-to-drive"));
        }
    }
}

#[test]
fn paced_cross_device_move_uses_fdatasync_for_large_and_batched_syncfs_for_small_files() {
    let root = tempfile::tempdir().unwrap();
    let src_dir = root.path().join("src-tree");
    let dest_dir = root.path().join("usb");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dest_dir).unwrap();

    let big_src = root.path().join("movie.bin");
    let big_payload = vec![0x7Au8; sync_pace::MOVE_DIRECT_SYNC_MIN as usize];
    fs::write(&big_src, &big_payload).unwrap();
    for idx in 0..5 {
        fs::write(
            src_dir.join(format!("note-{idx}.txt")),
            format!("note {idx}"),
        )
        .unwrap();
    }

    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(22),
        "Moving to USB".into(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    run.pacing.forced = Some(true);
    run.pacing.force_cross_dev = true;
    let kind = JobKind::Transfer {
        pairs: vec![
            (big_src.clone(), dest_dir.clone()),
            (src_dir.clone(), dest_dir.clone()),
        ],
        is_move: true,
    };
    assert!(run.run(&kind).is_ok());
    assert!(!big_src.exists(), "large source removed after fdatasync");
    assert!(
        !src_dir.exists(),
        "small-file source folder removed after syncfs"
    );
    assert_eq!(fs::read(dest_dir.join("movie.bin")).unwrap(), big_payload);
    for idx in 0..5 {
        assert_eq!(
            fs::read_to_string(dest_dir.join(format!("src-tree/note-{idx}.txt"))).unwrap(),
            format!("note {idx}")
        );
    }
    assert_eq!(run.pacing.direct_syncs, 1, "large move uses fdatasync");
    assert!(
        run.pacing.syncfs_calls >= 2,
        "small-file dir move uses batched syncfs before unlink plus finalization"
    );
    assert_eq!(run.outcome.moved.len(), 2);
}

#[test]
fn paced_small_file_batch_checkpoints_on_count_and_top_level_small_move_syncs_before_unlink() {
    let root = tempfile::tempdir().unwrap();
    let src_dir = root.path().join("many");
    let dest_dir = root.path().join("usb");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dest_dir).unwrap();
    for idx in 0..(sync_pace::SMALL_FILE_SYNC_FILES + 4) {
        fs::write(src_dir.join(format!("f{idx:03}.txt")), "tiny").unwrap();
    }

    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(23),
        "Copying small files".into(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    run.pacing.forced = Some(true);
    let kind = JobKind::Transfer {
        pairs: vec![(src_dir, dest_dir.clone())],
        is_move: false,
    };
    assert!(run.run(&kind).is_ok());
    assert!(
        run.pacing.syncfs_calls >= 2,
        "exceeding small-file count threshold must checkpoint mid-batch plus finalize"
    );

    let top_src = root.path().join("solo.txt");
    fs::write(&top_src, "hello").unwrap();
    let (tx2, _rx2) = async_channel::unbounded();
    let mut move_run = Run::new(
        JobId(24),
        "Moving solo.txt".into(),
        true,
        CancelToken::default(),
        tx2,
        false,
    );
    move_run.pacing.forced = Some(true);
    move_run.pacing.force_cross_dev = true;
    let move_kind = JobKind::Transfer {
        pairs: vec![(top_src.clone(), dest_dir.clone())],
        is_move: true,
    };
    assert!(move_run.run(&move_kind).is_ok());
    assert!(!top_src.exists());
    assert_eq!(
        fs::read_to_string(dest_dir.join("solo.txt")).unwrap(),
        "hello"
    );
    assert_eq!(move_run.outcome.moved.len(), 1);
    assert!(move_run.pacing.syncfs_calls >= 2);
}

#[test]
fn finish_paced_tail_clears_range_supported_when_range_write_is_unsupported() {
    let (_read_end, write_end) = rustix::pipe::pipe().unwrap();
    let pipe_file = File::from(write_end);
    let (tx, _rx) = async_channel::unbounded();
    let mut run = Run::new(
        JobId(25),
        "Copying small.txt".into(),
        true,
        CancelToken::default(),
        tx,
        false,
    );
    assert!(run.pacing.range_supported);
    run.finish_paced_tail(&pipe_file, 4096, 0, 0, true).unwrap();
    assert!(
        !run.pacing.range_supported,
        "ESPIPE from sync_file_range_write on small tail must disable range_supported"
    );

    let mut supported = true;
    let err =
        handle_range_write_outcome(Err(io::Error::from_raw_os_error(libc::EIO)), &mut supported)
            .unwrap_err();
    assert_eq!(err.raw_os_error(), Some(libc::EIO));
    assert!(
        supported,
        "real I/O errors must propagate without clearing support flag"
    );
}

#[test]
fn create_file_rejects_fifo_template_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("template.fifo");
    let target = dir.path().join("out.txt");
    let cpath = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    #[expect(unsafe_code, reason = "mkfifo is only reached through libc")]
    // SAFETY: `cpath` is a valid NUL-terminated path inside our temporary directory.
    let rc = unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) };
    assert_eq!(rc, 0);

    let (tx, rx) = mpsc::channel();
    let target_clone = target.clone();
    std::thread::spawn(move || {
        let _ = tx.send(create_file(&target_clone, Some(&fifo)));
    });
    let outcome = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("create_file must not block on FIFO template");
    assert!(outcome.is_err());
    assert!(!target.exists());
}

#[test]
fn remove_tree_best_effort_removes_readonly_replaced_directory() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let victim = dir.path().join("victim");
    let nested = victim.join("readonly");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("file.txt"), "hello").unwrap();
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o555)).unwrap();
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o555)).unwrap();

    let parent_fd = rustix::fs::open(
        dir.path(),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap();
    fs_ops::remove_tree_best_effort_at(parent_fd.as_fd(), OsStr::new("victim"));
    let gone = !victim.exists();
    if !gone {
        let _ = fs::set_permissions(&victim, fs::Permissions::from_mode(0o755));
        let _ = fs::set_permissions(&nested, fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&victim);
    }
    assert!(
        gone,
        "remove_tree_best_effort_at must clean up read-only subtrees"
    );
}
