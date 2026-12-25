use super::super::*;
use super::{chosen, driven, driven_sized};

fn wait_text_preview(driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>, expected: &str) {
    driver.run_until("preview loaded", |d| {
        d.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::Preview(p)) => {
                p.entry.name == expected && !p.loading && p.text_editor.is_some()
            }
            _ => false,
        })
    });
}

#[test]
fn the_preview_walks_the_folder_s_files_with_the_arrows() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("b-folder")).unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a.txt", "c.txt"]);
    fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
    let previewed = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::Preview(preview)) => Some((
                preview.entry.name.clone(),
                preview.loading,
                preview.shown.clone(),
            )),
            _ => None,
        })
    };
    // The folder comes first, then a.txt and c.txt.
    driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
    driver.send(Message::OpenPreview(wid));
    driver.run_until("a.txt shown", |driver| {
        previewed(driver).is_some_and(|(_, loading, _)| !loading)
    });
    let text = preview::Shown::Text(preview::TextPreview::full("one\ntwo\n"));
    assert_eq!(
        previewed(&driver).map(|(name, _, shown)| (name, shown)),
        Some(("a.txt".into(), text.clone()))
    );
    let card = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::Preview(preview)) => (preview.revealed, preview.held.clone()),
            _ => (false, None),
        })
    };
    assert_eq!(card(&driver), (true, None), "shown once loaded");
    driver.send(Message::PreviewStep(wid, 1));
    assert_eq!(
        previewed(&driver).map(|(name, ..)| name).as_deref(),
        Some("c.txt")
    );
    assert_eq!(
        card(&driver),
        (true, Some(text)),
        "shown at once, shaped as a.txt was until c.txt loads"
    );
    assert_eq!(chosen(&mut driver), [2], "the choice follows");
    driver.send(Message::PreviewStep(wid, -1));
    driver.send(Message::PreviewStep(wid, -1));
    assert_eq!(
        previewed(&driver).map(|(name, ..)| name).as_deref(),
        Some("a.txt"),
        "the folder before it is passed over, and nothing is before that"
    );
}

#[test]
fn quick_preview_renders_read_only_code_editor_and_dismisses_when_focused() {
    let dir = tempfile::tempdir().unwrap();
    let rs_source = "pub fn greet() -> u32 {\n    42\n}\n";
    fs::write(dir.path().join("a.rs"), rs_source).unwrap();

    let (mut driver, wid) = driven(dir.path(), &[]);
    let preview_name = tr!("quick-preview");

    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenPreview(wid));
    wait_text_preview(&mut driver, "a.rs");

    assert_eq!(driver.value_of(&preview_name).as_deref(), Some(rs_source));
    let rs_handle = driver.with(|app| {
        let Some(WindowDialog::Preview(p)) = &app.windows[0].dialog else {
            panic!("expected preview dialog");
        };
        let ed = p.text_editor.as_ref().expect("text editor");
        assert_eq!(ed.highlighter.syntax_name(), "Rust");
        ed.handle.clone()
    });

    driver.focus(&preview_name);
    assert_eq!(driver.focused().as_deref(), Some(preview_name.as_str()));
    driver.shortcut("a");
    driver.shortcut("BackSpace");
    assert_eq!(rs_handle.text(), rs_source);
    driver.shortcut("space");
    assert!(driver.with(|app| app.windows[0].dialog.is_none()));

    driver.send(Message::OpenPreview(wid));
    wait_text_preview(&mut driver, "a.rs");
    driver.focus(&preview_name);
    driver.shortcut("Escape");
    assert!(driver.with(|app| app.windows[0].dialog.is_none()));
}

#[test]
fn quick_preview_swaps_code_editor_handle_and_syntax_when_stepping() {
    let dir = tempfile::tempdir().unwrap();
    let rs_source = "pub fn greet() -> u32 {\n    42\n}\n";
    let toml_source = "[package]\nname = \"spiral\"\n";
    let plain_source = "plain notes\n";
    fs::write(dir.path().join("a.rs"), rs_source).unwrap();
    fs::write(dir.path().join("b.toml"), toml_source).unwrap();
    fs::write(dir.path().join("c.txt"), plain_source).unwrap();

    let (mut driver, wid) = driven(dir.path(), &[]);
    let preview_name = tr!("quick-preview");

    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenPreview(wid));
    wait_text_preview(&mut driver, "a.rs");
    let first_handle = driver.with(|app| {
        let Some(WindowDialog::Preview(p)) = &app.windows[0].dialog else {
            panic!("expected preview dialog");
        };
        p.text_editor.as_ref().unwrap().handle.clone()
    });

    driver.shortcut("Right");
    wait_text_preview(&mut driver, "b.toml");
    assert_eq!(driver.value_of(&preview_name).as_deref(), Some(toml_source));
    let second_handle = driver.with(|app| {
        let Some(WindowDialog::Preview(p)) = &app.windows[0].dialog else {
            panic!("expected preview dialog");
        };
        let ed = p.text_editor.as_ref().expect("toml text editor");
        assert_eq!(ed.highlighter.syntax_name(), "TOML");
        assert_ne!(ed.handle, first_handle);
        ed.handle.clone()
    });

    driver.shortcut("Right");
    wait_text_preview(&mut driver, "c.txt");
    assert_eq!(
        driver.value_of(&preview_name).as_deref(),
        Some(plain_source)
    );
    driver.with(|app| {
        let Some(WindowDialog::Preview(p)) = &app.windows[0].dialog else {
            panic!("expected preview dialog");
        };
        let ed = p.text_editor.as_ref().expect("plain text editor");
        assert_eq!(ed.highlighter.syntax_name(), "Plain Text");
        assert_ne!(ed.handle, second_handle);
    });
}

