use super::super::*;
use super::{driven, driven_as, test_luks_device};
use crate::ui::state::{DesktopOutput, Dropped};
use meridian_toolkit::DropAction;

#[test]
fn places_on_the_desktop_are_chosen_with_its_files_and_have_a_menu_of_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let kept = state.path().to_path_buf();
    let (mut driver, wid) = driven_as(dir.path(), &["a"], move |app| {
        app.windows[0].kind = WindowKind::Desktop;
        let output = DesktopOutput {
            name: "HEADLESS-1".to_owned(),
            description: String::new(),
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
        };
        let mut desktop = desktop::Desktop::new(
            app.windows[0].id,
            vec![output],
            crate::desktop::displays::Displays::open(&kept.join("displays")),
            crate::desktop::positions::Positions::open(&kept.join("positions")),
        );
        let place = |id: &str, location| crate::desktop::specials::SpecialItem {
            id: id.to_owned(),
            label: id.to_owned(),
            icon_name: String::new(),
            location: Some(location),
            dimmed: false,
            locked: false,
            removable: false,
            spinning: false,
            device_id: None,
        };
        desktop.specials = vec![
            place("home", Location::home()),
            place("trash", Location::Trash),
        ];
        app.desktop = Some(desktop);
    });
    let on = |message| Message::DesktopOn("HEADLESS-1".to_owned(), Box::new(message));
    let chosen = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| -> Vec<usize> {
        driver.with(|app| app.windows[0].pane().selection.chosen().collect())
    };
    let places = |driver: &mut meridian_toolkit::testing::Driver<SpiralApp>| {
        let mut chosen: Vec<String> = driver.with(|app| {
            app.desktop
                .as_ref()
                .unwrap()
                .chosen
                .iter()
                .cloned()
                .collect()
        });
        chosen.sort();
        chosen
    };
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };

    driver.send(on(Message::ItemClick(wid, 0, 0, Modifiers::default())));
    driver.send(Message::DesktopSpecialClick(
        wid,
        "home".to_owned(),
        Modifiers::default(),
    ));
    assert_eq!(places(&mut driver), ["home"]);
    assert_eq!(
        chosen(&mut driver),
        Vec::<usize>::new(),
        "a place pressed alone"
    );
    driver.send(Message::DesktopSpecialClick(wid, "trash".to_owned(), ctrl));
    driver.send(Message::DesktopSpecialClick(wid, "home".to_owned(), ctrl));
    assert_eq!(places(&mut driver), ["trash"]);
    driver.send(on(Message::ItemClick(wid, 0, 0, ctrl)));
    assert_eq!(
        (places(&mut driver), chosen(&mut driver)),
        (vec!["trash".to_owned()], vec![0])
    );

    driver.send(Message::DesktopSpecialMenu(
        wid,
        "trash".to_owned(),
        (5.0, 5.0),
    ));
    let menu = driver.with(|app| app.windows[0].context_menu.clone());
    assert!(
        matches!(menu, Some(ContextMenu::Item { ref paths, .. }) if paths == &[dir.path().join("a")]),
        "the files' menu while files are chosen too: {menu:?}"
    );
    driver.send(on(Message::ItemClick(wid, 0, 0, Modifiers::default())));
    assert_eq!(
        places(&mut driver),
        Vec::<String>::new(),
        "a file pressed alone"
    );
    driver.send(Message::DesktopSpecialMenu(
        wid,
        "trash".to_owned(),
        (5.0, 5.0),
    ));
    let menu = driver.with(|app| app.windows[0].context_menu.clone());
    assert!(
        matches!(menu, Some(ContextMenu::DesktopPlace { ref special, .. }) if special.id == "trash"),
        "{menu:?}"
    );
    assert_eq!(chosen(&mut driver), Vec::<usize>::new());

    driver.send(on(Message::SelectAll(wid)));
    assert_eq!(
        (places(&mut driver), chosen(&mut driver)),
        (vec!["home".to_owned(), "trash".to_owned()], vec![0])
    );
    driver.send(on(Message::ClearSelection(wid)));
    assert_eq!(places(&mut driver), Vec::<String>::new());

    driver.send(Message::DesktopSpecialClick(
        wid,
        "home".to_owned(),
        Modifiers::default(),
    ));
    driver.send(Message::DesktopStep(wid, (0.0, 1.0), false));
    assert_eq!(places(&mut driver), ["trash"], "the icon under it");
    driver.send(Message::DesktopStep(wid, (0.0, 1.0), true));
    assert_eq!(
        (places(&mut driver), chosen(&mut driver)),
        (vec!["trash".to_owned()], vec![0]),
        "Shift adds the next"
    );
    driver.send(Message::DesktopStep(wid, (0.0, 1.0), false));
    assert_eq!(chosen(&mut driver), [0], "none further down");
    driver.send(on(Message::ClearSelection(wid)));
    driver.send(Message::DesktopType(wid, "A".to_owned()));
    assert_eq!(
        (places(&mut driver), chosen(&mut driver)),
        (Vec::<String>::new(), vec![0])
    );

    let band = |phase, keys| {
        on(Message::DesktopBand(
            wid,
            DragStep {
                phase,
                dx: 10.0,
                dy: 10.0,
                x: 12.0,
                y: 12.0,
                keys,
            },
        ))
    };
    // Over empty room in the top left corner, the icons being at the right.
    driver.send(Message::DesktopSpecialClick(wid, "trash".to_owned(), ctrl));
    driver.send(band(meridian_toolkit::DragPhase::Began, ctrl));
    driver.send(band(meridian_toolkit::DragPhase::Ended, ctrl));
    assert_eq!(
        (places(&mut driver), chosen(&mut driver)),
        (vec!["trash".to_owned()], vec![0]),
        "kept with Ctrl"
    );
    driver.send(band(
        meridian_toolkit::DragPhase::Began,
        Modifiers::default(),
    ));
    assert_eq!(
        (places(&mut driver), chosen(&mut driver)),
        (Vec::<String>::new(), Vec::new()),
        "replaced without"
    );

    let saved = || fs::read_to_string(state.path().join("positions")).unwrap_or_default();
    let before = saved();
    let drag = |phase, (x, y)| {
        on(Message::DesktopPlaceDrag(
            wid,
            "trash".to_owned(),
            DragStep {
                phase,
                dx: x - 1200.0,
                dy: y - 200.0,
                x,
                y,
                keys: Modifiers::default(),
            },
        ))
    };
    let began = (1220.0, 200.0);
    driver.send(drag(meridian_toolkit::DragPhase::Began, began));
    assert!(driver.with(|app| {
        app.desktop
            .as_ref()
            .unwrap()
            .dragging_specials
            .contains("trash")
    }));
    driver.send(drag(meridian_toolkit::DragPhase::Ended, (60.0, 400.0)));
    assert!(driver.with(|app| app.desktop.as_ref().unwrap().dragging_specials.is_empty()));
    assert_eq!(
        saved(),
        before,
        "a drag ending off the desktop moves nothing"
    );
    driver.send(drag(meridian_toolkit::DragPhase::Began, began));
    driver.send(on(Message::DesktopPlacesDropped(wid, (60.0, 60.0))));
    driver.send(drag(meridian_toolkit::DragPhase::Ended, (60.0, 60.0)));
    assert_eq!(places(&mut driver), ["trash"]);
    assert!(
        saved() != before && saved().contains("trash"),
        "let go on the desktop: {}",
        saved()
    );

    // Dragging an unselected desktop file while "trash" is selected must not move "trash".
    let before_file_drag = saved();
    let file_a = dir.path().join("a");
    let file_uri = uri_of_path(&file_a);
    driver.send(on(Message::DragBegan(
        wid,
        (100.0, 320.0),
        Rc::from([file_uri.clone()]),
    )));
    driver.send(on(Message::DropFiles(Box::new(Dropped {
        win: wid,
        dest: Location::Path(dir.path().to_path_buf()),
        uris: vec![file_uri.clone()],
        action: DropAction::Move,
        at: (460.0, 320.0),
    }))));
    let after_file_drag = saved();
    let trash_line = |text: &str| {
        text.lines()
            .find(|line| line.contains("trash"))
            .map(str::to_owned)
    };
    assert_eq!(
        trash_line(&after_file_drag),
        trash_line(&before_file_drag),
        "dragging an unselected desktop file must not move chosen special icons"
    );

    // Mixed file + special selection dims both files and specials while dragging
    // and clears both sets cleanly on refusal.
    driver.send(on(Message::SelectAll(wid)));
    driver.send(on(Message::DragBegan(
        wid,
        (40.0, 40.0),
        Rc::from([file_uri.clone()]),
    )));
    assert!(driver.with(|app| {
        let desktop = app.desktop.as_ref().unwrap();
        app.dragging_uris().contains(&file_uri)
            && desktop.dragging_specials.contains("home")
            && desktop.dragging_specials.contains("trash")
            && desktop.grabbed.is_some()
    }));
    driver.send(on(Message::DragEnded(wid, true)));
    assert!(driver.with(|app| {
        let desktop = app.desktop.as_ref().unwrap();
        app.dragging_uris().is_empty()
            && desktop.dragging_specials.is_empty()
            && desktop.grabbed.is_none()
    }));
}

