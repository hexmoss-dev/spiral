use std::os::fd::AsFd;

use super::*;

/// Each window's tabs, by the folder each shows, and the tab shown.
fn tabs_of(driver: &meridian_toolkit::testing::AppDriver<SpiralApp>) -> Vec<(Vec<String>, usize)> {
    driver.with(|app| {
        (app.windows.iter())
            .map(|w| {
                let tabs = (w.tabs.iter())
                    .map(|tab| tab.pane().location.display_name())
                    .collect();
                (tabs, w.active_tab)
            })
            .collect()
    })
}

/// A driver over a folder holding `first` and `second`, a window with a
/// tab on each and a window with a tab on the folder itself.
fn tabbed(
    dir: &Path,
) -> (
    meridian_toolkit::testing::AppDriver<SpiralApp>,
    WindowId,
    WindowId,
) {
    for name in ["first", "second"] {
        fs::create_dir(dir.join(name)).unwrap();
    }
    let (mut driver, wid) = driven(dir, &[]);
    let at = |name| Some(Location::Path(dir.join(name)));
    driver.send(Message::Navigate(wid, 0, at("first").unwrap()));
    driver.send(Message::NewTab(wid, at("second")));
    driver.send(Message::NewWindow(Some(Location::Path(dir.to_path_buf()))));
    let other = driver.with(|app| app.windows[1].id);
    (driver, wid, other)
}

#[test]
fn a_tab_dragged_moves_along_its_bar_onto_another_window_and_back_when_it_went_nowhere() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let (mut driver, wid, other) = tabbed(dir.path());
    let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
    let before = vec![(names(&["first", "second"]), 1), (names(&[&folder]), 0)];
    assert_eq!(tabs_of(&driver), before);

    driver.send(Message::DragTab(wid, 0, DragPhase::Began));
    driver.send(Message::TabOver(wid, 2));
    assert_eq!(
        tabs_of(&driver),
        [(names(&["second", "first"]), 0), (names(&[&folder]), 0)],
        "after the last tab"
    );
    driver.send(Message::TabOver(wid, 2));
    assert_eq!(
        tabs_of(&driver)[0],
        (names(&["second", "first"]), 0),
        "where it is"
    );
    driver.send(Message::TabOver(other, 0));
    assert_eq!(
        tabs_of(&driver),
        [(names(&["second"]), 0), (names(&["first", &folder]), 0)],
        "on the other window's bar, shown there"
    );
    driver.send(Message::DragTab(wid, 0, DragPhase::Refused));
    assert_eq!(tabs_of(&driver), before, "back where it was");
    driver.with(|app| assert!(app.tab_drag.is_none()));
}

#[test]
fn a_tab_carried_off_every_window_opens_in_one_of_its_own_until_it_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let (mut driver, wid, _) = tabbed(dir.path());
    let names = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();

    driver.send(Message::DragTab(wid, 1, DragPhase::Began));
    driver.send(Message::DetachTab);
    driver.send(Message::DetachTab);
    assert_eq!(
        tabs_of(&driver),
        [
            (names(&["first"]), 0),
            (names(&[&folder]), 0),
            (names(&["second"]), 0)
        ],
        "once, in a window of its own"
    );
    driver.send(Message::TabOver(wid, 0));
    assert_eq!(
        tabs_of(&driver),
        [(names(&["second", "first"]), 0), (names(&[&folder]), 0)],
        "its window gone with it"
    );
    driver.send(Message::DetachTab);
    driver.send(Message::DragTab(wid, 1, DragPhase::Ended));
    assert_eq!(tabs_of(&driver).len(), 3, "left in its window");
    driver.with(|app| assert!(app.tab_drag.is_none()));
}

#[test]
fn reordered_tabs_keep_unique_stable_ids() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid, _) = tabbed(dir.path());
    let ids_before: Vec<u64> =
        driver.with(|app| app.win(wid).unwrap().tabs.iter().map(|t| t.id).collect());
    assert_eq!(ids_before.len(), 2);
    assert_ne!(ids_before[0], ids_before[1]);

    driver.send(Message::DragTab(wid, 0, DragPhase::Began));
    driver.send(Message::TabOver(wid, 2));
    driver.send(Message::DragTab(wid, 0, DragPhase::Ended));
    let ids_after: Vec<u64> =
        driver.with(|app| app.win(wid).unwrap().tabs.iter().map(|t| t.id).collect());
    assert_eq!(ids_after, vec![ids_before[1], ids_before[0]]);
}

