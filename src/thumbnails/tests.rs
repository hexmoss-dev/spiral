use super::*;

fn scratch(name: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("spiral-thumbnails-{name}-"))
        .tempdir()
        .unwrap()
}

/// What a thumbnail shows is for its user alone, the cache made before included.
#[test]
fn the_cache_is_the_user_s_alone() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let home = tempfile::tempdir().unwrap();
    let above = mode(home.path());
    let root = home.path().join("thumbnails");
    let large_dir = root.join("large");
    private_dir_in(&root, &large_dir).unwrap();
    assert_eq!(mode(&root), 0o700);
    assert_eq!(mode(&large_dir), 0o700);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    private_dir_in(&root, &large_dir).unwrap();
    assert_eq!(mode(&root), 0o700, "one made before taken back");
    assert_eq!(
        mode(home.path()),
        above,
        "what is above the cache left alone"
    );
    let png = large_dir.join("a.png");
    assert!(write_new(&png, b"png"));
    assert_eq!(mode(&png), 0o600);
}

/// The words written into a PNG have to be the words read back out of it, or every
/// thumbnail is made again on the next start.
#[test]
fn a_stamped_png_says_when_its_file_was_written() {
    let dir = scratch("stamp");
    let png = dir.path().join("thumb.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0x33, 0x66, 0x99, 0xff]))
        .save(&png)
        .unwrap();

    assert_eq!(thumb_mtime(&png), None, "no words in it yet");
    assert!(stamp(&png, "file:///x/y.png", 1_700_000_000));
    assert_eq!(thumb_mtime(&png), Some(1_700_000_000));
    assert!(stamped_for(&png, 1_700_000_000));
    assert!(!stamped_for(&png, 1_700_000_001), "written again since");
    let still_a_picture = image::open(&png).unwrap();
    assert_eq!((still_a_picture.width(), still_a_picture.height()), (4, 4));
}

#[test]
fn what_is_not_a_png_is_not_stamped() {
    let dir = scratch("not-png");
    let file = dir.path().join("thumb.png");
    fs::write(
        &file,
        b"GIF89a not a png at all, but long enough to have a header",
    )
    .unwrap();
    assert!(!stamp(&file, "file:///x", 1));
    assert_eq!(thumb_mtime(&file), None);
}

/// A name is what the thumbnailer is told, whatever field codes it spells.
#[test]
fn field_codes_are_expanded_once() {
    let codes = [
        ('i', "/tmp/in.%o"),
        ('o', "/tmp/out/thumb.png"),
        ('s', "256"),
    ];
    assert_eq!(expand("%i", &codes), "/tmp/in.%o");
    assert_eq!(
        expand("-s %s %i %o", &codes),
        "-s 256 /tmp/in.%o /tmp/out/thumb.png"
    );
    assert_eq!(expand("100%", &codes), "100%");
    assert_eq!(expand("%x%", &codes), "%x%");
}

#[test]
fn thumbnailer_entries_are_read_by_name_with_those_whose_program_is_missing_left_out() {
    let temp = scratch("entries");
    let dir = temp.path();
    let entry = |name: &str, exec: &str, try_exec: Option<&str>, types: &str| {
        let try_exec = try_exec
            .map(|t| format!("TryExec={t}\n"))
            .unwrap_or_default();
        fs::write(
            dir.join(name),
            format!("[Thumbnailer Entry]\n{try_exec}Exec={exec}\nMimeType={types}\n"),
        )
        .unwrap();
    };
    // Made in an order neither by name nor against it.
    entry("b.thumbnailer", "second -s %s %u %o", None, "video/mp4;");
    entry("c.thumbnailer", "third %i %o", None, "video/mp4;");
    entry(
        "a.thumbnailer",
        "\"first one\" %i %o",
        Some("sh"),
        "video/mp4;video/webm;",
    );
    entry(
        "d.thumbnailer",
        "gone %i %o",
        Some("no-such-program-anywhere"),
        "video/mp4;",
    );
    fs::write(
        dir.join("e.thumbnailer"),
        "[Thumbnailer Entry]\nMimeType=video/mp4;\n",
    )
    .unwrap();

    let found = load_thumbnailers(&[dir.to_path_buf()]);
    let programs: Vec<&str> = found.iter().map(|t| t.argv[0].as_str()).collect();
    assert_eq!(programs, ["first one", "second", "third"]);
    assert_eq!(found[0].argv, ["first one", "%i", "%o"]);
    assert_eq!(found[0].mime_types, ["video/mp4", "video/webm"]);
}

#[test]
fn a_failure_note_stands_for_the_version_of_the_file_it_was_made_for() {
    let dir = scratch("note");
    let png = dir.path().join("note.png");
    let mut blank = Vec::new();
    image::RgbaImage::new(1, 1)
        .write_to(
            &mut std::io::Cursor::new(&mut blank),
            image::ImageFormat::Png,
        )
        .unwrap();
    fs::write(&png, with_text(&blank, "file:///x/broken.mp4", 42).unwrap()).unwrap();
    assert!(stamped_for(&png, 42));
    assert!(!stamped_for(&png, 43));
}

#[test]
fn a_file_is_still_as_read_only_while_its_time_and_length_are() {
    let dir = scratch("still");
    let file = dir.path().join("file");
    fs::write(&file, b"four").unwrap();
    let meta = fs::metadata(&file).unwrap();
    let mtime = std::os::unix::fs::MetadataExt::mtime(&meta) as u64;
    assert!(still(&file, mtime, 4));
    assert!(!still(&file, mtime, 5), "longer since");
    assert!(!still(&file, mtime + 10, 4), "written again since");
    assert!(recent(mtime));
    assert!(!recent(mtime.saturating_sub(10)));
}

#[test]
fn flush_ready_releases_queue_borrow_for_reentrant_observer() {
    let observed = Rc::new(Cell::new(false));
    let flag = Rc::clone(&observed);
    serve(Box::new(move |batch| {
        assert_eq!(batch.len(), 1);
        assert!(has_observer());
        flag.set(true);
    }));
    QUEUE.with(|q| {
        q.borrow_mut()
            .ready
            .push((PathBuf::from("/tmp/a.png"), 1, PathBuf::from("/tmp/t.png")));
    });
    flush_ready();
    assert!(observed.get());
    QUEUE.with(|q| *q.borrow_mut() = Queue::default());
}

#[test]
fn serve_waiting_eviction_notifies_picture_callbacks_with_none() {
    let received = Rc::new(Cell::new(None::<Option<PathBuf>>));
    let slot = Rc::clone(&received);
    QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        *q = Queue::default();
        q.running = LIMIT.get();
        let old_key = (PathBuf::from("/tmp/evicted.png"), 1, 1024);
        q.asked.insert(old_key.clone());
        q.picture_done.insert(
            old_key.clone(),
            vec![Box::new(move |made| slot.set(Some(made)))],
        );
        q.waiting.push(Job {
            key: old_key,
            content_type: "image/png".into(),
            at: 0,
            round: 0,
            custom_icon: true,
        });
        for i in 0..WAITING_LIMIT {
            let key = (PathBuf::from(format!("/tmp/keep-{i}.png")), 1, 1024);
            q.asked.insert(key.clone());
            q.waiting.push(Job {
                key,
                content_type: "image/png".into(),
                at: i,
                round: 10,
                custom_icon: false,
            });
        }
    });
    serve_waiting();
    assert_eq!(received.take(), Some(None));
    QUEUE.with(|q| *q.borrow_mut() = Queue::default());
}