#[test]
fn desktop_finger_menu_omits_select_and_ignores_selection_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_as(dir.path(), &["a", "b"], |app| {
        app.windows[0].kind = WindowKind::Desktop;
    });
    driver.send(Message::OpenItemMenu(wid, 0, 0, (10.0, 10.0), true));
    let has_select = driver.with(|app| {
        let win = &app.windows[0];
        let Some(ContextMenu::Item {
            paths, by_finger, ..
        }) = &win.context_menu
        else {
            return false;
        };
        dialogs::item_menu(win, paths, &app.devices, *by_finger)
            .into_iter()
            .flatten()
            .any(|item| item.label() == tr!("select"))
    });
    assert!(!has_select);
    driver.send(Message::EnterSelectionMode(wid));
    assert!(!driver.with(|app| app.windows[0].pane().selection_mode));
    driver.send(Message::ToggleSelectionMode(wid));
    assert!(!driver.with(|app| app.windows[0].pane().selection_mode));
}

#[test]
fn desktop_choices_use_shell_glass_and_window_uses_app_opaque() {
    let dir = tempfile::tempdir().unwrap();
    let session = meridian_toolkit::style::Choices {
        scheme: meridian_toolkit::style::Scheme::Light,
        glass: true,
        glass_tint: 1.0,
        shell_dark: true,
        ..meridian_toolkit::style::Choices::default()
    };
    let (window_driver, _) = driven(dir.path(), &[]);
    let window_choices = window_driver.with(|app| Component::choices(app, session));
    assert!(window_choices.app);
    assert_eq!(
        window_choices.scheme,
        meridian_toolkit::style::Scheme::Light
    );

    let state = tempfile::tempdir().unwrap();
    let state_dir = state.path().to_path_buf();
    let (desktop_driver, _wid) = driven_as(dir.path(), &[], move |app| {
        app.windows[0].kind = WindowKind::Desktop;
        app.desktop = Some(desktop::Desktop::new(
            app.windows[0].id,
            Vec::new(),
            crate::desktop::displays::Displays::open(&state_dir.join("displays")),
            crate::desktop::positions::Positions::open(&state_dir.join("positions")),
        ));
    });
    let desktop_choices = desktop_driver.with(|app| Component::choices(app, session));
    assert!(!desktop_choices.app);
    assert!(desktop_choices.glass);
    assert!((desktop_choices.glass_tint - 1.0).abs() < f32::EPSILON);
    assert_eq!(
        desktop_choices.scheme,
        meridian_toolkit::style::Scheme::Light
    );
    let solid_session = meridian_toolkit::style::Choices {
        glass: false,
        ..session
    };
    let solid_desktop = desktop_driver.with(|app| Component::choices(app, solid_session));
    assert_eq!(solid_desktop.scheme, meridian_toolkit::style::Scheme::Dark);
}