#[test]
fn the_tab_overview_goes_to_a_tab_and_opens_another() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["notes.txt"]);
    let state = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            let win = &app.windows[0];
            (
                win.tabs.len(),
                win.active_tab,
                matches!(win.dialog, Some(WindowDialog::TabOverview)),
            )
        })
    };
    driver.send(Message::NewTab(wid, None));
    driver.send(Message::OpenTabOverview(wid));
    assert_eq!(state(&driver), (2, 1, true));
    driver.send(Message::SelectTab(wid, 0));
    assert_eq!(state(&driver), (2, 0, false), "going to a tab closes it");
    driver.send(Message::OpenTabOverview(wid));
    driver.send(Message::CloseTab(wid, 1));
    assert_eq!(state(&driver), (1, 0, true), "closing a tab keeps it open");
    driver.send(Message::NewTab(wid, None));
    assert_eq!(state(&driver), (2, 1, false), "a new tab closes it");
}

#[test]
fn dragging_a_tab_closes_an_open_context_menu() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a"]);
    driver.send(Message::OpenTabMenu(wid, 0, (12.0, 12.0)));
    assert!(driver.with(|app| app.windows[0].context_menu.is_some()));
    driver.send(Message::DragTab(wid, 0, DragPhase::Began));
    assert!(driver.with(|app| app.windows[0].context_menu.is_none()));
}

#[test]
fn window_geometry_persists_unmaximized_size_and_maximized_state() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::WindowChanged {
        win: wid,
        width: 1240.0,
        height: 820.0,
        maximized: false,
        active: true,
    });
    driver.send(Message::WindowChanged {
        win: wid,
        width: 1240.0,
        height: 820.0,
        maximized: true,
        active: true,
    });
    // Maximized resize must not overwrite the restored unmaximized dimensions.
    driver.send(Message::WindowChanged {
        win: wid,
        width: 1920.0,
        height: 1080.0,
        maximized: true,
        active: true,
    });
    driver.send(Message::CloseWindow(wid));
    let wp = crate::prefs::window();
    assert_eq!((wp.width, wp.height, wp.maximized), (1240, 820, true));
}

#[test]
fn split_divider_drag_clamps_and_reverts_on_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::SplitSized(wid, 807.0));
    let drag = |phase, dx| DragStep {
        phase,
        dx,
        dy: 0.0,
        x: 400.0 + dx,
        y: 100.0,
        keys: Modifiers::default(),
    };
    driver.send(Message::DragSplit(wid, drag(DragPhase::Began, 0.0)));
    driver.send(Message::DragSplit(wid, drag(DragPhase::Moved, 200.0)));
    let ratio = driver.with(|app| app.windows[0].tab().split_ratio);
    assert!((ratio - 0.75).abs() < 1e-4, "ratio={ratio}");

    driver.send(Message::DragSplit(wid, drag(DragPhase::Moved, 1000.0)));
    let clamped = driver.with(|app| app.windows[0].tab().split_ratio);
    assert!((clamped - 0.8).abs() < 1e-4, "clamped={clamped}");

    driver.send(Message::DragSplit(wid, drag(DragPhase::Refused, 1000.0)));
    let reverted = driver.with(|app| app.windows[0].tab().split_ratio);
    assert!((reverted - 0.5).abs() < 1e-4, "reverted={reverted}");

    driver.send(Message::DragSplit(wid, drag(DragPhase::Began, 0.0)));
    driver.send(Message::DragSplit(wid, drag(DragPhase::Moved, -100.0)));
    driver.send(Message::DragSplit(wid, drag(DragPhase::Ended, -100.0)));
    let settled = driver.with(|app| app.windows[0].tab().split_ratio);
    assert!((settled - 0.375).abs() < 1e-4, "settled={settled}");
}