#[test]
fn quick_preview_steps_with_left_and_right_while_code_editor_is_focused() {
    let dir = tempfile::tempdir().unwrap();
    let rs_source = "pub fn greet() -> u32 {\n    42\n}\n";
    let toml_source = "[package]\nname = \"spiral\"\n";
    fs::write(dir.path().join("a.rs"), rs_source).unwrap();
    fs::write(dir.path().join("b.toml"), toml_source).unwrap();

    let (mut driver, wid) = driven(dir.path(), &[]);
    let preview_name = tr!("quick-preview");

    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenPreview(wid));
    wait_text_preview(&mut driver, "a.rs");

    driver.focus(&preview_name);
    assert_eq!(driver.focused().as_deref(), Some(preview_name.as_str()));

    driver.shortcut("Right");
    wait_text_preview(&mut driver, "b.toml");
    assert_eq!(driver.value_of(&preview_name).as_deref(), Some(toml_source));

    driver.focus(&preview_name);
    assert_eq!(driver.focused().as_deref(), Some(preview_name.as_str()));

    driver.shortcut("Left");
    wait_text_preview(&mut driver, "a.rs");
    assert_eq!(driver.value_of(&preview_name).as_deref(), Some(rs_source));
}

#[test]
fn quick_preview_shows_truncation_notice_for_oversized_text_and_skips_binary() {
    let dir = tempfile::tempdir().unwrap();
    let big = "line of log output\n".repeat(20_000);
    fs::write(dir.path().join("a.log"), &big).unwrap();
    fs::write(dir.path().join("b.bin"), [0x7F, b'E', b'L', b'F', 0, 1, 2]).unwrap();

    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenPreview(wid));
    driver.run_until("truncated log loaded", |d| {
        d.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::Preview(p)) => !p.loading,
            _ => false,
        })
    });
    assert!(driver.with(|app| {
        matches!(
            &app.windows[0].dialog,
            Some(WindowDialog::Preview(p))
                if p.text_editor.as_ref().is_some_and(|ed| ed.truncated)
        )
    }));
    let truncated_notice = tr!("preview-truncated", limit = crate::prefs::size(256 * 1024));
    assert!(driver.shows(&truncated_notice));

    driver.shortcut("Right");
    driver.run_until("binary info loaded", |d| {
        d.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::Preview(p)) => p.entry.name == "b.bin" && !p.loading,
            _ => false,
        })
    });
    assert!(driver.with(|app| {
        matches!(
            &app.windows[0].dialog,
            Some(WindowDialog::Preview(p))
                if p.shown == preview::Shown::Nothing && p.text_editor.is_none()
        )
    }));
}

#[test]
fn space_on_the_files_previews_and_text_goes_on_to_search() {
    use meridian_toolkit::Keysym;
    let wid = WindowId(7);
    let struck = |keysym, text: &str, repeat| {
        crate::ui::views::files_key_parts(wid, keysym, text, Modifiers::default(), true, repeat)
    };
    assert!(matches!(
        struck(Keysym::space, " ", false),
        Some(Message::OpenPreview(w)) if w == wid
    ));
    assert!(
        struck(Keysym::space, " ", true).is_none(),
        "held, it does not open and close the preview over and over"
    );
    assert!(matches!(
        struck(Keysym::a, "a", false),
        Some(Message::TypeToSearch(w, typed)) if w == wid && typed == "a"
    ));
}

