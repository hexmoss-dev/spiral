use super::*;
use crate::ui::state::Dropped;
use meridian_toolkit::DropAction;

#[test]
fn sidebar_tag_live_shuffle_commits_on_slot_drop_and_reverts_on_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    let initial: Vec<String> = crate::tags::all().into_iter().map(|t| t.name).collect();
    assert!(initial.len() >= 3);
    let first = initial[0].clone();

    // Live drag updates preview slot without mutating stored tag order.
    driver.send(Message::DragSidebarItem(
        wid,
        SidebarSection::Tags,
        first.clone(),
        0,
        DragPhase::Began,
    ));
    driver.send(Message::SidebarItemOver(wid, SidebarSection::Tags, 3));
    driver.with(|app| {
        let drag = app.sidebar_drag.as_ref().expect("active sidebar drag");
        assert_eq!(drag.item, first);
        assert_eq!(drag.at, 2);
    });
    assert_eq!(
        crate::tags::all()
            .into_iter()
            .map(|t| t.name)
            .collect::<Vec<_>>(),
        initial,
        "live preview must not persist before drop"
    );

    // Refusal clears drag state without persisting.
    driver.send(Message::DragSidebarItem(
        wid,
        SidebarSection::Tags,
        first.clone(),
        0,
        DragPhase::Refused,
    ));
    driver.with(|app| assert!(app.sidebar_drag.is_none()));
    assert_eq!(
        crate::tags::all()
            .into_iter()
            .map(|t| t.name)
            .collect::<Vec<_>>(),
        initial
    );

    // Dragging again and dropping onto the recessed slot commits the preview position.
    driver.send(Message::DragSidebarItem(
        wid,
        SidebarSection::Tags,
        first.clone(),
        0,
        DragPhase::Began,
    ));
    driver.send(Message::SidebarItemOver(wid, SidebarSection::Tags, 3));
    driver.send(Message::DropSidebarItem(
        wid,
        SidebarSection::Tags,
        None,
        None,
    ));
    driver.with(|app| assert!(app.sidebar_drag.is_none()));
    let after: Vec<String> = crate::tags::all().into_iter().map(|t| t.name).collect();
    assert_eq!(after[0], initial[1]);
    assert_eq!(after[1], initial[2]);
    assert_eq!(after[2], first);
}

#[test]
fn a_picture_set_as_a_folder_s_icon_shows_in_its_place_until_it_is_reset() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let picture = dir.path().join("picture.png");
    let (mut driver, wid) = driven(dir.path(), &["picture.png"]);
    let shown = {
        let folder = folder.clone();
        move |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
            driver.with(|app| {
                let pane = app.windows[0].pane();
                let listed = (pane.visible_entries().iter())
                    .find(|entry| entry.path == folder)
                    .and_then(|entry| entry.thumbnail.clone());
                let properties = match &app.windows[0].dialog {
                    Some(WindowDialog::Properties { entry, .. }) => entry.thumbnail.clone(),
                    _ => None,
                };
                (listed, properties)
            })
        }
    };
    let entry = driver.with(|app| {
        (app.windows[0].pane().visible_entries().iter())
            .find(|entry| entry.path == folder)
            .cloned()
    });
    driver.send(Message::OpenProperties(wid, entry.map(Box::new)));
    assert_eq!(shown(&driver), (None, None));

    driver.send(Message::SetIcon(wid, folder.clone(), Some(picture.clone())));
    driver.run_until("the icon set", |driver| shown(driver).0.is_some());
    assert_eq!(shown(&driver), (Some(picture.clone()), Some(picture)));
    driver.send(Message::SetIcon(wid, folder.clone(), None));
    driver.run_until("the icon reset", |driver| shown(driver) == (None, None));

    driver.send(Message::SetIcon(wid, dir.path().join("gone"), None));
    driver.run_until("the failure told", |driver| {
        driver.with(|app| app.windows[0].toast.is_some())
    });
}

