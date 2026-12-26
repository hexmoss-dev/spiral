use super::*;

#[test]
fn searches_recursively_by_name_and_content() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(dir.path().join("alpha.txt"), "hello world").unwrap();
    fs::write(sub.join("beta.txt"), "secret needle inside").unwrap();

    let cancel = AtomicBool::new(false);
    let q = SearchQuery {
        text: "needle".into(),
        match_mode: SearchMatch::Content,
        recursive: true,
        ..SearchQuery::default()
    };
    let mut found = Vec::new();
    run(dir.path(), &q, &cancel, |hits| found.extend(hits));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "beta.txt");
}

/// A link is found as what it points to, and a linked folder is a hit
/// without what is in it being found a second time.
#[test]
fn a_link_is_found_as_what_it_points_to() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("inside")).unwrap();
    fs::write(dir.path().join("inside/note.txt"), "words").unwrap();
    std::os::unix::fs::symlink("inside/note.txt", dir.path().join("note-link.txt")).unwrap();
    std::os::unix::fs::symlink("inside", dir.path().join("note-folder")).unwrap();
    let q = SearchQuery {
        text: "note".into(),
        recursive: true,
        ..SearchQuery::default()
    };
    let mut found = Vec::new();
    run(dir.path(), &q, &AtomicBool::new(false), |hits| {
        found.extend(hits);
    });
    let mut names: Vec<&str> = found.iter().map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["note-folder", "note-link.txt", "note.txt"]);
    let entry_named = |name: &str| found.iter().find(|e| e.name == name).unwrap();
    assert_eq!(
        entry_named("note-link.txt").mime_type,
        entry_named("note.txt").mime_type
    );
    assert!(entry_named("note-folder").is_dir);
}

/// Kinds go by what a type is a kind of, and only text is read for
/// contents.
#[test]
fn kinds_and_contents_go_by_the_type() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("table.csv"), "a,b").unwrap();
    fs::write(dir.path().join("notes.txt"), "a,b").unwrap();
    fs::write(
        dir.path().join("blob.bin"),
        [0u8, 159, 146, 150, b'a', b',', b'b'],
    )
    .unwrap();
    let found = |q: SearchQuery| {
        let mut names = Vec::new();
        run(dir.path(), &q, &AtomicBool::new(false), |hits| {
            names.extend(hits.into_iter().map(|e| e.name));
        });
        names.sort();
        names
    };
    let sheets = SearchQuery {
        kind: SearchKind::Spreadsheets,
        ..SearchQuery::default()
    };
    assert_eq!(found(sheets), ["table.csv"]);
    let text = SearchQuery {
        kind: SearchKind::Text,
        ..SearchQuery::default()
    };
    assert_eq!(found(text), ["notes.txt", "table.csv"]);
    let inside = SearchQuery {
        text: "a,b".into(),
        match_mode: SearchMatch::Content,
        ..SearchQuery::default()
    };
    assert_eq!(found(inside), ["notes.txt", "table.csv"]);
}

#[test]
fn content_search_skips_named_pipes_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("stream.txt");
    let cname = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    #[expect(unsafe_code, reason = "mkfifo is only reached through libc")]
    // SAFETY: `cname` is a valid NUL-terminated path in our temporary directory.
    let rc = unsafe { libc::mkfifo(cname.as_ptr(), 0o600) };
    assert_eq!(rc, 0);
    assert!(!content_contains(&fifo, "needle"));
}

#[test]
fn empty_query_with_kind_filter_in_content_mode_matches_kind() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("projects")).unwrap();
    fs::write(dir.path().join("note.txt"), "hello").unwrap();

    let query = SearchQuery {
        text: String::new(),
        kind: SearchKind::Folders,
        match_mode: SearchMatch::Content,
        recursive: true,
        ..SearchQuery::default()
    };
    let mut found = Vec::new();
    run(dir.path(), &query, &AtomicBool::new(false), |hits| {
        found.extend(hits.into_iter().map(|e| e.name));
    });
    assert_eq!(found, ["projects"]);
}

#[test]
fn matches_name_checks_display_name_and_filename_and_empty_needle() {
    let entry = FileEntry {
        path: PathBuf::from("/tmp/trash/doc.txt.2"),
        name: "doc.txt.2".into(),
        display_name: "Quarterly Summary.txt".into(),
        mime_type: "text/plain".into(),
        ..FileEntry::default()
    };
    let by_display = SearchQuery {
        text: "summary".into(),
        ..SearchQuery::default()
    };
    let by_name = SearchQuery {
        text: "doc.txt.2".into(),
        ..SearchQuery::default()
    };
    let by_kind_only = SearchQuery {
        kind: SearchKind::Text,
        ..SearchQuery::default()
    };
    assert!(by_display.matches_name(&entry));
    assert!(by_name.matches_name(&entry));
    assert!(by_kind_only.matches_name(&entry));

    let recent = FileEntry {
        modified: Some(Timestamp::now()),
        ..entry.clone()
    };
    let old = FileEntry {
        modified: Some(Timestamp::from_second(0).unwrap()),
        ..entry
    };
    let today = SearchQuery {
        date: SearchDate::Today,
        ..SearchQuery::default()
    };
    assert!(today.matches_name(&recent));
    assert!(!today.matches_name(&old));
}

