use super::super::*;
use super::{chosen, driven};

#[test]
fn a_file_chosen_alone_is_drawn_over_the_files_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a", "b", "c"]);
    let names = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        (driver.texts().into_iter())
            .filter(|text| ["a", "b", "c"].contains(&text.as_str()))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&driver), ["a", "b", "c"]);
    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    assert_eq!(names(&driver), ["b", "c", "a"]);
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    driver.send(Message::ItemClick(wid, 0, 1, ctrl));
    assert_eq!(names(&driver), ["a", "b", "c"], "two chosen");
}

#[test]
fn files_in_an_unfolded_folder_are_chosen_as_the_folder_s_own_are() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    for name in ["x", "y"] {
        fs::write(sub.join(name), "").unwrap();
    }
    crate::prefs::change_views(|v| v.use_tree_view = true);
    let (mut driver, wid) = driven(dir.path(), &["a", "b"]);
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    driver.send(Message::ToggleTreeDir(wid, 0, sub.clone()));
    let listing = crate::folder::load(&Location::Path(sub.clone()), false, SortKey::Name, false);
    driver.send(Message::TreeDirLoaded(wid, 0, sub.clone(), listing.entries));
    let shown = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            let pane = app.windows[0].pane();
            pane.visible_entries()
                .iter()
                .enumerate()
                .map(|(at, entry)| (entry.display_name.clone(), pane.depth(at)))
                .collect::<Vec<_>>()
        })
    };
    let row = |name: &str, depth| (name.to_owned(), depth);
    assert_eq!(
        shown(&mut driver),
        [
            row("sub", 0),
            row("x", 1),
            row("y", 1),
            row("a", 0),
            row("b", 0)
        ]
    );
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    driver.send(Message::Step(wid, 0, 2, Modifiers::default()));
    let listing = crate::folder::load(&Location::Path(sub.clone()), false, SortKey::Name, false);
    driver.send(Message::TreeDirLoaded(wid, 0, sub.clone(), listing.entries));
    driver.send(Message::Step(wid, 0, 3, shift));
    let chosen_paths = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| app.windows[0].pane().selected_paths())
    };
    assert_eq!(
        chosen_paths(&mut driver),
        [sub.join("y"), dir.path().join("a")]
    );

    driver.send(Message::ToggleTreeDir(wid, 0, sub.clone()));
    assert_eq!(
        shown(&mut driver),
        [row("sub", 0), row("a", 0), row("b", 0)]
    );
    assert_eq!(
        chosen_paths(&mut driver),
        [dir.path().join("a")],
        "what is still shown stays chosen"
    );
}

#[test]
fn the_columns_view_lists_the_path_and_the_one_folder_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    fs::create_dir(work.join("inner")).unwrap();
    let (mut driver, wid) = driven(&work, &["a", "b"]);
    driver.send(Message::SetViewMode(wid, ViewMode::Columns));
    let strip = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            let pane = app.windows[0].pane();
            let dirs: Vec<PathBuf> = pane.strip.iter().map(|c| c.dir.clone()).collect();
            let next = pane.strip_next.as_ref().map(|c| c.dir.clone());
            (dirs, next)
        })
    };
    let path: Vec<PathBuf> = work.ancestors().skip(1).map(PathBuf::from).collect();
    let path: Vec<PathBuf> = path.into_iter().rev().collect();
    assert_eq!(strip(&mut driver), (path.clone(), None));

    let parent = dir.path().to_path_buf();
    driver.run_until("initial strip load", |d| {
        d.with(|app| {
            app.windows[0]
                .pane()
                .strip
                .last()
                .is_some_and(|c| c.entries.is_some())
        })
    });
    driver.send(Message::StripLoaded {
        win: wid,
        dir: parent.clone(),
        entries: Vec::new(),
    });
    let read = driver.with(|app| {
        let pane = app.windows[0].pane();
        pane.strip
            .iter()
            .map(|c| c.entries.is_some())
            .collect::<Vec<_>>()
    });
    assert_eq!(read.last(), Some(&true), "the folder read is filled in");
    driver.send(Message::DirWatchedChanged(parent.clone()));
    let kept = driver.with(|app| {
        let pane = app.windows[0].pane();
        pane.strip
            .last()
            .and_then(|c| c.entries.as_deref().cloned())
    });
    assert!(
        kept.as_deref() == Some(&[])
            || kept
                .as_ref()
                .is_some_and(|e| e.len() == 1 && e[0].name == "work"),
        "kept while it is read again, or refreshed: {kept:?}"
    );

    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    assert_eq!(
        strip(&mut driver),
        (path.clone(), Some(work.join("inner"))),
        "the one folder chosen"
    );
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    driver.send(Message::Step(wid, 0, 1, shift));
    assert_eq!(strip(&mut driver), (path, None), "a folder and a file");

    driver.send(Message::NavigateChoosing(
        wid,
        0,
        Location::Path(parent.clone()),
        work.clone(),
    ));
    driver.run_until("parent load", |d| {
        d.with(|app| !app.windows[0].pane().loading)
    });
    let (location, selected) = driver.with(|app| {
        let pane = app.windows[0].pane();
        (pane.location.clone(), pane.selected_paths())
    });
    assert_eq!(location, Location::Path(parent));
    assert_eq!(selected, [work]);
    assert_eq!(
        strip(&mut driver).0.last(),
        dir.path().parent().map(Path::to_path_buf).as_ref(),
        "one folder shorter"
    );
}

