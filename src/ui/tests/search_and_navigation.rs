use super::super::*;
use super::{chosen, driven, driven_sized, select_first_two};

#[test]
fn ending_a_search_chooses_the_folder_holding_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("inner.txt"), "").unwrap();
    let (mut driver, wid) = driven(dir.path(), &["inner-top.txt"]);
    let search = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "inner".into()));
        driver.run_until("the search ended", |driver| {
            driver.with(|app| !app.windows[0].pane().searching)
        });
    };
    let chosen_paths = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| app.windows[0].pane().selected_paths())
    };
    search(&mut driver);
    let deep = sub.join("inner.txt");
    let first = driver.with(|app| app.windows[0].pane().visible_entries()[0].path.clone());
    let pick = if first == deep { 0 } else { 1 };
    driver.send(Message::ItemClick(wid, 0, pick, Modifiers::default()));
    assert_eq!(chosen_paths(&driver), [deep]);
    driver.send(Message::ClearSearch(wid));
    assert_eq!(chosen_paths(&driver), [sub], "the folder holding it");
    search(&mut driver);
    let top = dir.path().join("inner-top.txt");
    let pick = driver.with(|app| {
        let pane = app.windows[0].pane();
        pane.visible_entries()
            .iter()
            .position(|e| e.path == top)
            .unwrap()
    });
    // Two presses on one row this close would open it.
    std::thread::sleep(Duration::from_millis(DOUBLE_CLICK_MS as u64 + 50));
    driver.send(Message::ItemClick(wid, 0, pick, Modifiers::default()));
    driver.send(Message::GoBack(wid));
    let (location, open) = driver.with(|app| {
        let pane = app.windows[0].pane();
        (pane.location.clone(), pane.search_open)
    });
    assert_eq!(
        location,
        Location::Path(dir.path().to_path_buf()),
        "Back stays"
    );
    assert!(!open);
    assert_eq!(chosen_paths(&driver), [top], "the result itself");
}

#[test]
fn stopping_a_folder_read_keeps_what_has_come() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("a.txt"), "").unwrap();
    fs::write(sub.join("b.txt"), "").unwrap();
    let (mut driver, wid) = driven(dir.path(), &["top.txt"]);
    let shown = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            let pane = app.windows[0].pane();
            let names: Vec<String> = pane.entries.iter().map(|e| e.name.clone()).collect();
            (names, pane.loading)
        })
    };
    // Queued together with Stop so the fast local read cannot finish before Stop cancels it.
    let next = driver.with(|app| app.windows[0].pane().load_gen) + 1;
    let first = crate::file_utils::inspect_path(&sub.join("a.txt"), false).unwrap();
    let sender = driver.sender();
    sender.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
    sender.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation: next,
        entries: vec![first],
        error: None,
        finished: false,
    });
    sender.send(Message::Stop(wid));
    driver.settle();
    assert_eq!(shown(&driver), (vec!["a.txt".to_owned()], false));
    std::thread::sleep(LIST_HANDOVER * 3);
    driver.settle();
    assert_eq!(shown(&driver), (vec!["a.txt".to_owned()], false));
    sender.send(Message::Navigate(
        wid,
        0,
        Location::Path(dir.path().to_path_buf()),
    ));
    sender.send(Message::Stop(wid));
    driver.settle();
    assert_eq!(
        shown(&driver),
        (Vec::new(), false),
        "none of sub's files stay"
    );
    fs::write(dir.path().join("new.txt"), "").unwrap();
    driver.send(Message::DirWatchedChanged(dir.path().to_path_buf()));
    assert_eq!(shown(&driver), (Vec::new(), false), "changes leave it be");
    driver.send(Message::Reload(wid));
    driver.run_until("the folder read", |driver| !shown(driver).1);
    sender.send(Message::Reload(wid));
    sender.send(Message::Stop(wid));
    driver.settle();
    assert_eq!(
        shown(&driver),
        (
            vec!["sub".to_owned(), "new.txt".to_owned(), "top.txt".to_owned()],
            false
        ),
        "a folder read again stays as it was"
    );
}

#[test]
fn stopping_a_search_keeps_what_it_found() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["notes.txt"]);
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "notes".into()));
    assert!(driver.with(|app| app.windows[0].pane().searching));
    driver.send(Message::Stop(wid));
    std::thread::sleep(crate::search::SEARCH_WAIT * 3);
    driver.settle();
    driver.with(|app| {
        let pane = app.windows[0].pane();
        assert!(!pane.searching);
        assert!(pane.search_open, "the search stays");
        assert_eq!(pane.search_results.as_deref().map(Vec::len), Some(0));
    });
}