#[test]
fn closing_last_tab_persists_window_geometry_and_clears_drags() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    crate::prefs::change_window(|wp| {
        wp.width = 900;
        wp.height = 600;
        wp.maximized = false;
    });
    driver.send(Message::WindowChanged {
        win: wid,
        width: 1180.0,
        height: 760.0,
        maximized: false,
        active: true,
    });
    driver.send(Message::DragSidebarItem(
        wid,
        SidebarSection::Bookmarks,
        "bm".into(),
        0,
        DragPhase::Began,
    ));
    driver.send(Message::CloseTab(wid, 0));

    let wp = crate::prefs::window();
    assert_eq!((wp.width, wp.height), (1180, 760));
    assert!(driver.with(|app| app.sidebar_drag.is_none()));
}

#[test]
fn windows_emits_active_or_newest_window_first_and_scopes_widget_keys() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("alpha.txt");
    fs::write(&file, "a").unwrap();

    let (mut driver, wid1) = driven(dir.path(), &[]);
    driver.send(Message::NewWindow(Some(Location::Path(
        dir.path().to_path_buf(),
    ))));
    let wid2 = driver.with(|app| app.windows[1].id);
    assert_eq!(driver.with(|app| app.active_window), Some(wid2));

    // Newest window is emitted first so Program::present activates it.
    assert_eq!(driver.with(SpiralApp::preferred_window), Some(wid2));

    // Focusing window 1 switches preferred_window back to window 1.
    driver.send(Message::WindowChanged {
        win: wid1,
        width: 900.0,
        height: 600.0,
        maximized: false,
        active: true,
    });
    assert_eq!(driver.with(SpiralApp::preferred_window), Some(wid1));

    // Per-window and per-pane focus keys are distinct across windows and split panes.
    assert_ne!(toolbar::search_bar_key(wid1), toolbar::search_bar_key(wid2));
    assert_ne!(
        toolbar::location_bar_key(wid1),
        toolbar::location_bar_key(wid2)
    );
    assert_ne!(
        views::list::list_row_key(wid1, 0, &file),
        views::list::list_row_key(wid2, 0, &file)
    );
    assert_ne!(
        views::list::list_row_key(wid1, 0, &file),
        views::list::list_row_key(wid1, 1, &file)
    );
}

#[test]
fn close_window_clears_active_drag_marks_for_closed_source_window() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid1) = driven(dir.path(), &["alpha.txt"]);
    driver.send(Message::NewWindow(Some(Location::Path(
        dir.path().to_path_buf(),
    ))));
    let wid2 = driver.with(|app| app.windows[1].id);
    let uri = views::grid::drag_uris_for(
        driver
            .with(|app| app.windows[0].pane().visible_entries().to_vec())
            .as_slice(),
        &meridian_toolkit::Selection::default(),
        0,
    );
    driver.send(Message::DragBegan(wid1, (10.0, 10.0), Rc::from(uri)));
    assert!(!driver.with(|app| app.dragging.is_empty()));

    // Closing an unrelated window preserves active drag marks.
    driver.send(Message::CloseWindow(wid2));
    assert!(!driver.with(|app| app.dragging.is_empty()));

    // Closing the window that started the drag clears dimmed source URIs.
    driver.send(Message::CloseWindow(wid1));
    assert!(driver.with(|app| app.dragging.is_empty()));
}

#[test]
fn toggle_split_pane_focuses_loading_pane_key() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 4, 1000.0, 560.0);
    driver.focus(&tr!("search"));
    assert_eq!(driver.focused().as_deref(), Some(tr!("search").as_str()));
    driver.send(Message::ToggleSplitPane(wid));
    assert_ne!(
        driver.focused().as_deref(),
        Some(tr!("search").as_str()),
        "toggling split view must move focus to the new pane's loading view key"
    );
}