#[test]
fn render_video_thumbnail_fails_on_missing_input() {
    let dir = scratch("missing-video");
    let err = render_video_thumbnail(
        &dir.path().join("absent.mp4"),
        &dir.path().join("out.png"),
        256,
    );
    assert!(err.is_err());
}

#[test]
fn with_text_rejects_png_with_unexpected_ihdr_length() {
    let mut bad = Vec::from(PNG_SIGNATURE);
    bad.extend_from_slice(&99u32.to_be_bytes());
    bad.extend_from_slice(b"IHDR");
    bad.extend_from_slice(&[0u8; 32]);
    assert!(with_text(&bad, "file:///x.png", 10).is_none());
}

#[test]
fn cached_thumbnail_probes_bypass_generation_limit_and_flush_immediately() {
    struct RemoveOnDrop(PathBuf);
    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("cached_photo.png");
    fs::write(&file, b"img").unwrap();
    let entry = crate::entry::inspect_path(&file, false).unwrap();
    let mtime = mtime_of(&entry);
    let uri = uri_of_path(&file);
    let cached_png = cache_path(&uri);
    private_dir(cached_png.parent().unwrap()).unwrap();
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0x22, 0x44, 0x66, 0xff]))
        .save(&cached_png)
        .unwrap();
    assert!(stamp(&cached_png, &uri, mtime));
    let _cleanup = RemoveOnDrop(cached_png.clone());

    let mut looping = meridian_loop::Loop::new().unwrap();
    let received = Rc::new(RefCell::new(Vec::new()));
    let slot = Rc::clone(&received);
    QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        *q = Queue::default();
        q.running = LIMIT.get();
    });
    serve(Box::new(move |batch| {
        slot.borrow_mut().extend(batch);
    }));

    want(&entry, 0);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while received.borrow().is_empty() && std::time::Instant::now() < deadline {
        looping.turn(Some(Duration::from_millis(5))).unwrap();
    }
    assert_eq!(
        received.borrow().as_slice(),
        &[(file, mtime, cached_png)],
        "cached thumbnail must be delivered even while bubblewrap generation slots are saturated"
    );
    QUEUE.with(|q| *q.borrow_mut() = Queue::default());
}