#[test]
fn desktop_item_menu_hides_preview_on_folders_and_open_in_new_tab() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Photos");
    fs::create_dir(&folder).unwrap();
    let file = dir.path().join("note.txt");
    fs::write(&file, "hello").unwrap();

    let (mut driver, wid) = driven_as(dir.path(), &[], |app| {
        app.windows[0].kind = WindowKind::Desktop;
    });

    let folder_labels: Vec<String> = driver.with(|app| {
        dialogs::item_menu(
            &app.windows[0],
            std::slice::from_ref(&folder),
            &app.devices,
            false,
        )
        .into_iter()
        .flatten()
        .map(|item| item.label().to_owned())
        .collect()
    });
    assert!(!folder_labels.contains(&tr!("preview")));
    assert!(!folder_labels.contains(&tr!("open-in-new-tab")));

    let file_labels: Vec<String> = driver.with(|app| {
        dialogs::item_menu(
            &app.windows[0],
            std::slice::from_ref(&file),
            &app.devices,
            false,
        )
        .into_iter()
        .flatten()
        .map(|item| item.label().to_owned())
        .collect()
    });
    assert!(file_labels.contains(&tr!("preview")));

    let file_idx = driver.with(|app| {
        app.windows[0]
            .pane()
            .visible_entries()
            .iter()
            .position(|e| e.path == file)
            .unwrap()
    });
    driver.send(Message::OpenItemMenu(wid, 0, file_idx, (10.0, 10.0), false));
    assert!(driver.with(|app| app.windows[0].context_menu.is_some()));
    driver.send(Message::OpenPreview(wid));
    assert!(driver.with(|app| {
        app.windows[0].context_menu.is_none()
            && matches!(app.windows[0].dialog, Some(WindowDialog::Preview(_)))
    }));
}