#[test]
fn background_tab_watch_event_defers_reload_until_selected_and_diffs_watches() {
    let active_dir = tempfile::tempdir().unwrap();
    let bg_dir = tempfile::tempdir().unwrap();
    fs::write(active_dir.path().join("stay.txt"), b"stay").unwrap();
    fs::write(bg_dir.path().join("before.txt"), b"before").unwrap();

    let (mut driver, wid) = driven(bg_dir.path(), &["before.txt"]);
    driver.send(Message::NewTab(
        wid,
        Some(Location::Path(active_dir.path().to_path_buf())),
    ));
    driver.run_until("second tab active", |d| {
        d.with(|app| {
            app.windows[0].tabs.len() == 2
                && app.windows[0].active_tab == 1
                && !app.windows[0].pane().loading
        })
    });

    let bg_gen_before = driver.with(|app| app.windows[0].tabs[0].panes[0].load_gen);
    let watcher_fd_before = driver.with(|app| {
        app.dir_watcher
            .as_ref()
            .map(|w| std::os::fd::AsRawFd::as_raw_fd(&w.watch.borrow().as_fd()))
    });
    assert!(
        driver.with(|app| app.watched_dirs().contains(bg_dir.path())),
        "clean background tab starts watched"
    );

    // Write a new file into the background tab's folder and deliver a watch event.
    fs::write(bg_dir.path().join("after.txt"), b"after").unwrap();
    driver.send(Message::DirWatchedChanged(bg_dir.path().to_path_buf()));
    driver.with(|app| {
        let bg_pane = &app.windows[0].tabs[0].panes[0];
        assert!(
            bg_pane.stale,
            "background tab must be marked stale instead of reloading eagerly"
        );
        assert_eq!(
            bg_pane.load_gen, bg_gen_before,
            "background tab must not spawn a folder load while inactive"
        );
        assert!(
            !app.watched_dirs().contains(bg_dir.path()),
            "stale background tab drops its watch until selected"
        );
        let watcher_fd_after = app
            .dir_watcher
            .as_ref()
            .map(|w| std::os::fd::AsRawFd::as_raw_fd(&w.watch.borrow().as_fd()));
        assert_eq!(
            watcher_fd_after, watcher_fd_before,
            "DirWatcher must diff watches on the same inotify fd instead of recreating it"
        );
    });

    // Selecting the stale tab clears stale and reloads the new file.
    driver.send(Message::SelectTab(wid, 0));
    driver.run_until("stale background tab reloaded on selection", |d| {
        d.with(|app| {
            let pane = app.windows[0].pane();
            !pane.loading && !pane.stale && pane.entries.iter().any(|e| e.name == "after.txt")
        })
    });
    assert!(
        driver.with(|app| app.watched_dirs().contains(bg_dir.path())),
        "reselected tab restores directory watch"
    );
}

#[test]
fn stale_background_tab_reloads_when_promoted_by_close_move_or_drag() {
    let make_stale_pair = || {
        let active_dir = tempfile::tempdir().unwrap();
        let bg_dir = tempfile::tempdir().unwrap();
        fs::write(active_dir.path().join("stay.txt"), b"stay").unwrap();
        fs::write(bg_dir.path().join("before.txt"), b"before").unwrap();

        let (mut driver, wid) = driven(bg_dir.path(), &["before.txt"]);
        driver.send(Message::NewTab(
            wid,
            Some(Location::Path(active_dir.path().to_path_buf())),
        ));
        driver.run_until("second tab active", |d| {
            d.with(|app| {
                app.windows[0].tabs.len() == 2
                    && app.windows[0].active_tab == 1
                    && !app.windows[0].pane().loading
            })
        });
        fs::write(bg_dir.path().join("after.txt"), b"after").unwrap();
        driver.send(Message::DirWatchedChanged(bg_dir.path().to_path_buf()));
        assert!(driver.with(|app| app.windows[0].tabs[0].panes[0].stale));
        (driver, wid, active_dir, bg_dir)
    };

    // 1. Closing the active tab promotes the stale background tab.
    {
        let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
        driver.send(Message::CloseTab(wid, 1));
        driver.run_until("close active tab reloads newly active stale tab", |d| {
            d.with(|app| {
                let pane = app.windows[0].pane();
                !pane.loading && !pane.stale && pane.entries.iter().any(|e| e.name == "after.txt")
            })
        });
    }

    // 2. Closing other tabs around the stale background tab promotes it.
    {
        let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
        driver.send(Message::CloseOtherTabs(wid, 0));
        driver.run_until("close other tabs reloads kept stale tab", |d| {
            d.with(|app| {
                let pane = app.windows[0].pane();
                !pane.loading && !pane.stale && pane.entries.iter().any(|e| e.name == "after.txt")
            })
        });
    }

    // 3. Moving the stale background tab to a new window activates it there.
    {
        let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
        driver.send(Message::MoveTabToNewWindow(wid, 0));
        driver.run_until("moving stale tab to new window reloads it", |d| {
            d.with(|app| {
                app.windows.len() == 2 && {
                    let pane = app.windows[1].pane();
                    !pane.loading
                        && !pane.stale
                        && pane.entries.iter().any(|e| e.name == "after.txt")
                }
            })
        });
    }

    // 4. Moving the active tab to a new window exposes the stale tab in the source window.
    {
        let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
        driver.send(Message::MoveTabToNewWindow(wid, 1));
        driver.run_until("moving active tab away reloads exposed stale tab", |d| {
            d.with(|app| {
                app.windows.len() == 2 && {
                    let pane = app.windows[0].pane();
                    !pane.loading
                        && !pane.stale
                        && pane.entries.iter().any(|e| e.name == "after.txt")
                }
            })
        });
    }

    // 5. Dragging a stale background tab across windows promotes it in the destination.
    {
        let (mut driver, wid, _active_dir, _bg_dir) = make_stale_pair();
        let other_dir = tempfile::tempdir().unwrap();
        fs::write(other_dir.path().join("other.txt"), b"other").unwrap();
        driver.send(Message::NewWindow(Some(Location::Path(
            other_dir.path().to_path_buf(),
        ))));
        driver.run_until("second window ready", |d| {
            d.with(|app| app.windows.len() == 2 && !app.windows[1].pane().loading)
        });
        let other_wid = driver.with(|app| app.windows[1].id);
        driver.send(Message::DragTab(wid, 0, DragPhase::Began));
        driver.send(Message::TabOver(other_wid, 0));
        driver.send(Message::DragTab(wid, 0, DragPhase::Ended));
        driver.run_until("dragging stale tab across windows reloads it", |d| {
            d.with(|app| {
                let pane = app.win(other_wid).unwrap().pane();
                !pane.loading && !pane.stale && pane.entries.iter().any(|e| e.name == "after.txt")
            })
        });
    }
}