#[test]
fn content_search_skips_binary_file_with_text_extension() {
    let dir = tempfile::tempdir().unwrap();
    let binary_txt = dir.path().join("packed.txt");
    let mut bytes = vec![0u8; 64];
    bytes.extend_from_slice(b"hidden needle payload");
    fs::write(&binary_txt, bytes).unwrap();
    assert!(!content_contains(&binary_txt, "needle"));
}

#[test]
fn search_handles_cancellation_symlink_loops_and_unreadable_dirs() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    let locked = dir.path().join("locked");
    fs::create_dir(&sub).unwrap();
    fs::create_dir(&locked).unwrap();
    fs::write(sub.join("target.txt"), "found").unwrap();
    fs::write(locked.join("target_locked.txt"), "secret").unwrap();
    std::os::unix::fs::symlink(dir.path(), sub.join("loop_back")).unwrap();

    let _restore = {
        struct Restore(PathBuf);
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        Restore(locked.clone())
    };

    let query = SearchQuery {
        text: "target".into(),
        recursive: true,
        ..SearchQuery::default()
    };
    let mut found = Vec::new();
    run(dir.path(), &query, &AtomicBool::new(false), |hits| {
        found.extend(hits.into_iter().map(|e| e.path));
    });
    assert!(found.contains(&sub.join("target.txt")));
    if !rustix::process::getuid().is_root() {
        assert!(!found.contains(&locked.join("target_locked.txt")));
    }

    let canceled = AtomicBool::new(true);
    let mut after_cancel = Vec::new();
    run(dir.path(), &query, &canceled, |hits| {
        after_cancel.extend(hits);
    });
    assert_eq!(after_cancel, []);
}

#[test]
fn search_handles_hidden_trees_and_unicode_case_folding() {
    let dir = tempfile::tempdir().unwrap();
    let hidden_dir = dir.path().join(".vault");
    fs::create_dir(&hidden_dir).unwrap();
    fs::write(dir.path().join("Café_Notes.txt"), "résumé").unwrap();
    fs::write(dir.path().join(".hidden_café.txt"), "secret").unwrap();
    fs::write(hidden_dir.join("inside_café.txt"), "deep").unwrap();

    let search = |show_hidden: bool, text: &str, match_mode: SearchMatch| {
        let query = SearchQuery {
            text: text.into(),
            match_mode,
            show_hidden,
            recursive: true,
            ..SearchQuery::default()
        };
        let mut names = Vec::new();
        run(dir.path(), &query, &AtomicBool::new(false), |hits| {
            names.extend(hits.into_iter().map(|e| e.name));
        });
        names.sort();
        names
    };

    assert_eq!(
        search(false, "  CAFÉ  ", SearchMatch::Name),
        ["Café_Notes.txt"]
    );
    assert_eq!(
        search(true, "café", SearchMatch::Name),
        [".hidden_café.txt", "Café_Notes.txt", "inside_café.txt"]
    );
    assert_eq!(
        search(false, "RÉSUMÉ", SearchMatch::Content),
        ["Café_Notes.txt"]
    );
}

#[test]
fn sort_results_ranks_depth_then_match_quality_across_ascii_and_unicode() {
    let root = Path::new("/work");
    let entry = |rel: &str, display: &str, is_dir: bool| FileEntry {
        path: root.join(rel),
        name: Path::new(rel)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        display_name: display.to_owned(),
        is_dir,
        ..FileEntry::default()
    };

    let mut list = vec![
        entry("a/b/00_café_dir", "00_café_dir", true),
        entry("a/café.txt", "café.txt", false),
        entry("my_café.txt", "my_café.txt", false),
        entry("decafé.txt", "decafé.txt", false),
        entry("readme.txt", "readme.txt", false),
        entry("café_notes.txt", "café_notes.txt", false),
        entry("café.tar.gz", "café.tar.gz", false),
        entry("Café", "Café", false),
    ];
    let query = SearchQuery {
        text: "CAFÉ".into(),
        match_mode: SearchMatch::Both,
        recursive: true,
        ..SearchQuery::default()
    };
    sort_results(&mut list, Some(root), &query, SortKey::Name, false, true);
    let paths: Vec<_> = list
        .iter()
        .map(|e| e.path.strip_prefix(root).unwrap().to_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "Café",
            "café.tar.gz",
            "café_notes.txt",
            "my_café.txt",
            "decafé.txt",
            "readme.txt",
            "a/café.txt",
            "a/b/00_café_dir",
        ]
    );
}