#[test]
fn desktop_context_menu_key_opens_item_place_or_background_menu() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let output = DesktopOutput {
        name: "HEADLESS-1".to_owned(),
        description: String::new(),
        x: 0,
        y: 0,
        width: 1280,
        height: 720,
    };
    let state_dir = state.path().to_path_buf();
    let home_dir = dir.path().to_path_buf();
    let (mut driver, wid) = driven_as(dir.path(), &["note.txt"], move |app| {
        app.windows[0].kind = WindowKind::Desktop;
        let mut desk = desktop::Desktop::new(
            app.windows[0].id,
            vec![output.clone()],
            crate::desktop::displays::Displays::open(&state_dir.join("displays")),
            crate::desktop::positions::Positions::open(&state_dir.join("positions")),
        );
        desk.specials.push(crate::desktop::specials::SpecialItem {
            id: "home".to_owned(),
            label: "Home".to_owned(),
            icon_name: "user-home".to_owned(),
            location: Some(Location::Path(home_dir)),
            dimmed: false,
            locked: false,
            removable: false,
            spinning: false,
            device_id: None,
        });
        app.desktop = Some(desk);
    });

    driver.send(Message::DesktopContextMenuKey(wid));
    assert!(driver.with(|app| matches!(
        app.windows[0].context_menu,
        Some(ContextMenu::Background { .. })
    )));

    driver.send(Message::DesktopSpecialClick(
        wid,
        "home".to_owned(),
        Modifiers::default(),
    ));
    driver.send(Message::DesktopContextMenuKey(wid));
    assert!(driver.with(|app| matches!(
        app.windows[0].context_menu,
        Some(ContextMenu::DesktopPlace { .. })
    )));

    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.send(Message::DesktopContextMenuKey(wid));
    assert!(
        driver.with(|app| matches!(app.windows[0].context_menu, Some(ContextMenu::Item { .. })))
    );
}