#[test]
fn search_results_come_in_the_order_the_list_is_sorted_in() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["b.txt", "a.txt", "c.txt"]);
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, ".txt".into()));
    let generation = driver.with(|app| app.windows[0].pane().search_gen);
    let found =
        |name: &str| crate::file_utils::inspect_path(&dir.path().join(name), false).unwrap();
    let names = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            let pane = app.windows[0].pane();
            (pane.search_results.as_deref().into_iter().flatten())
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        })
    };
    driver.send(Message::SearchLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: vec![found("c.txt"), found("a.txt")],
        finished: false,
    });
    assert_eq!(names(&driver), ["a.txt", "c.txt"]);
    driver.send(Message::SearchLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: vec![found("b.txt")],
        finished: true,
    });
    assert_eq!(
        names(&driver),
        ["a.txt", "b.txt", "c.txt"],
        "a later batch too"
    );
}

#[test]
fn back_brings_a_search_back_and_backspace_returns_to_it() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("inner.txt"), "").unwrap();
    let (mut driver, wid) = driven(dir.path(), &["notes.txt"]);
    let shown = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            let pane = app.windows[0].pane();
            (
                pane.location.clone(),
                pane.search_open.then(|| pane.search.text.clone()),
                pane.search_results.as_deref().map(Vec::len),
            )
        })
    };
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "inner".into()));
    driver.run_until("the search found inner.txt", |driver| {
        shown(driver).2 == Some(1)
    });
    assert_eq!(chosen(&mut driver), [0], "the first result is chosen");
    driver.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
    driver.send(Message::BackOrUp(wid));
    driver.run_until("back at the results, the choice too", |driver| {
        !driver.with(|app| app.windows[0].pane().loading)
    });
    assert_eq!(
        shown(&driver),
        (
            Location::Path(dir.path().to_path_buf()),
            Some("inner".into()),
            Some(1)
        )
    );
    assert_eq!(chosen(&mut driver), [0]);
    fs::write(dir.path().join("sub/inner2.txt"), "").unwrap();
    driver.send(Message::Reload(wid));
    driver.run_until("F5 searched again", |driver| shown(driver).2 == Some(2));
    driver.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
    fs::remove_file(sub.join("inner2.txt")).unwrap();
    driver.send(Message::BackOrUp(wid));
    driver.run_until("what has gone is taken out", |driver| {
        shown(driver).2 == Some(1)
    });
    driver.send(Message::ClearSearch(wid));
    driver.send(Message::Navigate(wid, 0, Location::Path(sub)));
    driver.send(Message::BackOrUp(wid));
    assert_eq!(
        shown(&driver),
        (Location::Path(dir.path().to_path_buf()), None, None),
        "with no search before it, up to the parent"
    );
}

#[test]
fn escape_dismisses_location_editing_and_selection_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["alpha.txt"]);

    driver.send(Message::StartEditLocation(wid));
    driver.send(Message::LocationCompleted(
        wid,
        dir.path().to_string_lossy().into_owned(),
        "/sub".into(),
    ));
    driver.with(|app| {
        let pane = app.win(wid).unwrap().pane();
        assert!(pane.location_editing);
        assert!(pane.location_completion.is_some());
    });
    driver.send(Message::CancelEditLocation(wid));
    driver.with(|app| {
        let pane = app.win(wid).unwrap().pane();
        assert!(!pane.location_editing);
        assert!(pane.location_completion.is_none());
    });

    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.send(Message::EnterSelectionMode(wid));
    driver.with(|app| assert!(app.win(wid).unwrap().pane().selection_mode));
    driver.send(Message::ExitSelectionMode(wid));
    driver.with(|app| {
        let pane = app.win(wid).unwrap().pane();
        assert!(!pane.selection_mode);
        assert!(pane.selection.is_empty());
    });
}