#[test]
fn thumbnailer_index_filters_non_thumbnailable_mimes_and_matches_configured_entries() {
    let index = ThumbnailerIndex::from_entries(vec![Thumbnailer {
        argv: vec!["pdf-thumb".into(), "%i".into(), "%o".into()],
        mime_types: vec!["application/pdf".into(), "application/postscript".into()],
    }]);
    assert!(index.supports("application/pdf"));
    assert!(index.supports("application/postscript"));
    assert!(!index.supports("text/plain"));
    assert!(!index.supports("text/x-rust"));
    assert!(!index.supports("application/json"));
    assert!(!index.supports("inode/directory"));

    assert!(is_builtin_thumbnailable("image/png"));
    assert!(is_builtin_thumbnailable("image/jpeg"));
    assert!(is_builtin_thumbnailable("video/mp4"));
    assert!(!is_builtin_thumbnailable("text/plain"));
    assert!(!is_builtin_thumbnailable("application/toml"));
}

#[test]
fn want_skips_non_thumbnailable_files_without_queueing_probes() {
    warm_index();
    let dir = tempfile::tempdir().unwrap();
    let note = dir.path().join("notes.txt");
    fs::write(&note, b"plain text").unwrap();
    let entry = crate::entry::inspect_path(&note, false).unwrap();
    assert!(!can_thumbnail(&entry.mime_type));

    QUEUE.with(|q| *q.borrow_mut() = Queue::default());
    want(&entry, 0);
    QUEUE.with(|q| {
        let q = q.borrow();
        assert!(
            q.asked.is_empty(),
            "non-thumbnailable file must not enter asked set"
        );
        assert!(
            q.cache_waiting.is_empty(),
            "non-thumbnailable file must not enqueue cache probe"
        );
    });
}