#[test]
fn a_drop_that_asks_offers_the_choice_and_one_held_to_copy_copies() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a"]);
    let (a, dest) = (dir.path().join("a"), dir.path().join("dest"));
    fs::create_dir(&dest).unwrap();
    let dropped = |action| {
        Message::DropFiles(Box::new(Dropped {
            win: wid,
            dest: Location::Path(dest.clone()),
            uris: vec![uri_of_path(&a)],
            action,
            at: (10.0, 20.0),
        }))
    };
    let jobs = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            app.jobs
                .jobs()
                .into_iter()
                .map(|job| job.description)
                .collect::<Vec<_>>()
        })
    };
    driver.send(dropped(DropAction::Ask));
    let asked = driver.with(|app| match &app.windows[0].context_menu {
        Some(ContextMenu::Drop { sources, at, .. }) => (sources.clone(), *at),
        _ => (Vec::new(), (0.0, 0.0)),
    });
    assert_eq!(asked, (vec![a.clone()], (10.0, 20.0)));
    assert_eq!(
        jobs(&mut driver),
        Vec::<String>::new(),
        "nothing done before the answer"
    );
    driver.send(Message::DropAs(
        wid,
        dest.clone(),
        vec![a.clone()],
        DropChoice::Link,
    ));
    assert!(driver.with(|app| app.windows[0].context_menu.is_none()));
    assert_eq!(jobs(&mut driver), ["Creating link to “a”"]);
    driver.send(dropped(DropAction::Copy));
    assert_eq!(jobs(&mut driver)[1], "Copying “a” to “dest”");
}

#[test]
fn files_dropped_on_a_folder_from_elsewhere_are_taken_there() {
    let dir = tempfile::tempdir().unwrap();
    let away = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("dest")).unwrap();
    let a = away.path().join("a");
    fs::write(&a, "").unwrap();
    let (mut driver, _) = driven(dir.path(), &[]);
    driver.drop_files("dest", &[&uri_of_path(&a)]);
    let taken = driver.with(|app| {
        let asked = matches!(
            &app.windows[0].context_menu,
            Some(ContextMenu::Drop { sources, .. }) if *sources == [a.clone()]
        );
        let copied = app
            .jobs
            .jobs()
            .into_iter()
            .any(|job| job.description == "Copying “a” to “dest”");
        asked || copied
    });
    assert!(taken, "the drop was asked about or copied");
}

#[test]
fn files_pasted_become_the_cursor_once_listed_and_a_reload_leaves_it() {
    let dir = tempfile::tempdir().unwrap();
    let away = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..40).map(|n| format!("f{n:02}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (mut driver, wid) = driven(dir.path(), &names);
    let pasted = away.path().join("zz");
    fs::write(&pasted, "").unwrap();
    let landed = dir.path().join("zz");
    let shown = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| {
            let pane = app.windows[0].pane();
            (pane.cursor.clone(), pane.stepped, pane.selected_paths())
        })
    };
    let before = shown(&driver).1;
    driver.send(Message::ClipboardFilesReady(
        wid,
        Pasting::Here,
        Some(meridian_toolkit::ClipboardFiles {
            uris: vec![uri_of_path(&pasted)],
            cut: false,
        }),
    ));
    // What the running program's task hands over from the jobs.
    let events = driver.with(|app| app.jobs.receiver());
    let sender = driver.sender();
    driver.run_until("the pasted file chosen", |driver| {
        while let Ok(event) = events.try_recv() {
            sender.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(event)))));
        }
        shown(driver).2 == [landed.clone()]
    });
    let (cursor, stepped, _) = shown(&driver);
    assert_eq!(cursor, Some(landed.clone()));
    assert_eq!(stepped, before + 1, "brought into sight once");
    driver.send(Message::Reload(wid));
    driver.run_until("the folder read again", |driver| {
        driver.with(|app| !app.windows[0].pane().loading)
    });
    assert_eq!(
        shown(&driver),
        (Some(landed.clone()), before + 1, vec![landed])
    );
}