#[test]
fn computer_page_ignores_search_and_virtual_pages_ignore_file_mutations() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["alpha.txt"]);

    driver.send(Message::Navigate(wid, 0, Location::Computer));
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::TypeToSearch(wid, "a".into()));
    driver.with(|app| assert!(!app.win(wid).unwrap().pane().search_open));

    driver.send(Message::Navigate(wid, 0, Location::Network));
    driver.send(Message::VfsDiscoveredRefreshed(vec![
        spiral_vfs_common::DiscoveredEntry {
            id: "nas-smb".into(),
            uri: "smb://nas.local/".into(),
            display_name: "NAS".into(),
            icon_name: "network-server".into(),
            protocol_tag: "SMB".into(),
            is_removable: false,
            bus_device: String::new(),
        },
    ]));
    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenRename(wid));
    driver.send(Message::TrashSelected(wid));
    driver.send(Message::AskDeleteSelected(wid));
    driver.with(|app| assert!(app.win(wid).unwrap().dialog.is_none()));

    let trashed_path = dir.path().join("alpha.txt");
    let entry = crate::file_utils::inspect_path(&trashed_path, false).unwrap();
    let next = driver.with(|app| app.win(wid).unwrap().pane().load_gen) + 1;
    let sender = driver.sender();
    sender.send(Message::Navigate(wid, 0, Location::Trash));
    sender.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation: next,
        entries: vec![entry],
        error: None,
        finished: true,
    });
    driver.settle();
    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenRename(wid));
    driver.with(|app| assert!(app.win(wid).unwrap().dialog.is_none()));
    driver.send(Message::TrashSelected(wid));
    driver.with(|app| {
        assert!(matches!(
            app.win(wid).unwrap().dialog,
            Some(WindowDialog::ConfirmDelete { ref paths })
                if paths == std::slice::from_ref(&trashed_path)
        ));
    });
}

#[test]
fn searching_empty_state_shows_spinner_until_finished() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["alpha.txt"]);

    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "zzz-no-match".into()));
    let generation = driver.with(|app| app.win(wid).unwrap().pane().search_gen);
    driver.send(Message::SearchLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: Vec::new(),
        finished: false,
    });
    assert!(!driver.shows(&tr!("no-results-found")));

    driver.send(Message::SearchLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: Vec::new(),
        finished: true,
    });
    assert!(driver.shows(&tr!("no-results-found")));
}

#[test]
fn streaming_folder_batches_re_scroll_revealed_target_to_sorted_index() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    for i in 0..80 {
        fs::write(sub.join(format!("item_{i:03}.txt")), "x").unwrap();
    }
    let target = sub.join("item_075.txt");
    let early: Vec<_> = (70..80)
        .map(|i| file_utils::inspect_path(&sub.join(format!("item_{i:03}.txt")), false).unwrap())
        .collect();
    let rest: Vec<_> = (0..70)
        .map(|i| file_utils::inspect_path(&sub.join(format!("item_{i:03}.txt")), false).unwrap())
        .collect();

    let generation = 999_u64;
    let sub_loc = Location::Path(sub.clone());
    let mut driver = meridian_toolkit::testing::AppDriver::new(|sender| {
        let mut app = SpiralApp::headless(sender, sub_loc.clone());
        let pane = app.windows[0].pane_mut();
        pane.view_mode = ViewMode::List;
        pane.load_cancel.cancel();
        pane.load_gen = generation;
        pane.loading = true;
        pane.listed = false;
        pane.show_once_read(vec![target.clone()]);
        app
    });
    let wid = driver.with(|app| app.windows[0].id);

    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: early,
        error: None,
        finished: false,
    });
    assert!(driver.with(|app| app.windows[0].pane().reveal));
    assert!(driver.shows("item_075.txt"));

    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: rest,
        error: None,
        finished: true,
    });
    assert!(driver.with(|app| {
        let pane = app.windows[0].pane();
        !pane.reveal
            && pane.selected_paths() == [target.clone()]
            && pane.cursor.as_ref() == Some(&target)
    }));
    assert!(
        driver.shows("item_075.txt"),
        "later batch pushing target down must re-scroll target into sight"
    );
}