#[test]
fn desktop_parts_returns_titled_cards_and_overlay_toast() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let state_dir = state.path().to_path_buf();
    let (mut driver, wid) = driven_as(dir.path(), &["report.txt"], move |app| {
        app.windows[0].kind = WindowKind::Desktop;
        app.windows[0].toast = Some(ToastNotice {
            id: 1,
            message: "Done".to_owned(),
            action: None,
        });
        app.desktop = Some(desktop::Desktop::new(
            app.windows[0].id,
            Vec::new(),
            crate::desktop::displays::Displays::open(&state_dir.join("displays")),
            crate::desktop::positions::Positions::open(&state_dir.join("positions")),
        ));
    });

    driver.send(Message::OpenNewFolder(wid));
    driver.with(|app| {
        let win = &app.windows[0];
        let (over, toast, cards) =
            dialogs::desktop_parts(win, None, &app.devices, app.trash_full, None, true);
        assert!(over.is_empty());
        assert!(toast.is_some());
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].tag, "new-folder");
        assert_eq!(cards[0].title, tr!("new-folder"));
    });

    driver.send(Message::DismissDialog(wid));
    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenPreview(wid));
    driver.run_until("preview card shown", |d| {
        d.with(|app| {
            !dialogs::desktop_parts(
                &app.windows[0],
                None,
                &app.devices,
                app.trash_full,
                None,
                true,
            )
            .2
            .is_empty()
        })
    });
    driver.send(Message::DesktopPreviewSized(wid, (900.0, 680.0)));
    driver.with(|app| {
        let size = app.desktop.as_ref().and_then(|d| d.preview_size);
        assert!(size.is_some());
        let (_, _, cards) = dialogs::desktop_parts(
            &app.windows[0],
            None,
            &app.devices,
            app.trash_full,
            Some((900.0, 680.0)),
            true,
        );
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].tag, "preview");
        assert_eq!(cards[0].title, "report.txt");
        assert!(cards[0].min_size.0 > 0 && cards[0].min_size.1 > 0);
    });

    driver.send(Message::DismissDialog(wid));
    assert!(driver.with(|app| app.desktop.as_ref().and_then(|d| d.preview_size).is_none()));
}