#[test]
fn inactive_columns_tab_watches_strip_columns_and_syncs_after_tab_over() {
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("child");
    let leaf = child.join("leaf");
    let other = tempfile::tempdir().unwrap();
    fs::create_dir_all(&leaf).unwrap();
    fs::write(child.join("inside.txt"), b"inside").unwrap();
    fs::write(leaf.join("deep.txt"), b"deep").unwrap();
    fs::write(other.path().join("other.txt"), b"other").unwrap();

    let (mut driver, wid) = driven(&child, &["inside.txt"]);
    driver.send(Message::SetViewMode(wid, ViewMode::Columns));
    driver.run_until("columns strip loaded", |d| {
        d.with(|app| {
            let pane = app.windows[0].pane();
            pane.strip
                .iter()
                .any(|col| col.dir == root.path() && col.entries.is_some())
                && pane.strip.iter().all(|col| col.entries.is_some())
        })
    });
    // Select the child folder `leaf` so `strip_next` populates.
    let leaf_idx = driver.with(|app| {
        app.windows[0]
            .pane()
            .entries
            .iter()
            .position(|e| e.path == leaf)
            .expect("leaf entry")
    });
    driver.send(Message::Step(wid, 0, leaf_idx, Modifiers::default()));
    driver.run_until("strip_next loaded", |d| {
        d.with(|app| {
            app.windows[0]
                .pane()
                .strip_next
                .as_ref()
                .is_some_and(|col| col.dir == leaf && col.entries.is_some())
        })
    });

    // Open a second tab so the Columns tab moves to the background.
    driver.send(Message::NewTab(
        wid,
        Some(Location::Path(other.path().to_path_buf())),
    ));
    driver.run_until("second tab active", |d| {
        d.with(|app| app.windows[0].active_tab == 1 && !app.windows[0].pane().loading)
    });
    let sibling_churn = tempfile::tempdir().unwrap();
    drop(sibling_churn);
    driver.send(Message::Noop);
    driver.with(|app| {
        let watched = app.watched_dirs();
        assert!(
            watched.contains(root.path()),
            "inactive Columns tab must watch parent strip column"
        );
        assert!(
            watched.contains(&leaf),
            "inactive Columns tab must watch child strip_next column"
        );
    });

    // Editing the child column marks the background Columns tab stale and drops its watches.
    fs::write(leaf.join("added.txt"), b"added").unwrap();
    driver.send(Message::DirWatchedChanged(leaf.clone()));
    driver.with(|app| {
        assert!(app.windows[0].tabs[0].panes[0].stale);
        assert!(!app.watched_dirs().contains(&leaf));
    });

    // Dragging the stale Columns tab via TabOver in update_changed reloads and syncs watches.
    driver.send(Message::NewWindow(Some(Location::Path(
        other.path().to_path_buf(),
    ))));
    driver.run_until("second window ready", |d| {
        d.with(|app| app.windows.len() == 2 && !app.windows[1].pane().loading)
    });
    let other_wid = driver.with(|app| app.windows[1].id);
    driver.send(Message::DragTab(wid, 0, DragPhase::Began));
    driver.send(Message::TabOver(other_wid, 0));
    driver.send(Message::DragTab(wid, 0, DragPhase::Ended));
    driver.run_until(
        "TabOver syncs strips and watched dirs after cross-window move",
        |d| {
            d.with(|app| {
                let pane = app.win(other_wid).unwrap().pane();
                !pane.loading
                    && !pane.stale
                    && app.watched_dirs().contains(&child)
                    && app
                        .dir_watcher
                        .as_ref()
                        .is_some_and(|w| w.dirs.contains(&child))
            })
        },
    );
}