#[test]
fn cancel_guard_cancels_worker_flag_when_last_handle_drops_and_aborts_content_read() {
    let guard = CancelGuard::new();
    let clone = guard.clone();
    let worker_flag = guard.flag();
    assert!(!worker_flag.load(Ordering::Relaxed));

    drop(guard);
    assert!(
        !worker_flag.load(Ordering::Relaxed),
        "flag stays active while another UI handle clone exists"
    );
    drop(clone);
    assert!(
        worker_flag.load(Ordering::Relaxed),
        "dropping the last UI handle cancels the worker flag immediately"
    );

    let dir = tempfile::tempdir().unwrap();
    let large = dir.path().join("big.txt");
    let mut content = vec![b'a'; READ_CHUNK * 4];
    content.extend_from_slice(b"needle");
    fs::write(&large, content).unwrap();
    let mut scratch = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK];
    assert!(!content_contains_buf(
        &large,
        "needle",
        &worker_flag,
        &mut scratch,
        &mut chunk,
    ));
}

#[test]
fn streaming_content_search_matches_across_chunk_boundary_with_bounded_scratch() {
    let dir = tempfile::tempdir().unwrap();
    let boundary = dir.path().join("boundary.txt");
    let mut payload = vec![b'x'; READ_CHUNK - 3];
    payload.extend_from_slice(b"NeEdLe");
    payload.extend(std::iter::repeat_n(b'y', READ_CHUNK * 4));
    fs::write(&boundary, payload).unwrap();

    let mut scratch = Vec::new();
    let mut chunk = vec![0u8; READ_CHUNK];
    let cancel = AtomicBool::new(false);
    assert!(content_contains_buf(
        &boundary,
        "needle",
        &cancel,
        &mut scratch,
        &mut chunk,
    ));
    assert!(
        scratch.capacity() <= READ_CHUNK * 2,
        "streaming ASCII content search must keep scratch bounded, got {}",
        scratch.capacity()
    );

    let unicode = dir.path().join("unicode.txt");
    fs::write(&unicode, "Привіт світ — перевірка").unwrap();
    assert!(content_contains_buf(
        &unicode,
        "перевірка",
        &cancel,
        &mut scratch,
        &mut chunk,
    ));
    assert!(!content_contains_buf(
        &unicode,
        "absent",
        &cancel,
        &mut scratch,
        &mut chunk,
    ));
}

#[test]
fn merge_results_matches_full_sort_across_interleaved_batches_and_duplicates() {
    let root = Path::new("/work");
    let make = |rel: &str, mime: &str, is_dir: bool| FileEntry {
        path: root.join(rel),
        name: Path::new(rel)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        display_name: Path::new(rel)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        mime_type: mime.to_owned(),
        is_dir,
        ..FileEntry::default()
    };

    let all = vec![
        make("a/b/report_deep.txt", "text/plain", false),
        make("report.txt", "text/plain", false),
        make("a/report.png", "image/png", false),
        make("report_dir", "inode/directory", true),
        make("a/my_report.rs", "text/x-rust", false),
        make("report_extra.pdf", "application/pdf", false),
        make("a/b/c/report.txt", "text/plain", false),
    ];
    let query = SearchQuery {
        text: "report".into(),
        recursive: true,
        ..SearchQuery::default()
    };

    for (sort_key, reversed, folders_first) in [
        (SortKey::Name, false, true),
        (SortKey::Name, true, false),
        (SortKey::Type, false, true),
        (SortKey::Type, true, true),
    ] {
        let mut expected = all.clone();
        sort_results(
            &mut expected,
            Some(root),
            &query,
            sort_key,
            reversed,
            folders_first,
        );

        // Feed batches out of depth order and with duplicate entries.
        let mut merged = Vec::new();
        let batches = [
            vec![all[0].clone(), all[2].clone()],
            vec![all[6].clone(), all[2].clone(), all[4].clone()],
            vec![
                all[1].clone(),
                all[3].clone(),
                all[5].clone(),
                all[1].clone(),
            ],
        ];
        for batch in batches {
            merge_results(
                &mut merged,
                batch,
                Some(root),
                &query,
                sort_key,
                reversed,
                folders_first,
            );
        }
        assert_eq!(
            merged.iter().map(|e| &e.path).collect::<Vec<_>>(),
            expected.iter().map(|e| &e.path).collect::<Vec<_>>(),
            "merge_results diverged from sort_results for ({sort_key:?}, {reversed}, {folders_first})"
        );
    }
}

#[test]
fn early_kind_filter_keeps_extensionless_magic_and_symlink_images() {
    let dir = tempfile::tempdir().unwrap();
    let magic_img = dir.path().join("no_extension");
    let real_png = dir.path().join("photo.png");
    let link_img = dir.path().join("alias");
    let text_file = dir.path().join("notes.txt");
    fs::write(&magic_img, b"\x89PNG\r\n\x1a\n").unwrap();
    fs::write(&real_png, b"\x89PNG\r\n\x1a\n").unwrap();
    std::os::unix::fs::symlink(&real_png, &link_img).unwrap();
    fs::write(&text_file, b"plain text").unwrap();

    let query = SearchQuery {
        kind: SearchKind::Images,
        recursive: true,
        ..SearchQuery::default()
    };
    let mut names = Vec::new();
    run(dir.path(), &query, &AtomicBool::new(false), |hits| {
        names.extend(hits.into_iter().map(|e| e.name));
    });
    names.sort();
    assert_eq!(names, ["alias", "no_extension", "photo.png"]);
}