#[test]
fn desktop_specials_sync_from_devices_and_drive_menu_always_shows_actions() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let kept = state.path().to_path_buf();
    let (mut driver, wid) = driven_as(dir.path(), &["note.txt"], move |app| {
        app.windows[0].kind = WindowKind::Desktop;
        let output = DesktopOutput {
            name: "HEADLESS-1".to_owned(),
            description: String::new(),
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
        };
        app.desktop = Some(desktop::Desktop::new(
            app.windows[0].id,
            vec![output],
            crate::desktop::displays::Displays::open(&kept.join("displays")),
            crate::desktop::positions::Positions::open(&kept.join("positions")),
        ));
    });

    let make = |id: &str, mounted: bool, encrypted: bool, siblings: bool| DiskDevice {
        id: id.to_owned(),
        object_path: Some(format!("/org/freedesktop/UDisks2/block_devices/{id}")),
        drive_path: Some("/org/freedesktop/UDisks2/drives/usb".to_owned()),
        encrypted_path: encrypted.then(|| format!("/org/freedesktop/UDisks2/block_devices/{id}")),
        name: id.to_owned(),
        mount_point: mounted.then(|| PathBuf::from(format!("/run/media/ada/{id}"))),
        device_path: Some(format!("/dev/{id}")),
        fs_type: "vfat".into(),
        icon_name: "drive-removable-media".into(),
        group: crate::disks::DeviceGroup::Removable,
        is_system: false,
        is_mounted: mounted,
        is_encrypted: encrypted,
        can_eject: true,
        ejectable: false,
        can_power_off: true,
        has_active_siblings: siblings,
        protocol_tag: None,
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    };

    let usb_mounted = make("usb1", true, false, false);
    let usb_siblings = make("usb2", true, false, true);
    let usb_unmounted = make("usb3", false, false, false);
    let usb_locked = make("luks1", false, true, false);
    let generation = driver.with(|app| app.devices_generation);
    driver.send(Message::DevicesRefreshed(
        generation,
        vec![
            usb_mounted.clone(),
            usb_siblings.clone(),
            usb_unmounted.clone(),
            usb_locked.clone(),
        ],
    ));

    let specials = driver.with(|app| app.desktop.as_ref().unwrap().specials.clone());
    let find = |id: &str| specials.iter().find(|item| item.id == id).cloned();
    let s1 = find("drive:usb1").expect("mounted drive on desktop");
    assert!(!s1.dimmed);
    let s3 = find("drive:usb3").expect("unmounted drive on desktop");
    assert!(s3.dimmed);
    let s4 = find("drive:luks1").expect("locked drive on desktop");
    assert!(s4.dimmed);

    let menu_labels = |special: &crate::desktop::specials::SpecialItem| -> Vec<String> {
        driver.with(|app| {
            dialogs::desktop_place_menu(wid, special, &app.devices, app.trash_full)
                .into_iter()
                .flatten()
                .map(|item| item.label().to_owned())
                .collect()
        })
    };
    assert_eq!(menu_labels(&s1), vec![tr!("open"), tr!("eject")]);
    assert_eq!(
        menu_labels(&find("drive:usb2").unwrap()),
        vec![tr!("open"), tr!("unmount")]
    );
    assert_eq!(menu_labels(&s3), vec![tr!("mount"), tr!("eject")]);
    assert_eq!(menu_labels(&s4), vec![tr!("unlock"), tr!("eject")]);

    // Even with a desktop file selected, right-clicking a drive opens DesktopPlace.
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    driver.send(Message::DesktopOn(
        "HEADLESS-1".to_owned(),
        Box::new(Message::ItemClick(wid, 0, 0, Modifiers::default())),
    ));
    driver.send(Message::DesktopSpecialClick(wid, "drive:usb1".into(), ctrl));
    driver.send(Message::DesktopSpecialMenu(
        wid,
        "drive:usb1".into(),
        (10.0, 10.0),
    ));
    assert!(driver.with(|app| matches!(
        app.windows[0].context_menu,
        Some(ContextMenu::DesktopPlace { ref special, .. }) if special.id == "drive:usb1"
    )));

    // Activating a locked drive opens the unlock dialog card.
    driver.send(Message::DesktopOpenSpecial(wid, "drive:luks1".into()));
    assert!(driver.with(|app| matches!(
        app.windows[0].dialog,
        Some(WindowDialog::UnlockDevice { ref name, .. }) if name == "luks1"
    )));

    // Ejecting/unplugging removes the drive icon from desktop.specials immediately.
    driver.send(Message::DevicesRefreshed(generation, Vec::new()));
    assert!(driver.with(|app| {
        app.desktop
            .as_ref()
            .unwrap()
            .specials
            .iter()
            .all(|item| item.device_id.is_none())
    }));
}