#[test]
fn refused_tab_drag_does_not_panic_when_source_window_tabs_are_empty() {
    let dir = tempfile::tempdir().unwrap();
    let (driver, _) = driven(dir.path(), &[]);
    let mut app = SpiralApp::for_test(driver.sender(), Location::Path(dir.path().to_path_buf()));
    let wid = app.windows[0].id;
    meridian_toolkit::App::update(&mut app, Message::DragTab(wid, 0, DragPhase::Began));
    app.windows[0].tabs.clear();
    meridian_toolkit::App::update(&mut app, Message::DragTab(wid, 0, DragPhase::Refused));
    assert!(app.tab_drag.is_none());
    assert_eq!(app.windows[0].active_tab, 0);
}

#[test]
fn dir_watcher_coalesces_burst_writes_into_bounded_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, _wid) = driven(dir.path(), &["seed.txt"]);
    let sender = driver.sender();
    let watched_path = dir.path().to_path_buf();
    let mut watcher = crate::ui::loading::DirWatcher::new(Some(sender))
        .expect("inotify watcher available in test");
    watcher.sync(std::collections::BTreeSet::from([watched_path]));

    let reads_before = driver.with(|app| app.folder_reads);
    let writer_dir = dir.path().to_path_buf();
    let writer = std::thread::spawn(move || {
        for idx in 0..12 {
            fs::write(writer_dir.join(format!("burst-{idx}.txt")), b"x").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });

    driver.run_until("final burst file appears in pane", |d| {
        d.with(|app| {
            let pane = app.windows[0].pane();
            !pane.loading && pane.entries.iter().any(|e| e.name == "burst-11.txt")
        })
    });
    writer.join().unwrap();
    drop(watcher);

    let reloads = driver.with(|app| app.folder_reads) - reads_before;
    assert!(
        reloads <= 3,
        "12 writes within 60ms must coalesce into at most 3 reloads, got {reloads}"
    );
}