#[test]
fn columns_and_captions_set_in_their_dialogs_keep_their_order() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, _) = driven(dir.path(), &[]);
    driver.send(Message::ToggleColumn("owner"));
    driver.send(Message::ToggleColumn("type"));
    driver.send(Message::ToggleColumn("accessed"));
    assert_eq!(
        crate::prefs::views().visible_columns,
        ["size", "modified", "accessed", "owner", "star"]
    );
    driver.send(Message::SetCaption(1, "owner"));
    assert_eq!(crate::prefs::views().captions, ["none", "owner", "none"]);
}

#[test]
fn zooming_steps_through_each_view_s_icon_sizes_and_stops_at_their_ends() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    for _ in 0..3 {
        driver.send(Message::ZoomIn(wid));
    }
    assert_eq!(crate::prefs::views().list_zoom, 64, "32, 48, 64, 64");
    driver.send(Message::SetViewMode(wid, ViewMode::Grid));
    driver.send(Message::ZoomOut(wid));
    driver.send(Message::ZoomOut(wid));
    assert_eq!(crate::prefs::views().grid_zoom, 48, "96, 64, 48");
    driver.send(Message::ZoomIn(wid));
    assert_eq!(crate::prefs::views().grid_zoom, 64);
    driver.send(Message::ZoomPane(wid, 0, 2));
    assert_eq!(crate::prefs::views().grid_zoom, 168, "a step a notch");
}

#[test]
fn zoom_steps_clamps_extreme_counts_and_keeps_zero_unchanged() {
    assert_eq!(zoom_steps(&GRID_ZOOM_SIZES, 96, 0), 96);
    assert_eq!(zoom_steps(&GRID_ZOOM_SIZES, 96, 2), 256);
    assert_eq!(zoom_steps(&GRID_ZOOM_SIZES, 96, i32::MAX), 256);
    assert_eq!(zoom_steps(&GRID_ZOOM_SIZES, 96, i32::MIN), 48);
    assert_eq!(zoom_steps(&LIST_ZOOM_SIZES, 32, -2), 16);
}

#[test]
fn keys_choose_files_from_the_cursor_and_ctrl_moves_it_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a", "b", "c", "d"]);
    let keys = |shift, control| Modifiers {
        shift,
        control,
        ..Modifiers::default()
    };
    driver.send(Message::Step(wid, 0, 1, keys(false, false)));
    assert_eq!(chosen(&mut driver), [1]);
    driver.send(Message::Step(wid, 0, 3, keys(true, false)));
    assert_eq!(chosen(&mut driver), [1, 2, 3], "Shift chooses the run");
    driver.send(Message::Step(wid, 0, 0, keys(false, true)));
    assert_eq!(
        chosen(&mut driver),
        [1, 2, 3],
        "Ctrl moves the cursor alone"
    );
    driver.send(Message::ToggleCursor(wid));
    assert_eq!(chosen(&mut driver), [0, 1, 2, 3], "Ctrl+Space chooses it");
}