#[test]
fn a_launcher_not_marked_as_a_program_asks_before_it_runs_and_says_what() {
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("ran");
    fs::write(
        dir.path().join("invoice.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Invoice\nExec=touch {}\n",
            ran.display()
        ),
    )
    .unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::SelectAll(wid));
    driver.send(Message::RunSelected(wid));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!ran.exists(), "not run on a click");
    let runs = driver.with(|app| match &app.windows[0].dialog {
        Some(WindowDialog::TrustExecutable { runs, .. }) => runs.clone(),
        _ => None,
    });
    assert_eq!(runs, Some(format!("touch {}", ran.display())));
}

#[test]
fn details_panel_shows_content_immediately_on_open() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["note.txt"]);
    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.send(Message::ToggleDetails(wid));
    assert!(
        driver.shows(&tr!("properties")),
        "details panel must render content on the frame it opens: {:?}",
        driver.texts()
    );
}

#[test]
fn closed_details_panel_skips_building_details_content_until_opened() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 2, 1000.0, 600.0);
    assert!(driver.with(|app| !app.windows[0].details_visible));
    assert!(
        !driver.shows(&tr!("properties")),
        "closed details panel must skip details::build"
    );
    driver.send(Message::ToggleDetails(wid));
    assert!(driver.with(|app| app.windows[0].details_visible));
    assert!(
        driver.shows(&tr!("properties")),
        "opening details panel must build and show details content"
    );
}

#[test]
fn thumbnails_ready_updates_visible_pane_without_cloning_entries_rc() {
    let dir = tempfile::tempdir().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let photo_path = dir.path().join("photo.png");
    let second_path = dir.path().join("second.png");
    let other_path = other_dir.path().join("other.png");
    fs::write(&photo_path, b"img").unwrap();
    fs::write(&second_path, b"img").unwrap();
    fs::write(&other_path, b"img").unwrap();

    let entries = vec![
        file_utils::inspect_path(&photo_path, false).unwrap(),
        file_utils::inspect_path(&second_path, false).unwrap(),
    ];
    let other_entries = vec![file_utils::inspect_path(&other_path, false).unwrap()];
    let photo_mtime = crate::thumbnails::mtime_of(&entries[0]);
    let root = dir.path().to_path_buf();
    let other_root = other_dir.path().to_path_buf();
    let fake_thumb = dir.path().join("thumb.png");
    let bg_thumb = dir.path().join("thumb2.png");

    let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root.clone()));
        app.windows[0].pane_mut().entries = Rc::new(entries);
        app.windows[0].pane_mut().loading = false;
        let entries_before = Rc::clone(&app.windows[0].pane().entries);
        let initial_gen = app.windows[0].pane().thumb_gen;
        assert!(
            Rc::strong_count(&entries_before) >= 2,
            "held Rc simulates GridKey/ListKey memo reference"
        );

        assert!(
            !App::update_changed(
                &mut app,
                Message::ThumbnailsReady(vec![(
                    other_root.join("missing.png"),
                    1,
                    fake_thumb.clone(),
                )]),
            ),
            "unrelated thumbnail batch must return false from update_changed"
        );
        assert_eq!(app.windows[0].pane().thumb_gen, initial_gen);
        assert!(Rc::ptr_eq(&app.windows[0].pane().entries, &entries_before));

        assert!(
            App::update_changed(
                &mut app,
                Message::ThumbnailsReady(vec![(
                    photo_path.clone(),
                    photo_mtime,
                    fake_thumb.clone(),
                )]),
            ),
            "matching visible pane thumbnail batch must return true from update_changed"
        );
        assert_eq!(app.windows[0].pane().thumb_gen, initial_gen + 1);
        assert!(
            Rc::ptr_eq(&app.windows[0].pane().entries, &entries_before),
            "on_thumbnails_ready must not clone Rc<Vec<FileEntry>>"
        );
        assert_eq!(
            app.thumbnails
                .thumbnail_for(&app.windows[0].pane().entries[0]),
            Some(fake_thumb.clone())
        );

        // Switch to a second tab so tab 0 becomes a background tab; batches
        // for tab 0 bump its thumb_gen without forcing a visible rebuild.
        let mut second_tab = TabState::new(Location::Path(other_root));
        second_tab.pane_mut().entries = Rc::new(other_entries);
        second_tab.pane_mut().loading = false;
        app.windows[0].tabs.push(second_tab);
        app.windows[0].active_tab = 1;

        let bg_gen_before = app.windows[0].tabs[0].panes[0].thumb_gen;
        assert!(
            !App::update_changed(
                &mut app,
                Message::ThumbnailsReady(vec![(photo_path, photo_mtime, bg_thumb)]),
            ),
            "background-tab-only thumbnail batch must not rebuild visible window"
        );
        assert_eq!(app.windows[0].tabs[0].panes[0].thumb_gen, bg_gen_before + 1);
        assert!(Rc::ptr_eq(
            &app.windows[0].tabs[0].panes[0].entries,
            &entries_before
        ));
        app
    });
}