#[test]
fn switching_tabs_preserves_scroll_position_in_grid_list_and_columns_views() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    for idx in 0..80 {
        fs::write(dir.path().join(format!("file-{idx:02}.txt")), b"x").unwrap();
    }
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::NewTab(
        wid,
        Some(Location::Path(other.path().to_path_buf())),
    ));
    driver.run_until("second tab loaded", |d| {
        d.with(|app| !app.windows[0].pane().loading)
    });
    driver.send(Message::SelectTab(wid, 0));

    for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
        driver.send(Message::SetViewMode(wid, mode));
        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        assert!(
            driver.shows("file-00.txt"),
            "{mode:?}: file-00.txt must start visible at top"
        );
        driver.scroll_in("file-00.txt", 900.0);
        let scrolled_y = driver.with(|app| app.windows[0].pane().scroll.y);
        assert!(
            !driver.shows("file-00.txt"),
            "{mode:?}: scrolling down must move file-00.txt out of view (scroll_y={scrolled_y})"
        );
        let visible_mid = (0..80)
            .map(|idx| format!("file-{idx:02}.txt"))
            .find(|name| driver.shows(name))
            .unwrap_or_else(|| {
                panic!("{mode:?}: expected a scrolled-to file in view (scroll_y={scrolled_y})")
            });

        driver.send(Message::SelectTab(wid, 1));
        driver.send(Message::SelectTab(wid, 0));
        assert!(
            !driver.shows("file-00.txt") && driver.shows(&visible_mid),
            "{mode:?}: returning to tab must preserve scroll position (kept {visible_mid} visible, file-00 hidden)"
        );
        if matches!(mode, ViewMode::Grid | ViewMode::List) {
            let restored_y = driver.with(|app| app.windows[0].pane().scroll.y);
            assert!(
                (restored_y - scrolled_y).abs() < 1.0,
                "{mode:?}: returning to tab must restore offset {scrolled_y}, got {restored_y}"
            );
        }

        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        assert!(
            driver.shows("file-00.txt"),
            "{mode:?}: stepping cursor after tab restore must reveal file-00.txt again"
        );
    }
}

fn synthetic_computer_devices(count: usize) -> Vec<disks::DiskDevice> {
    (0..count)
        .map(|idx| disks::DiskDevice {
            id: format!("vol-{idx:02}"),
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name: format!("Drive Volume {idx:02}"),
            mount_point: Some(PathBuf::from(format!("/mnt/vol-{idx:02}"))),
            device_path: Some(format!("/dev/vol-{idx:02}")),
            fs_type: "ext4".to_owned(),
            icon_name: "drive-harddisk".to_owned(),
            group: disks::DeviceGroup::Local,
            is_system: idx == 0,
            is_mounted: true,
            is_encrypted: false,
            can_eject: false,
            ejectable: false,
            can_power_off: false,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: Some(120 << 30),
            total_bytes: Some(512 << 30),
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        })
        .collect()
}

#[test]
fn switching_tabs_preserves_computer_scroll_and_isolates_computer_tabs() {
    let mut driver = meridian_toolkit::testing::AppDriver::with_size(640.0, 320.0, |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Computer);
        app.devices = Rc::new(synthetic_computer_devices(24));
        app
    });
    let wid = driver.with(|app| app.windows[0].id);
    driver.send(Message::NewTab(wid, Some(Location::Computer)));
    driver.send(Message::SelectTab(wid, 0));

    driver.scroll(480.0);
    let scrolled_y = driver.with(|app| app.windows[0].tabs[0].pane().scroll.y);
    assert!(
        scrolled_y > 100.0,
        "scrolling Computer tab 0 must record non-zero scroll offset, got {scrolled_y}"
    );

    driver.send(Message::SelectTab(wid, 1));
    assert!(
        driver.with(|app| app.windows[0].tabs[1].pane().scroll.y) < 1.0,
        "second Computer tab must start at its own top scroll position"
    );

    driver.send(Message::SelectTab(wid, 0));
    let restored_y = driver.with(|app| app.windows[0].tabs[0].pane().scroll.y);
    assert!(
        (restored_y - scrolled_y).abs() < 1.0,
        "returning to Computer tab 0 must restore offset {scrolled_y}, got {restored_y}"
    );
}

#[test]
fn scroll_offset_messages_skip_update_changed_rebuilds() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root.clone()));
        let wid = app.windows[0].id;
        assert!(!App::update_changed(
            &mut app,
            Message::PaneScrolled(wid, 0, 240.0)
        ));
        assert!(!App::update_changed(
            &mut app,
            Message::StripScrolled(wid, 0, 120.0)
        ));
        assert!(!App::update_changed(
            &mut app,
            Message::StripColumnScrolled(wid, 0, root.clone(), 80.0)
        ));
        let scroll = &app.windows[0].pane().scroll;
        assert!((scroll.y - 240.0).abs() < f32::EPSILON);
        assert!((scroll.strip_x - 120.0).abs() < f32::EPSILON);
        assert_eq!(scroll.strip_columns.get(&root), Some(&80.0));
        app
    });
}