#[test]
fn files_cut_stay_dimmed_until_the_clipboard_takes_others() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a", "b"]);
    driver.send(Message::ItemClick(wid, 0, 1, Modifiers::default()));
    driver.send(Message::CutSelected(wid));
    let cut = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>| {
        driver.with(|app| app.cut.iter().cloned().collect::<Vec<_>>())
    };
    assert_eq!(cut(&mut driver), [uri_of_path(&dir.path().join("b"))]);
    driver.send(Message::CopySelected(wid));
    assert_eq!(cut(&mut driver), Vec::<String>::new(), "copied, not cut");
    driver.send(Message::CutSelected(wid));
    driver.send(Message::ClipboardFilesLost);
    assert_eq!(cut(&mut driver), Vec::<String>::new());
}

#[test]
fn navigation_selection_and_rename_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("docs");
    fs::create_dir(&sub).unwrap();
    fs::write(dir.path().join("notes.txt"), "hi").unwrap();

    let root = dir.path().to_path_buf();
    let mut driver = meridian_toolkit::testing::Driver::new(move |sender| {
        SpiralApp::for_test(sender, Location::Path(root))
    });
    let wid = driver.with(|app| app.windows[0].id);
    let listing = crate::folder::load(
        &Location::Path(dir.path().to_path_buf()),
        false,
        SortKey::Name,
        false,
    );
    let load_gen = driver.with(|app| app.windows[0].pane().load_gen);
    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation: load_gen,
        entries: listing.entries,
        error: None,
        finished: true,
    });
    assert_eq!(driver.with(|app| app.windows[0].pane().entries.len()), 2);

    driver.send(Message::SelectAll(wid));
    assert_eq!(driver.with(|app| app.windows[0].pane().selection.len()), 2);

    driver.send(Message::ItemClick(wid, 0, 1, Modifiers::default()));
    driver.send(Message::OpenRename(wid));
    assert!(driver.with(|app| matches!(app.windows[0].dialog, Some(WindowDialog::Rename { .. }))));

    driver.send(Message::RenameInput(wid, "renamed.txt".into()));
    driver.send(Message::ConfirmRename(wid));
    driver.run_until("the file renamed", |_| {
        dir.path().join("renamed.txt").exists()
    });
    assert!(!dir.path().join("notes.txt").exists());
}

#[test]
fn a_tag_put_on_files_takes_another_s_place_and_comes_off_them_all() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a", "b"]);
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    let (red, blue) = (
        crate::tags::color_name("red"),
        crate::tags::color_name("blue"),
    );
    let carrying = |name: &str| crate::tags::carriers(name).0;
    driver.send(Message::TagFiles(
        wid,
        vec![a.clone(), b.clone()],
        red.clone(),
        true,
    ));
    driver.run_until("both files tagged", |_| carrying(&red).len() == 2);
    assert_eq!(crate::tags::read_xattr(&a), [red.as_str()]);
    driver.send(Message::TagFiles(wid, vec![a.clone()], blue.clone(), true));
    driver.run_until("the other tag on one", |_| carrying(&blue).len() == 1);
    assert_eq!(crate::tags::read_xattr(&a), [blue.as_str()]);
    assert_eq!(carrying(&red), [b.as_path()]);
    driver.send(Message::TagFiles(
        wid,
        vec![a.clone(), b.clone()],
        blue.clone(),
        false,
    ));
    driver.run_until("the tag taken off", |_| carrying(&blue).is_empty());
    assert_eq!(crate::tags::read_xattr(&a), Vec::<String>::new());
    assert_eq!(crate::tags::read_xattr(&b), [red]);
}