#[test]
fn thumbnail_store_validates_mtime_and_preserves_directory_custom_icons() {
    let store = ThumbnailStore::default();
    let file_path = PathBuf::from("/tmp/photo.png");
    let thumb_path = PathBuf::from("/tmp/cache/photo.png");
    let ts = jiff::Timestamp::from_second(1_700_000_000).unwrap();
    let mut file = FileEntry {
        path: file_path.clone(),
        modified: Some(ts),
        ..FileEntry::default()
    };
    store.insert_batch(&[(file_path.clone(), 1_700_000_000, thumb_path.clone())]);
    assert_eq!(store.thumbnail_for(&file), Some(thumb_path.clone()));

    // Stale mtime must not match.
    file.modified = Some(jiff::Timestamp::from_second(1_700_000_001).unwrap());
    assert_eq!(store.thumbnail_for(&file), None);

    // attach_to fills entry.thumbnail when mtime matches.
    file.modified = Some(ts);
    store.attach_to(&mut file);
    assert_eq!(file.thumbnail, Some(thumb_path));

    // Directory entries always keep their own custom icon and ignore file overlay entries.
    let custom = PathBuf::from("/tmp/custom.png");
    let dir = FileEntry {
        path: file_path,
        is_dir: true,
        modified: Some(ts),
        thumbnail: Some(custom.clone()),
        ..FileEntry::default()
    };
    assert_eq!(store.thumbnail_for(&dir), Some(custom));
}

#[test]
fn stamp_rejects_fifo_and_symlink_without_blocking() {
    use std::os::unix::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("thumb.fifo");
    let cname = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    #[expect(unsafe_code, reason = "mkfifo is only reached through libc")]
    // SAFETY: `cname` is a valid NUL-terminated path inside our temporary directory.
    let rc = unsafe { libc::mkfifo(cname.as_ptr(), 0o600) };
    assert_eq!(rc, 0);

    let (tx, rx) = std::sync::mpsc::channel();
    let fifo_for_thread = fifo.clone();
    let handle = std::thread::spawn(move || {
        let ok = stamp(&fifo_for_thread, "file:///x.png", 1);
        let _ = tx.send(ok);
    });
    if let Ok(ok) = rx.recv_timeout(Duration::from_millis(500)) {
        handle.join().unwrap();
        assert!(!ok, "stamp must reject a FIFO");
    } else {
        drop(
            fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo),
        );
        let _ = handle.join();
        panic!("stamp blocked on FIFO");
    }

    let real = dir.path().join("real.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0x11, 0x22, 0x33, 0xff]))
        .save(&real)
        .unwrap();
    let link = dir.path().join("link.png");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(!stamp(&link, "file:///x.png", 5));
    assert_eq!(thumb_mtime(&real), None);
}

#[test]
fn stamp_rejects_oversized_png_without_modifying_it() {
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("huge.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0x44, 0x55, 0x66, 0xff]))
        .save(&png)
        .unwrap();
    let file = fs::OpenOptions::new().write(true).open(&png).unwrap();
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    drop(file);

    assert!(!stamp(&png, "file:///huge.png", 42));
    assert_eq!(thumb_mtime(&png), None);
}

#[test]
fn stamp_replaces_png_atomically_with_private_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("thumb.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0x77, 0x88, 0x99, 0xff]))
        .save(&png)
        .unwrap();
    fs::set_permissions(&png, fs::Permissions::from_mode(0o644)).unwrap();
    let alias = dir.path().join("alias.png");
    fs::hard_link(&png, &alias).unwrap();

    assert!(stamp(&png, "file:///x.png", 99));
    assert_eq!(thumb_mtime(&png), Some(99));
    assert_eq!(
        thumb_mtime(&alias),
        None,
        "stamp must replace the file atomically instead of writing in place"
    );
    let mode = fs::metadata(&png).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn stamp_ignores_preexisting_predictable_temp_filename() {
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("thumb.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0x77, 0x88, 0x99, 0xff]))
        .save(&png)
        .unwrap();
    let predictable = dir
        .path()
        .join(format!(".spiral-tmp-{}-0.stamp.png", std::process::id()));
    fs::write(&predictable, b"squatter").unwrap();

    assert!(
        stamp(&png, "file:///x.png", 101),
        "stamp must not fail when a predictable temp name already exists"
    );
    assert_eq!(thumb_mtime(&png), Some(101));
}