#[test]
fn desktop_window_renders_named_lock_toast_and_tracks_busy_spinner() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let state_dir = state.path().to_path_buf();
    let locked_dev = test_luks_device("Vault", false, true, false);
    let obj_path = locked_dev.object_path.clone().unwrap();
    let dev_clone = locked_dev.clone();

    let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
        app.windows[0].kind = WindowKind::Desktop;
        app.devices = Rc::new(vec![dev_clone]);
        app.desktop = Some(desktop::Desktop::new(
            app.windows[0].id,
            vec![DesktopOutput {
                name: "HEADLESS-1".to_owned(),
                description: String::new(),
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
            }],
            crate::desktop::displays::Displays::open(&state_dir.join("displays")),
            crate::desktop::positions::Positions::open(&state_dir.join("positions")),
        ));
        app.sync_desktop_specials();
    });

    driver.with(|app| {
        let special = app
            .desktop
            .as_ref()
            .unwrap()
            .specials
            .iter()
            .find(|item| item.label == "Vault")
            .expect("Vault desktop icon");
        assert!(!special.spinning);
    });

    // Locking emits a visibly rendered overlay toast on WindowKind::Desktop.
    let unlocked_dev = test_luks_device("Vault", true, false, false);
    driver.send(Message::DeviceLocked(
        wid,
        Box::new(unlocked_dev),
        false,
        Ok(()),
    ));
    assert!(driver.shows(&tr!("drive-locked", name = "Vault")));
    driver.with(|app| {
        let (_, toast, _) = dialogs::desktop_parts(
            &app.windows[0],
            None,
            &app.devices,
            app.trash_full,
            None,
            true,
        );
        assert!(toast.is_some());
        assert!(
            app.desktop
                .as_ref()
                .unwrap()
                .toast_surface(toast.unwrap())
                .is_some()
        );
    });

    // Verify desktop spinner flag is rendered when busy and cleared on completion.
    let state_dir2 = state.path().to_path_buf();
    let dev_clone2 = locked_dev.clone();
    let obj_clone = obj_path.clone();
    drop(driver);
    let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
        app.windows[0].kind = WindowKind::Desktop;
        app.devices = Rc::new(vec![dev_clone2]);
        app.desktop = Some(desktop::Desktop::new(
            app.windows[0].id,
            vec![DesktopOutput {
                name: "HEADLESS-1".to_owned(),
                description: String::new(),
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
            }],
            crate::desktop::displays::Displays::open(&state_dir2.join("displays")),
            crate::desktop::positions::Positions::open(&state_dir2.join("positions")),
        ));
        app.set_device_busy(obj_clone, disks::DeviceOp::Mounting);
    });
    driver.with(|app| {
        let special = app
            .desktop
            .as_ref()
            .unwrap()
            .specials
            .iter()
            .find(|item| item.label == "Vault")
            .expect("Vault desktop icon");
        assert!(special.spinning);
    });

    driver.send(Message::DesktopDeviceMounted(
        wid,
        obj_path.clone(),
        false,
        Err("mount failed".into()),
    ));
    driver.with(|app| {
        assert!(!app.busy_devices.contains_key(&obj_path));
        let special = app
            .desktop
            .as_ref()
            .unwrap()
            .specials
            .iter()
            .find(|item| item.label == "Vault")
            .expect("Vault desktop icon");
        assert!(!special.spinning);
    });
    assert!(driver.shows("mount failed"));
}

#[test]
fn desktop_on_noop_and_moved_drag_skip_update_changed_redraws() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let state_dir = state.path().to_path_buf();
    let root = dir.path().to_path_buf();
    let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        let wid = app.windows[0].id;
        app.desktop = Some(desktop::Desktop::new(
            wid,
            Vec::new(),
            crate::desktop::displays::Displays::open(&state_dir.join("displays")),
            crate::desktop::positions::Positions::open(&state_dir.join("positions")),
        ));
        let moved = DragStep {
            phase: meridian_toolkit::DragPhase::Moved,
            dx: 4.0,
            dy: 2.0,
            x: 40.0,
            y: 20.0,
            keys: Modifiers::default(),
        };
        assert!(!Component::update_changed(
            &mut app,
            Message::DesktopOn("HEADLESS-1".into(), Box::new(Message::Noop))
        ));
        assert!(!Component::update_changed(
            &mut app,
            Message::DesktopOn(
                "HEADLESS-1".into(),
                Box::new(Message::DesktopPlaceDrag(wid, "home".into(), moved)),
            )
        ));
        assert!(!Component::update_changed(
            &mut app,
            Message::DesktopPlaceDrag(wid, "home".into(), moved)
        ));
        // Initial shade commit returns true; subsequent unchanged hysteresis values return false.
        assert!(Component::update_changed(
            &mut app,
            Message::DesktopBehind("HEADLESS-1".into(), 0.8)
        ));
        assert!(!Component::update_changed(
            &mut app,
            Message::DesktopBehind("HEADLESS-1".into(), 0.7)
        ));
        assert!(!Component::update_changed(
            &mut app,
            Message::DesktopBehind("HEADLESS-1".into(), 0.5)
        ));
        assert!(Component::update_changed(
            &mut app,
            Message::DesktopBehind("HEADLESS-1".into(), 0.2)
        ));
        app
    });
}