#[test]
fn a_tag_removed_renamed_or_recoloured_goes_with_the_files_it_is_on() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["a"]);
    let a = dir.path().join("a");
    let red = crate::tags::color_name("red");
    driver.send(Message::TagFiles(wid, vec![a.clone()], red.clone(), true));
    driver.run_until("tagged", |_| !crate::tags::carriers(&red).0.is_empty());
    driver.send(Message::AskRemoveTag(wid, red.clone()));
    assert!(driver.with(|app| matches!(
        app.windows[0].dialog,
        Some(WindowDialog::RemoveTag { carriers: 1, .. })
    )));
    driver.send(Message::ConfirmRemoveTag(wid));
    driver.run_until("the tag removed", |_| !crate::tags::exists(&red));
    assert_eq!(crate::tags::read_xattr(&a), Vec::<String>::new());

    driver.send(Message::OpenNewTag(wid));
    driver.send(Message::NewTagInput(wid, " Work ".into()));
    driver.send(Message::ConfirmNewTag(wid));
    assert!(!crate::tags::exists("Work"), "a tag waits for its colour");
    driver.send(Message::OpenTagColour(wid, None));
    driver.send(Message::TagColourPicked(wid, 0x12_3456));
    driver.send(Message::ConfirmNewTag(wid));
    assert_eq!(crate::tags::color_of("Work").as_deref(), Some("#123456"));

    driver.send(Message::TagFiles(wid, vec![a.clone()], "Work".into(), true));
    driver.run_until("tagged Work", |_| {
        !crate::tags::carriers("Work").0.is_empty()
    });
    driver.send(Message::Navigate(wid, 0, Location::Tag("Work".into())));
    driver.send(Message::OpenRenamePlace(
        wid,
        NamedPlace::Tag("Work".into()),
    ));
    driver.send(Message::RenamePlaceInput(wid, "Jobs".into()));
    driver.send(Message::ConfirmRenamePlace(wid));
    driver.run_until("renamed", |_| crate::tags::exists("Jobs"));
    assert_eq!(crate::tags::read_xattr(&a), ["Jobs"]);
    assert_eq!(crate::tags::carriers("Jobs").0, [a]);
    assert_eq!(
        driver.with(|app| app.windows[0].pane().location.clone()),
        Location::Tag("Jobs".into())
    );
    driver.send(Message::SetTagColour(wid, "Jobs".into(), "green".into()));
    assert_eq!(crate::tags::color_of("Jobs").as_deref(), Some("green"));
}

#[test]
fn files_dropped_on_a_step_of_the_path_are_taken_to_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let away = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let a = away.path().join("a");
    fs::write(&a, "").unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::Navigate(wid, 0, Location::Path(sub)));
    let folder = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    driver.drop_files(&folder, &[&uri_of_path(&a)]);
    let taken = driver.with(|app| {
        let asked = matches!(
            &app.windows[0].context_menu,
            Some(ContextMenu::Drop { sources, dest, .. })
                if *sources == [a.clone()] && dest == dir.path()
        );
        let copied = app
            .jobs
            .jobs()
            .into_iter()
            .any(|job| job.description == format!("Copying “a” to “{folder}”"));
        asked || copied
    });
    assert!(taken, "the drop was asked about or copied");
}

#[test]
fn files_dropped_on_a_tag_in_the_sidebar_are_given_it() {
    crate::prefs::change_views(|views| views.use_tags = true);
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, _) = driven(dir.path(), &["a"]);
    let a = dir.path().join("a");
    let blue = crate::tags::color_name("blue");
    driver.drop_files(&blue, &[&meridian_desktop::exec::uri_of_path(&a)]);
    driver.run_until("tagged", |_| !crate::tags::carriers(&blue).0.is_empty());
    assert_eq!(crate::tags::read_xattr(&a), [blue]);
}

#[test]
fn a_bookmark_dragged_onto_another_goes_before_or_after_it_by_the_half_let_go_on() {
    let dir = tempfile::tempdir().unwrap();
    let away = tempfile::tempdir().unwrap();
    let places = ["alpha", "beta", "gamma"].map(|name| {
        let path = away.path().join(name);
        fs::create_dir(&path).unwrap();
        let place = Location::Path(path);
        crate::bookmarks::add(&place);
        place
    });
    let (mut driver, _) = driven(dir.path(), &[]);
    let order = || -> Vec<Location> {
        crate::bookmarks::load()
            .into_iter()
            .map(|(place, _)| place)
            .collect()
    };
    let [alpha, beta, gamma] = places;
    driver.drop_text("gamma", &alpha.to_uri(), (0.5, 0.75));
    assert_eq!(order(), [beta.clone(), gamma.clone(), alpha.clone()]);
    driver.drop_text("beta", &alpha.to_uri(), (0.5, 0.25));
    assert_eq!(order(), [alpha, beta, gamma]);
}