#[test]
fn a_menu_a_finger_opens_offers_selection_mode_with_the_file_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a", "b", "c"]);
    let offers_select = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            let win = &app.windows[0];
            let Some(ContextMenu::Item {
                paths, by_finger, ..
            }) = &win.context_menu
            else {
                return None;
            };
            let menu = dialogs::item_menu(win, paths, &[], *by_finger);
            Some(menu.iter().flatten().any(|item| item.label() == "Select"))
        })
    };
    driver.send(Message::OpenItemMenu(wid, 0, 1, (10.0, 10.0), false));
    assert_eq!(
        offers_select(&mut driver),
        Some(false),
        "the pointer's menu"
    );
    driver.send(Message::DismissMenu(wid));
    driver.send(Message::OpenItemMenu(wid, 0, 1, (10.0, 10.0), true));
    assert_eq!(offers_select(&mut driver), Some(true), "a finger's menu");
    driver.send(Message::EnterSelectionMode(wid));
    assert!(driver.with(|app| app.windows[0].pane().selection_mode));
    assert_eq!(chosen(&mut driver), [1]);
    assert_eq!(offers_select(&mut driver), None, "the menu closed");
}

#[test]
fn strip_menu_opens_item_and_background_menus_for_other_columns() {
    let dir = tempfile::tempdir().unwrap();
    let child = dir.path().join("child");
    std::fs::create_dir(&child).unwrap();
    let sibling = dir.path().join("sibling.txt");
    std::fs::write(&sibling, "hi").unwrap();

    let (mut driver, wid) = driven(&child, &["inside.txt"]);
    driver.send(Message::SetViewMode(wid, ViewMode::Columns));
    let parent_entries = vec![
        crate::file_utils::inspect_path(&child, false).unwrap(),
        crate::file_utils::inspect_path(&sibling, false).unwrap(),
    ];
    driver.send(Message::StripLoaded {
        win: wid,
        dir: dir.path().to_path_buf(),
        entries: parent_entries,
    });

    driver.send(Message::OpenStripMenu(Box::new(StripMenuTarget {
        win: wid,
        pane: 0,
        dir: dir.path().to_path_buf(),
        item: Some(sibling.clone()),
        at: (20.0, 30.0),
        by_finger: true,
    })));
    driver.with(|app| {
        let win = &app.windows[0];
        assert_eq!(
            win.pane().location,
            Location::Path(dir.path().to_path_buf())
        );
        assert_eq!(win.pane().selected_paths(), vec![sibling.clone()]);
        assert!(matches!(
            &win.context_menu,
            Some(ContextMenu::Item {
                paths,
                by_finger: true,
                ..
            }) if paths == &vec![sibling.clone()]
        ));
    });

    driver.send(Message::OpenStripMenu(Box::new(StripMenuTarget {
        win: wid,
        pane: 0,
        dir: dir.path().to_path_buf(),
        item: None,
        at: (40.0, 50.0),
        by_finger: false,
    })));
    driver.with(|app| {
        assert!(matches!(
            &app.windows[0].context_menu,
            Some(ContextMenu::Background { dir: Some(bg), .. }) if bg == dir.path()
        ));
    });
}

#[test]
fn a_band_chooses_what_it_covers_and_adds_to_what_was_chosen_with_ctrl() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a", "b", "c", "d"]);
    let band = |cells: &[usize], control, ended| {
        Message::BandSelect(
            wid,
            0,
            BandPick {
                cells: cells.to_vec(),
                keys: Modifiers {
                    control,
                    ..Modifiers::default()
                },
                ended,
            },
        )
    };
    driver.send(Message::ItemClick(wid, 0, 3, Modifiers::default()));
    driver.send(band(&[0, 1], false, false));
    assert_eq!(chosen(&mut driver), [0, 1]);
    driver.send(band(&[0], false, true));
    assert_eq!(chosen(&mut driver), [0], "it shrank before it was let go");
    driver.send(band(&[2], true, false));
    assert_eq!(chosen(&mut driver), [0, 2]);
    driver.send(band(&[], true, true));
    assert_eq!(chosen(&mut driver), [0], "what it no longer covers goes");
}

#[test]
fn a_list_column_dragged_by_its_edge_takes_the_width_it_was_dragged_to() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    let mut drag = |drawn: f32, wider: f32, ended: bool| {
        driver.send(Message::ColumnResize(wid, 0, "size", drawn, wider, ended));
        driver.with(|app| app.windows[0].tab().pane().column_widths["size"])
    };
    drag(88.0, 4.0, false);
    assert_eq!(drag(92.0, 30.0, false), 118.0);
    assert_eq!(drag(118.0, 30.0, true), 118.0);
    assert_eq!(drag(118.0, -40.0, false), 78.0, "from where it was");
    drag(78.0, -40.0, true);
    drag(78.0, -100.0, false);
    assert_eq!(drag(48.0, -100.0, true), COLUMN_LEAST);
}