#[test]
fn search_and_folder_reads_cancel_on_query_change_tab_close_split_close_or_window_close() {
    use std::sync::atomic::Ordering;
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["alpha.txt", "beta.txt"]);

    // Query change immediately cancels the prior worker flag.
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "alp".into()));
    let first_flag = driver.with(|app| app.win(wid).unwrap().pane().search_cancel.flag());
    assert!(!first_flag.load(Ordering::Relaxed));
    driver.send(Message::SearchInput(wid, "alpha".into()));
    assert!(first_flag.load(Ordering::Relaxed));

    // Closing a split pane cancels its active search and load worker flags.
    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::FocusPane(wid, 1));
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "bet".into()));
    let (split_search, split_load) = driver.with(|app| {
        let p = &app.win(wid).unwrap().tab().panes[1];
        (p.search_cancel.flag(), p.load_cancel.flag())
    });
    assert!(!split_search.load(Ordering::Relaxed));
    driver.send(Message::ToggleSplitPane(wid));
    assert!(split_search.load(Ordering::Relaxed));
    assert!(split_load.load(Ordering::Relaxed));

    // Closing a tab cancels its active search and load worker flags.
    driver.send(Message::NewTab(wid, None));
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "alpha".into()));
    let (tab_search, tab_load) = driver.with(|app| {
        let p = app.win(wid).unwrap().pane();
        (p.search_cancel.flag(), p.load_cancel.flag())
    });
    assert!(!tab_search.load(Ordering::Relaxed));
    driver.send(Message::CloseTab(wid, 1));
    assert!(tab_search.load(Ordering::Relaxed));
    assert!(tab_load.load(Ordering::Relaxed));

    // Closing the window cancels remaining active search and load worker flags.
    driver.send(Message::SearchInput(wid, "beta".into()));
    let (win_search, win_load) = driver.with(|app| {
        let p = app.win(wid).unwrap().pane();
        (p.search_cancel.flag(), p.load_cancel.flag())
    });
    assert!(!win_search.load(Ordering::Relaxed));
    driver.send(Message::CloseWindow(wid));
    assert!(win_search.load(Ordering::Relaxed));
    assert!(win_load.load(Ordering::Relaxed));
}

#[test]
fn fresh_local_window_preloads_initial_entries_before_first_frame() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("alpha.txt"), "a").unwrap();
    fs::write(dir.path().join("beta.txt"), "b").unwrap();

    let root = dir.path().to_path_buf();
    let initial = Rc::new(std::cell::RefCell::new(None));
    let capture = Rc::clone(&initial);
    let driver = meridian_toolkit::testing::AppDriver::new(move |sender| {
        let app = SpiralApp::for_test(sender, Location::Path(root));
        let pane = app.windows[0].pane();
        let names: Vec<String> = pane
            .visible_entries()
            .iter()
            .map(|e| e.name.clone())
            .collect();
        *capture.borrow_mut() = Some((pane.listed, pane.loading, names));
        app
    });
    assert_eq!(
        initial.borrow().clone(),
        Some((true, false, vec!["alpha.txt".into(), "beta.txt".into()])),
        "fresh local window must preload initial entries synchronously before the first frame"
    );
    assert!(driver.shows("alpha.txt"));
    assert!(driver.shows("beta.txt"));
}

#[test]
fn toggle_search_clears_filters_and_restores_exact_y_across_grid_list_and_columns() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 12, 920.0, 440.0);
    let first_path = dir.path().join("item_00.txt");

    // Grid
    select_first_two(&mut driver, wid, 0);
    let grid_before = driver
        .drawn_background_of_key(&first_path)
        .expect("grid tile drawn")
        .rect
        .y;
    driver.send(Message::ToggleSearch(wid));
    let filter_rect = driver
        .drawn_background_of_key("filter-kind")
        .expect("grid filter pill drawn")
        .rect;
    let grid_open = driver
        .drawn_background_of_key(&first_path)
        .expect("grid tile drawn with search open")
        .rect
        .y;
    assert!(grid_open >= filter_rect.y + filter_rect.height - 0.5);
    driver.send(Message::ToggleSearch(wid));
    let grid_closed = driver
        .drawn_background_of_key(&first_path)
        .expect("grid tile drawn after closing search")
        .rect
        .y;
    assert!((grid_closed - grid_before).abs() < 0.5);

    // List
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    let list_before = driver
        .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
        .expect("list row drawn")
        .rect
        .y;
    driver.send(Message::ToggleSearch(wid));
    let list_open = driver
        .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
        .expect("list row drawn with search open")
        .rect
        .y;
    assert!(list_open > list_before + 20.0);
    driver.send(Message::ToggleSearch(wid));
    let list_closed = driver
        .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
        .expect("list row drawn after closing search")
        .rect
        .y;
    assert!((list_closed - list_before).abs() < 0.5);

    // Columns
    driver.send(Message::SetViewMode(wid, ViewMode::Columns));
    let col_before = driver
        .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
        .expect("columns row drawn")
        .rect
        .y;
    driver.send(Message::ToggleSearch(wid));
    let col_open = driver
        .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
        .expect("columns row drawn with search open")
        .rect
        .y;
    assert!(col_open > col_before + 20.0);
    driver.send(Message::ToggleSearch(wid));
    let col_closed = driver
        .drawn_background_of_key(views::list_row_key(wid, 0, &first_path))
        .expect("columns row drawn after closing search")
        .rect
        .y;
    assert!((col_closed - col_before).abs() < 0.5);
}