#[test]
fn a_tag_dragged_onto_another_goes_before_or_after_it() {
    crate::prefs::change_views(|views| views.use_tags = true);
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, _) = driven(dir.path(), &[]);
    let names = || -> Vec<String> { crate::tags::all().into_iter().map(|tag| tag.name).collect() };
    let before = names();
    let (first, last) = (&before[0], &before[before.len() - 1]);
    let key = Location::Tag(first.clone()).to_uri();
    driver.drop_text(last, &key, (0.5, 0.75));
    let mut moved = before.clone();
    let tag = moved.remove(0);
    moved.push(tag);
    assert_eq!(names(), moved);
}

#[test]
fn a_bookmark_renamed_shows_its_label_until_the_label_is_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    let place = Location::Path(dir.path().to_path_buf());
    crate::bookmarks::add(&place);
    let label = || {
        crate::bookmarks::load()
            .into_iter()
            .find(|(l, _)| *l == place)
            .and_then(|(_, label)| label)
    };
    let rename = |driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>, to: &str| {
        driver.send(Message::OpenRenamePlace(
            wid,
            NamedPlace::Bookmark(place.clone()),
        ));
        driver.send(Message::RenamePlaceInput(wid, to.into()));
        driver.send(Message::ConfirmRenamePlace(wid));
    };
    rename(&mut driver, "Work");
    assert_eq!(label().as_deref(), Some("Work"));
    rename(&mut driver, " ");
    assert_eq!(label(), None);
}

#[test]
fn a_picture_pasted_is_saved_into_the_folder_as_a_file_of_its_type() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["Pasted Image.jpg"]);
    let picture = |mime: &str| meridian_toolkit::ClipboardImage {
        mime: mime.to_owned(),
        bytes: b"pixels".to_vec(),
    };
    driver.send(Message::ClipboardImageReady(
        wid,
        dir.path().to_path_buf(),
        Some(picture("image/jpeg")),
    ));
    let saved = dir.path().join(format!("{} (2).jpg", tr!("pasted-image")));
    driver.run_until("the picture saved", |_| saved.exists());
    assert_eq!(fs::read(&saved).unwrap(), b"pixels");
    assert_eq!(crate::ops::walk::image_extension("image/svg+xml"), "svg");
    assert_eq!(crate::ops::walk::image_extension("image/png"), "png");
}

#[test]
fn starring_updates_search_results_and_entries() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["alpha.txt", "beta.txt"]);
    let target = dir.path().join("alpha.txt");
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "alpha".into()));
    driver.run_until("search result listed", |d| {
        d.with(|app| {
            app.windows[0]
                .pane()
                .search_results
                .as_deref()
                .is_some_and(|r| r.len() == 1)
        })
    });
    driver.send(Message::ToggleStar(wid, target.clone()));
    let (in_entries, in_search) = driver.with(|app| {
        let pane = app.windows[0].pane();
        let e = pane
            .entries
            .iter()
            .find(|e| e.path == target)
            .is_some_and(|e| e.is_starred);
        let s = pane
            .search_results
            .as_deref()
            .and_then(|r| r.iter().find(|e| e.path == target))
            .is_some_and(|e| e.is_starred);
        (e, s)
    });
    assert!(
        in_entries && in_search,
        "star must update both entries and search results"
    );
    // Restore starred state so test leaves no side effect.
    driver.send(Message::ToggleStar(wid, target));
}