#[test]
fn the_keys_unfold_the_folder_at_the_cursor_and_fold_back_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("x"), "").unwrap();
    crate::prefs::change_views(|v| v.use_tree_view = true);
    let (mut driver, wid) = driven(dir.path(), &["a"]);
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    let unfolded = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| app.windows[0].pane().expanded_dirs.contains(&sub))
    };
    driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
    driver.send(Message::UnfoldAtCursor(wid, 0, true));
    assert!(!unfolded(&mut driver), "a file does not unfold");
    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    driver.send(Message::UnfoldAtCursor(wid, 0, true));
    assert!(unfolded(&mut driver));
    driver.run_until("the folder's files listed", |driver| {
        driver.with(|app| app.windows[0].pane().visible_entries().len() == 3)
    });
    driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
    driver.send(Message::UnfoldAtCursor(wid, 0, false));
    assert!(unfolded(&mut driver), "a file in it goes to the folder");
    assert_eq!(chosen(&mut driver), [0]);
    driver.send(Message::UnfoldAtCursor(wid, 0, false));
    assert!(!unfolded(&mut driver));
}

#[test]
fn noop_drag_band_and_layout_messages_return_false_from_update_changed() {
    let dir = tempfile::tempdir().unwrap();
    let a_path = dir.path().join("a.txt");
    let b_path = dir.path().join("b.txt");
    fs::write(&a_path, b"a").unwrap();
    fs::write(&b_path, b"b").unwrap();
    let entries = vec![
        file_utils::inspect_path(&a_path, false).unwrap(),
        file_utils::inspect_path(&b_path, false).unwrap(),
    ];
    let root = dir.path().to_path_buf();

    let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        let wid = app.windows[0].id;
        app.windows[0].pane_mut().entries = Rc::new(entries);
        app.windows[0].pane_mut().loading = false;

        assert!(!App::update_changed(
            &mut app,
            Message::DragTab(wid, 0, DragPhase::Moved)
        ));
        assert!(!App::update_changed(
            &mut app,
            Message::DragSidebarItem(
                wid,
                SidebarSection::Bookmarks,
                "x".into(),
                0,
                DragPhase::Moved
            )
        ));
        assert!(!App::update_changed(&mut app, Message::TabOver(wid, 0)));
        assert!(!App::update_changed(
            &mut app,
            Message::SidebarItemOver(wid, SidebarSection::Bookmarks, 0)
        ));

        // First SearchFiltersSized records height and redraws; identical or <=0.5px skips.
        assert!(App::update_changed(
            &mut app,
            Message::SearchFiltersSized(wid, 0, 34.0)
        ));
        assert!(!App::update_changed(
            &mut app,
            Message::SearchFiltersSized(wid, 0, 34.2)
        ));
        assert!(App::update_changed(
            &mut app,
            Message::SearchFiltersSized(wid, 0, 68.0)
        ));

        // SplitSized ignores <=0.5px jitter.
        assert!(App::update_changed(
            &mut app,
            Message::SplitSized(wid, 800.0)
        ));
        assert!(!App::update_changed(
            &mut app,
            Message::SplitSized(wid, 800.3)
        ));
        assert!(App::update_changed(
            &mut app,
            Message::SplitSized(wid, 820.0)
        ));

        // EditLeftOut redraws only on state flip.
        assert!(!App::update_changed(
            &mut app,
            Message::EditLeftOut(wid, false)
        ));
        assert!(App::update_changed(
            &mut app,
            Message::EditLeftOut(wid, true)
        ));
        assert!(!App::update_changed(
            &mut app,
            Message::EditLeftOut(wid, true)
        ));

        // BandSelect skips view rebuilds and Rc reallocation when selected indices match.
        assert!(App::update_changed(
            &mut app,
            Message::BandSelect(
                wid,
                0,
                BandPick {
                    cells: vec![0],
                    keys: Modifiers::default(),
                    ended: false,
                },
            )
        ));
        let sel_before = Rc::clone(&app.windows[0].pane().selection);
        assert!(!App::update_changed(
            &mut app,
            Message::BandSelect(
                wid,
                0,
                BandPick {
                    cells: vec![0],
                    keys: Modifiers::default(),
                    ended: false,
                },
            )
        ));
        assert!(Rc::ptr_eq(&app.windows[0].pane().selection, &sel_before));
        assert!(App::update_changed(
            &mut app,
            Message::BandSelect(
                wid,
                0,
                BandPick {
                    cells: vec![0, 1],
                    keys: Modifiers::default(),
                    ended: true,
                },
            )
        ));
        app
    });
}