#[test]
fn starring_in_one_window_reloads_favorites_in_another_and_keeps_its_menu() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.txt");
    fs::write(&file, "hi").unwrap();
    crate::starred::set_starred(&file, false);

    let (mut driver, wid1) = driven(dir.path(), &[]);
    driver.send(Message::NewWindow(Some(Location::Favorites)));
    let wid2 = driver.with(|app| app.windows[1].id);
    driver.run_until("second window loaded favorites", |d| {
        d.with(|app| !app.win(wid2).unwrap().pane().loading)
    });
    driver.send(Message::OpenSidebarEmptyMenu(wid2, (20.0, 20.0)));
    assert!(driver.with(|app| app.win(wid2).unwrap().context_menu.is_some()));

    driver.send(Message::ToggleStar(wid1, file.clone()));
    let menu_kept = driver.with(|app| app.win(wid2).unwrap().context_menu.is_some());
    if menu_kept {
        driver.run_until("favorites window reloaded with starred file", |d| {
            d.with(|app| {
                let pane = app.win(wid2).unwrap().pane();
                !pane.loading && pane.entries.iter().any(|e| e.path == file)
            })
        });
    }
    crate::starred::set_starred(&file, false);
    assert!(
        menu_kept,
        "starring in window 1 must not close window 2's context menu"
    );
}

#[test]
fn reorder_target_handles_noop_missing_and_end_of_list() {
    let items = ["a", "b", "c"];
    assert_eq!(reorder_target(&items, &"missing", 0), None);
    assert_eq!(reorder_target(&items, &"a", 0), None);
    assert_eq!(reorder_target(&items, &"a", 1), Some((&"c", false)));
    assert_eq!(reorder_target(&items, &"a", 2), Some((&"c", true)));
    assert_eq!(reorder_target(&items, &"c", 0), Some((&"a", false)));
}

#[test]
fn confirm_empty_trash_dispatches_off_thread_empty_trash_job() {
    let dir = tempfile::tempdir().unwrap();
    let trash = dir.path().join("Trash");
    let files_dir = trash.join("files");
    let info_dir = trash.join("info");
    fs::create_dir_all(&files_dir).unwrap();
    fs::create_dir_all(&info_dir).unwrap();
    fs::write(files_dir.join("old.txt"), "old").unwrap();
    fs::write(files_dir.join(".dot"), "hidden").unwrap();
    fs::write(info_dir.join("old.txt.trashinfo"), "[Trash Info]").unwrap();
    fs::write(info_dir.join(".dot.trashinfo"), "[Trash Info]").unwrap();

    let (driver, _) = driven(dir.path(), &[]);
    let mut app = SpiralApp::for_test(driver.sender(), Location::Path(dir.path().to_path_buf()));
    let wid = app.windows[0].id;
    app.windows[0].dialog = Some(WindowDialog::ConfirmEmptyTrash);
    app.start_empty_trash(wid, Some(vec![trash]));

    assert!(app.windows[0].dialog.is_none());
    let descriptions: Vec<String> = app
        .jobs
        .jobs()
        .into_iter()
        .map(|job| job.description)
        .collect();
    assert_eq!(
        descriptions,
        vec![tr!("empty-trash")],
        "confirming empty trash must enqueue JobKind::EmptyTrash rather than pre-enumerating into JobKind::Delete on the UI thread"
    );

    let events = app.jobs.receiver();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.jobs.jobs().iter().any(|job| !job.is_finished()) {
        assert!(
            std::time::Instant::now() < deadline,
            "empty trash job did not finish before deadline"
        );
        match events.try_recv() {
            Ok(event) => meridian_toolkit::App::update(
                &mut app,
                Message::JobEventReceived(Arc::new(Mutex::new(Some(event)))),
            ),
            Err(async_channel::TryRecvError::Empty) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(async_channel::TryRecvError::Closed) => {
                panic!("job event channel closed before empty trash finished");
            }
        }
    }
    assert_eq!(app.jobs.jobs()[0].status, crate::ops::JobStatus::Done);
    assert!(!files_dir.join("old.txt").exists());
    assert!(!files_dir.join(".dot").exists());
    assert!(!info_dir.join("old.txt.trashinfo").exists());
    assert!(!info_dir.join(".dot.trashinfo").exists());
}
