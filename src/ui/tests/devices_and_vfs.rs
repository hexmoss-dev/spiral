use super::super::desktop;
use super::*;

fn managed_temp_dir() -> tempfile::TempDir {
    let root = spiral_vfs_common::mount_root().expect("XDG_RUNTIME_DIR must be set");
    std::fs::create_dir_all(&root).expect("create managed mount root for test");
    tempfile::tempdir_in(&root).expect("create managed mount tempdir")
}

fn special_for_device(dev: &DiskDevice) -> crate::desktop::specials::SpecialItem {
    crate::desktop::specials::SpecialItem {
        id: format!("drive:{}", dev.id),
        label: dev.name.clone(),
        icon_name: dev.icon_name.clone(),
        location: dev.mount_point.clone().map(Location::Path),
        dimmed: !dev.is_mounted,
        locked: dev.is_encrypted && !dev.is_mounted,
        removable: true,
        spinning: false,
        device_id: Some(dev.id.clone()),
    }
}

fn test_usb_device(mount_dir: PathBuf) -> DiskDevice {
    DiskDevice {
        id: "uuid:usb-copy".into(),
        object_path: Some("/org/freedesktop/UDisks2/block_devices/sdb1".into()),
        drive_path: Some("/org/freedesktop/UDisks2/drives/usb".into()),
        encrypted_path: None,
        name: "Thumb Drive".into(),
        mount_point: Some(mount_dir),
        device_path: Some("/dev/sdb1".into()),
        fs_type: "vfat".into(),
        icon_name: "drive-removable-media".into(),
        group: crate::disks::DeviceGroup::Removable,
        is_system: false,
        is_mounted: true,
        is_encrypted: false,
        can_eject: true,
        ejectable: false,
        can_power_off: true,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    }
}

fn driven_window_as(
    dir: &Path,
    setup: impl FnOnce(&mut SpiralApp) + 'static,
) -> (meridian_toolkit::testing::AppDriver<SpiralApp>, WindowId) {
    let root = dir.to_path_buf();
    let mut driver = meridian_toolkit::testing::AppDriver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        setup(&mut app);
        app
    });
    let wid = driver.with(|app| app.windows[0].id);
    let generation = driver.with(|app| app.windows[0].pane().load_gen);
    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: Vec::new(),
        error: None,
        finished: true,
    });
    (driver, wid)
}

fn setup_active_usb_transfer() -> (
    tempfile::TempDir,
    meridian_toolkit::testing::AppDriver<SpiralApp>,
    WindowId,
    DiskDevice,
    JobId,
) {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let mount_dir = dir.path().join("usb");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&mount_dir).unwrap();
    let src = src_dir.join("video.mkv");
    fs::write(&src, "payload").unwrap();
    fs::write(mount_dir.join("video.mkv"), "existing").unwrap();

    let dev = test_usb_device(mount_dir.clone());
    let initial_dev = dev.clone();
    let (mut driver, wid) = driven_window_as(dir.path(), move |app| {
        app.devices = Rc::new(vec![initial_dev]);
    });
    driver.send(Message::DropAs(wid, mount_dir, vec![src], DropChoice::Copy));
    let job_id = driver.with(|app| app.jobs.jobs()[0].id);
    (dir, driver, wid, dev, job_id)
}

fn finish_job_event(
    driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>,
    job_id: JobId,
    status: crate::ops::JobStatus,
    failure: Option<String>,
) {
    let snapshot = driver.with(|app| {
        let mut snap = app.jobs.snapshot(job_id).unwrap();
        snap.status = status;
        if status == crate::ops::JobStatus::Done {
            snap.fraction = 1.0;
        }
        snap
    });
    driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
        crate::ops::JobEvent::Finished {
            snapshot,
            failure,
            outcome: crate::ops::Outcome::default(),
        },
    )))));
}

#[test]
fn sidebar_device_context_menu_offers_mount_unlock_and_eject_unmount() {
    let dir = tempfile::tempdir().unwrap();
    let (driver, _) = driven(dir.path(), &[]);
    let make_dev = |id: &str, mounted: bool, encrypted: bool, can_eject: bool| DiskDevice {
        id: id.to_owned(),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: id.to_owned(),
        mount_point: mounted.then(|| PathBuf::from(format!("/mnt/{id}"))),
        device_path: Some(format!("/dev/{id}")),
        fs_type: "ext4".to_owned(),
        icon_name: "drive-harddisk".to_owned(),
        group: crate::disks::DeviceGroup::Removable,
        is_system: false,
        is_mounted: mounted,
        is_encrypted: encrypted,
        can_eject,
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    };
    let labels = |dev: &DiskDevice| -> Vec<String> {
        let loc = dev.mount_point.clone().map(Location::Path);
        driver.with(|app| {
            dialogs::context_menus::sidebar_place_menu(
                &app.windows[0],
                &dev.id,
                loc.as_ref(),
                Some(dev),
                false,
                false,
                false,
            )
            .into_iter()
            .flatten()
            .map(|item| item.label().to_owned())
            .collect()
        })
    };

    let unmounted = labels(&make_dev("usb1", false, false, true));
    assert!(unmounted.contains(&tr!("mount")), "{unmounted:?}");
    let locked = labels(&make_dev("luks1", false, true, false));
    assert!(locked.contains(&tr!("unlock")), "{locked:?}");
    let removable = labels(&make_dev("usb2", true, false, true));
    assert!(removable.contains(&tr!("eject")), "{removable:?}");
    let partition = labels(&make_dev("part1", true, false, false));
    assert!(partition.contains(&tr!("unmount")), "{partition:?}");
}

#[test]
fn managed_mount_blocks_execution_trashing_and_local_scope_features() {
    use std::os::unix::fs::PermissionsExt;

    let dir = managed_temp_dir();
    let desktop = dir.path().join("evil.desktop");
    std::fs::write(
        &desktop,
        "[Desktop Entry]\nType=Application\nName=Evil\nExec=/bin/true\n",
    )
    .unwrap();
    std::fs::set_permissions(&desktop, std::fs::Permissions::from_mode(0o755)).unwrap();

    let loc = Location::Path(dir.path().to_path_buf());
    assert!(!loc.is_local());
    assert!(!loc.is_virtual());
    assert!(!crate::prefs::thumbnails_for(&loc));
    assert!(!crate::prefs::counts_for(&loc));
    assert!(!crate::disks::supports_xattrs(&desktop));

    let entry = crate::entry::inspect_path(&desktop, false).expect("inspect desktop");
    assert!(entry.is_executable);
    assert!(!entry.is_launchable_program());

    assert!(matches!(
        crate::trash::put_file(&desktop),
        Err(meridian_files::trash::Error::SystemDrive(_))
    ));
    assert!(!dir.path().join(".Trash-1000").exists());

    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.send(Message::RunSelected(wid));
    driver.with(|app| assert!(app.win(wid).unwrap().dialog.is_none()));

    driver.send(Message::TrashSelected(wid));
    driver.with(|app| {
        assert!(matches!(
            app.win(wid).unwrap().dialog,
            Some(WindowDialog::ConfirmDelete { ref paths })
                if paths == std::slice::from_ref(&desktop)
        ));
    });

    let local_dir = tempfile::tempdir().unwrap();
    let symlink = local_dir.path().join("linked.desktop");
    std::os::unix::fs::symlink(&desktop, &symlink).unwrap();
    assert!(!crate::disks::is_local_path(&symlink));
    let linked_entry = crate::entry::inspect_path(&symlink, false).expect("inspect link");
    assert!(!linked_entry.is_launchable_program());
    let run_err = crate::launch::run_program(&symlink).unwrap_err();
    assert!(matches!(run_err, crate::launch::LaunchError::RemoteProgram));
    assert_eq!(run_err.to_string(), tr!("cannot-run-remote-program"));

    let linked_dir = local_dir.path().join("share-link");
    std::os::unix::fs::symlink(dir.path(), &linked_dir).unwrap();
    assert!(!crate::disks::is_local_path(
        &linked_dir.join("evil.desktop")
    ));
}

#[test]
fn network_page_shows_protocol_tags_across_views_and_tracks_discovery_lease() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["plain.txt"]);
    driver.with(|app| assert!(!app.wants_discovery()));
    driver.send(Message::Navigate(wid, 0, Location::Network));
    driver.send(Message::VfsDiscoveredRefreshed(vec![
        spiral_vfs_common::DiscoveredEntry {
            id: "nas-smb".into(),
            uri: "smb://thinkcentre.local/".into(),
            display_name: "THINKCENTRE".into(),
            icon_name: "network-server".into(),
            protocol_tag: "SMB".into(),
            is_removable: false,
            bus_device: String::new(),
        },
        spiral_vfs_common::DiscoveredEntry {
            id: "nas-nfs".into(),
            uri: "nfs://thinkcentre.local/".into(),
            display_name: "thinkcentre bak".into(),
            icon_name: "network-server".into(),
            protocol_tag: "NFS".into(),
            is_removable: false,
            bus_device: String::new(),
        },
    ]));
    driver.with(|app| assert!(app.wants_discovery()));
    for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
        driver.send(Message::SetViewMode(wid, mode));
        let texts = driver.texts();
        assert!(texts.iter().any(|t| t == "SMB"), "{mode:?}: {texts:?}");
        assert!(texts.iter().any(|t| t == "NFS"), "{mode:?}: {texts:?}");
    }
    driver.send(Message::Navigate(
        wid,
        0,
        Location::Path(dir.path().to_path_buf()),
    ));
    driver.with(|app| assert!(!app.wants_discovery()));
    let texts = driver.texts();
    assert!(!texts.iter().any(|t| t == "SMB"), "leaked tag: {texts:?}");
    crate::vfs::set_cached_discovered(Vec::new());
}

#[test]
fn connect_server_dialog_flags_cleartext_dav_and_tracks_discovery_intent() {
    use crate::ui::vfs_dialogs::ConnectAction;

    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::OpenConnectServer(wid));
    driver.with(|app| assert!(app.wants_discovery()));
    driver.send(Message::ConnectServerAction(
        wid,
        ConnectAction::Input("dav://nas.local/files".into()),
    ));
    assert!(driver.shows(&tr!("dav-cleartext-notice")));

    driver.send(Message::ConnectServerAction(
        wid,
        ConnectAction::Input("ftp://legacy.example/".into()),
    ));
    assert!(driver.shows(&tr!("unsupported-server-scheme", scheme = "ftp")));

    driver.send(Message::ConnectServerAction(wid, ConnectAction::Cancel));
    driver.with(|app| {
        assert!(app.win(wid).unwrap().dialog.is_none());
        assert!(!app.wants_discovery());
    });
}

#[test]
fn host_key_prompt_renders_fingerprint_and_cancels_on_dismiss() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    let (tx, mut rx) = futures_channel::oneshot::channel();
    driver.send(Message::VfsPromptRequested(
        wid,
        Box::new(spiral_vfs_common::PromptRequest::HostKey {
            uri: "sftp://box.local/".into(),
            host: "box.local".into(),
            port: 22,
            status: spiral_vfs_common::HostKeyStatus::Changed,
            algorithm: "ssh-ed25519".into(),
            public_key: "AAAA".into(),
            sha256_fingerprint: "SHA256:changedfingerprint".into(),
        }),
        Arc::new(Mutex::new(Some(tx))),
    ));
    let texts = driver.texts().join("\n");
    assert!(texts.contains(&tr!("changed-host-key-title")), "{texts}");
    assert!(texts.contains("ssh-ed25519"), "{texts}");
    assert!(texts.contains("SHA256:changedfingerprint"), "{texts}");
    assert!(
        !texts.contains(&tr!("connect-anyway")),
        "changed host key dialog must not offer a deceptive Connect Anyway action: {texts}"
    );

    driver.send(Message::DismissDialog(wid));
    assert_eq!(
        rx.try_recv().unwrap(),
        Some(spiral_vfs_common::PromptReply::Cancel)
    );
}

#[test]
fn failed_managed_unmount_offers_force_disconnect_toast_action() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::DeviceUnmounted(
        wid,
        None,
        Some(("mount-42".into(), "media on nas".into())),
        None,
        Err(crate::disks::UnmountError::Failed("target is busy".into())),
    ));
    driver.with(|app| {
        let toast = app.win(wid).unwrap().toast.as_ref().expect("toast");
        assert!(matches!(
            toast.action,
            Some(ToastAction::ForceDisconnect(ref id, _)) if id == "mount-42"
        ));
    });
    assert!(driver.shows(&tr!("force-disconnect")));
}

#[test]
fn unmount_outcomes_and_busy_dialog_report_honest_feedback() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    let dev = DiskDevice {
        id: "uuid:usb-1".into(),
        object_path: Some("/org/freedesktop/UDisks2/block_devices/sdb1".into()),
        drive_path: Some("/org/freedesktop/UDisks2/drives/usb".into()),
        encrypted_path: None,
        name: "Thumb Drive".into(),
        mount_point: Some(PathBuf::from("/run/media/ada/Thumb")),
        device_path: Some("/dev/sdb1".into()),
        fs_type: "vfat".into(),
        icon_name: "drive-removable-media".into(),
        group: crate::disks::DeviceGroup::Removable,
        is_system: false,
        is_mounted: true,
        is_encrypted: false,
        can_eject: true,
        ejectable: false,
        can_power_off: true,
        has_active_siblings: true,
        protocol_tag: None,
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    };

    driver.send(Message::DeviceUnmounted(
        wid,
        None,
        None,
        None,
        Ok(crate::disks::UnmountOutcome::UnmountedSiblingsRemain),
    ));
    assert!(driver.shows(&tr!("drive-unmounted-siblings-remain")));

    driver.send(Message::DeviceUnmounted(
        wid,
        None,
        None,
        Some(Box::new(dev.clone())),
        Err(crate::disks::UnmountError::Busy {
            holders: vec!["bash".into(), "vim".into()],
        }),
    ));
    assert!(driver.shows(&tr!("drive-is-in-use", name = "Thumb Drive")));
    assert!(driver.shows(&tr!("force-eject")));
    assert!(driver.with(|app| matches!(
        app.win(wid).unwrap().dialog,
        Some(WindowDialog::DeviceBusy { ref holders, .. }) if holders == &vec!["bash".to_owned(), "vim".to_owned()]
    )));
}

#[test]
fn stale_devices_refreshed_generation_is_discarded() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let make = |name: &str| DiskDevice {
        id: format!("uuid:{name}"),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: name.to_owned(),
        mount_point: Some(PathBuf::from(format!("/run/media/ada/{name}"))),
        device_path: None,
        fs_type: "vfat".into(),
        icon_name: "drive-removable-media".into(),
        group: crate::disks::DeviceGroup::Removable,
        is_system: false,
        is_mounted: true,
        is_encrypted: false,
        can_eject: true,
        ejectable: false,
        can_power_off: true,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    };
    let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        App::update(&mut app, Message::DevicesChanged);
        let gen1 = app.devices_generation;
        App::update(&mut app, Message::DevicesChanged);
        let latest = app.devices_generation;
        assert!(latest > gen1 && latest >= 2);
        App::update(
            &mut app,
            Message::DevicesRefreshed(latest, vec![make("Fresh")]),
        );
        assert_eq!(app.devices.len(), 1);
        assert_eq!(app.devices[0].name, "Fresh");

        App::update(
            &mut app,
            Message::DevicesRefreshed(latest - 1, vec![make("Stale")]),
        );
        assert_eq!(app.devices.len(), 1);
        assert_eq!(app.devices[0].name, "Fresh");
        app
    });
}

#[test]
fn unlocked_luks_desktop_and_item_menus_offer_lock() {
    let dir = tempfile::tempdir().unwrap();
    let (driver, wid) = driven(dir.path(), &[]);
    let mounted = test_luks_device("dm_0", true, false, false);
    let unmounted = test_luks_device("dm_1", false, false, false);
    let locked = test_luks_device("sdb1", false, true, false);
    let all = vec![mounted.clone(), unmounted.clone(), locked.clone()];
    let mp = mounted.mount_point.clone().unwrap();

    driver.with(|app| {
        let win = app.win(wid).unwrap();
        let desk_m = dialogs::context_menus::desktop_place_menu(
            wid,
            &special_for_device(&mounted),
            &all,
            false,
        );
        let desk_u = dialogs::context_menus::desktop_place_menu(
            wid,
            &special_for_device(&unmounted),
            &all,
            false,
        );
        let desk_l = dialogs::context_menus::desktop_place_menu(
            wid,
            &special_for_device(&locked),
            &all,
            false,
        );
        assert!(menu_labels(desk_m).contains(&tr!("lock")));
        assert!(menu_labels(desk_u).contains(&tr!("lock")));
        assert!(!menu_labels(desk_l).contains(&tr!("lock")));
        assert!(
            menu_labels(dialogs::item_menu::item_menu(win, &[mp], &all, &[], false))
                .contains(&tr!("lock"))
        );
    });
}

#[test]
fn unlocked_luks_sidebar_and_computer_menus_offer_lock_except_system_and_locked() {
    let dir = tempfile::tempdir().unwrap();
    let (driver, wid) = driven(dir.path(), &[]);
    let mounted = test_luks_device("dm_0", true, false, false);
    let unmounted = test_luks_device("dm_1", false, false, false);
    let locked = test_luks_device("sdb1", false, true, false);
    let system_root = test_luks_device("dm_root", true, false, true);
    let mp = Location::Path(mounted.mount_point.clone().unwrap());
    let root = Location::Path(PathBuf::from("/"));

    driver.with(|app| {
        let win = app.win(wid).unwrap();
        let sb = |loc, dev| {
            menu_labels(dialogs::context_menus::sidebar_place_menu(
                win,
                "d",
                loc,
                Some(dev),
                false,
                false,
                false,
            ))
        };
        assert!(sb(Some(&mp), &mounted).contains(&tr!("lock")));
        assert!(sb(None, &unmounted).contains(&tr!("lock")));
        assert!(!sb(None, &locked).contains(&tr!("lock")));
        assert!(!sb(Some(&root), &system_root).contains(&tr!("lock")));

        assert!(
            menu_labels(dialogs::context_menus::computer_tile_menu(
                wid, &mounted, false
            ))
            .contains(&tr!("lock"))
        );
        assert!(
            menu_labels(dialogs::context_menus::computer_tile_menu(
                wid, &unmounted, false
            ))
            .contains(&tr!("lock"))
        );
        assert!(
            !menu_labels(dialogs::context_menus::computer_tile_menu(
                wid, &locked, false
            ))
            .contains(&tr!("lock"))
        );
        assert!(
            !menu_labels(dialogs::context_menus::computer_tile_menu(
                wid,
                &system_root,
                false
            ))
            .contains(&tr!("lock"))
        );
    });
}

#[test]
fn device_locked_shows_named_toast_and_busy_dialog_with_force_lock() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    let dev = test_luks_device("Vault", true, false, false);

    driver.send(Message::DeviceLocked(
        wid,
        Box::new(dev.clone()),
        false,
        Ok(()),
    ));
    assert!(driver.shows(&tr!("drive-locked", name = "Vault")));

    driver.send(Message::DeviceLocked(
        wid,
        Box::new(dev.clone()),
        false,
        Err(crate::disks::UnmountError::Busy {
            holders: vec!["bash".into()],
        }),
    ));
    assert!(driver.shows(&tr!("drive-is-in-use", name = "Vault")));
    assert!(driver.shows(&tr!("force-lock")));
    assert!(driver.with(|app| matches!(
        app.win(wid).unwrap().dialog,
        Some(WindowDialog::DeviceBusy {
            action: crate::ui::state::DeviceBusyAction::Lock,
            ref holders,
            ..
        }) if holders == &vec!["bash".to_owned()]
    )));

    driver.send(Message::DismissDialog(wid));
    driver.send(Message::DismissToast(wid));
    driver.send(Message::DeviceLocked(wid, Box::new(dev), true, Ok(())));
    assert!(driver.shows(&tr!("drive-locked", name = "Vault")));
}

#[test]
fn sidebar_and_computer_busy_state_sets_and_clears_across_unlock_and_mount() {
    let dir = tempfile::tempdir().unwrap();
    let locked_dev = test_luks_device("Vault", false, true, false);
    let obj_path = locked_dev.object_path.clone().unwrap();
    let cleartext = "/org/freedesktop/UDisks2/block_devices/dm_0".to_owned();

    // Synchronous handler transitions without racing real system D-Bus responses.
    let root = dir.path().to_path_buf();
    let locked_sync = locked_dev.clone();
    let obj_sync = obj_path.clone();
    let cleartext_sync = cleartext.clone();
    let sync_driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        let wid = app.windows[0].id;
        app.devices = Rc::new(vec![locked_sync.clone()]);

        app.handle(Message::ActivateDevice(wid, Box::new(locked_sync.clone())));
        app.handle(Message::UnlockPassphrase(
            wid,
            meridian_toolkit::Secret::from("secret"),
        ));
        app.handle(Message::ConfirmUnlock(wid));
        assert_eq!(
            app.busy_devices.get(&obj_sync),
            Some(&disks::DeviceOp::Unlocking)
        );

        app.handle(Message::ActivateDevice(wid, Box::new(locked_sync)));
        assert!(
            app.win(wid).unwrap().dialog.is_none(),
            "clicking a busy locked drive must not reopen the unlock dialog"
        );

        // While unlock-and-mount is still running, UDisks2 may expose the cleartext volume
        // referencing the same encrypted backing path; it must keep busy/spinner state and
        // must not be pruned by DevicesRefreshed.
        let mut cleartext_unmounted = test_luks_device("Vault", false, false, false);
        cleartext_unmounted.object_path = Some(cleartext_sync.clone());
        cleartext_unmounted.encrypted_path = Some(obj_sync.clone());
        let gen_id = app.devices_generation;
        assert!(app.on_devices_refreshed(gen_id, vec![cleartext_unmounted.clone()]));
        assert_eq!(
            cleartext_unmounted.busy_op(&app.busy_devices),
            Some(disks::DeviceOp::Unlocking)
        );
        assert_eq!(
            app.busy_devices.get(&obj_sync),
            Some(&disks::DeviceOp::Unlocking)
        );

        app.handle(Message::DeviceMounted(
            wid,
            obj_sync.clone(),
            Err(disks::MountError::Drive("mount refused".into())),
        ));
        assert!(!app.busy_devices.contains_key(&obj_sync));
        app
    });
    drop(sync_driver);

    // Verify sidebar, Computer view, and error toast rendering in AppDriver.
    let (mut driver, wid) = driven(dir.path(), &[]);
    let gen_id = driver.with(|app| app.devices_generation);
    driver.send(Message::DevicesRefreshed(gen_id, vec![locked_dev]));
    driver.send(Message::Navigate(wid, 0, Location::Computer));
    assert!(driver.shows("Vault"));

    driver.send(Message::DeviceMounted(
        wid,
        obj_path.clone(),
        Err(disks::MountError::Drive("incorrect passphrase".into())),
    ));
    driver.with(|app| assert!(!app.busy_devices.contains_key(&obj_path)));
    assert!(driver.shows("incorrect passphrase"));
}

#[test]
fn devices_refreshed_prunes_unplugged_busy_device_and_deduplicates_unchanged_updates() {
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let state_dir = state.path().to_path_buf();
    let root = dir.path().to_path_buf();
    let usb = test_luks_device("Vault", false, true, false);
    let obj = usb.object_path.clone().unwrap();

    let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        app.desktop = Some(desktop::Desktop::new(
            app.windows[0].id,
            Vec::new(),
            crate::desktop::displays::Displays::open(&state_dir.join("displays")),
            crate::desktop::positions::Positions::open(&state_dir.join("positions")),
        ));
        let gen_id = app.devices_generation;
        assert!(App::update_changed(
            &mut app,
            Message::DevicesRefreshed(gen_id, vec![usb.clone()])
        ));
        let ptr_before = Rc::as_ptr(&app.devices);

        // Identical refresh preserves Rc::ptr_eq and returns false.
        assert!(!App::update_changed(
            &mut app,
            Message::DevicesRefreshed(gen_id, vec![usb.clone()])
        ));
        assert_eq!(Rc::as_ptr(&app.devices), ptr_before);

        // DevicesChanged and unchanged TrashFullRefreshed / DesktopPlaceFacts do not redraw.
        assert!(!App::update_changed(&mut app, Message::DevicesChanged));
        let next_gen = app.devices_generation;
        assert!(!App::update_changed(
            &mut app,
            Message::DevicesRefreshed(gen_id, Vec::new()),
            // Stale generation ignored without redraw.
        ));
        let trash_full = app.trash_full;
        assert!(!App::update_changed(
            &mut app,
            Message::TrashFullRefreshed(trash_full)
        ));
        assert!(!App::update_changed(
            &mut app,
            Message::DesktopPlaceFacts(HashMap::new())
        ));

        // Spinner toggle updates desktop specials in place without clearing existing facts.
        app.desktop
            .as_mut()
            .unwrap()
            .facts
            .insert("home".to_owned(), desktop::PlaceFacts::default());
        app.set_device_busy(obj.clone(), disks::DeviceOp::Unlocking);
        assert!(app.busy_devices.contains_key(&obj));
        assert!(
            app.desktop
                .as_ref()
                .unwrap()
                .specials
                .iter()
                .any(|s| s.label == "Vault" && s.spinning)
        );
        assert!(app.desktop.as_ref().unwrap().facts.contains_key("home"));

        // Unplugging the drive prunes busy_devices immediately so a later replug is clean.
        assert!(App::update_changed(
            &mut app,
            Message::DevicesRefreshed(next_gen, Vec::new())
        ));
        assert!(!app.busy_devices.contains_key(&obj));

        // Replugging on the same object path starts without a stale spinner.
        assert!(App::update_changed(
            &mut app,
            Message::DevicesRefreshed(next_gen, vec![usb.clone()])
        ));
        assert!(usb.busy_op(&app.busy_devices).is_none());
        assert!(
            app.desktop
                .as_ref()
                .unwrap()
                .specials
                .iter()
                .any(|s| s.label == "Vault" && !s.spinning)
        );
        app
    });
}

#[test]
fn eject_while_active_transfer_targets_drive_opens_transfers_prompt_instead_of_unmounting() {
    let (_dir, mut driver, wid, dev, job_id) = setup_active_usb_transfer();
    assert_eq!(driver.with(|app| app.jobs.running()), 1);

    driver.send(Message::EjectDevice(wid, Box::new(dev.clone())));
    assert!(driver.with(|app| dev.busy_op(&app.busy_devices).is_none()));
    assert!(driver.shows(&tr!("eject-when-finished")));
    assert!(driver.shows(&tr!("cancel-transfers-and-eject")));
    assert!(driver.shows(&tr!("keep-copying")));
    assert!(!driver.shows(&tr!("force-eject")));

    driver.send(Message::DismissDialog(wid));
    driver.send(Message::ForceEjectDevice(wid, Box::new(dev.clone())));
    assert!(
        driver.with(|app| dev.busy_op(&app.busy_devices).is_none()),
        "force eject must never bypass active-transfer protection"
    );
    assert!(driver.with(|app| matches!(
        app.win(wid).unwrap().dialog,
        Some(WindowDialog::DeviceTransfers {
            action: state::DeviceBusyAction::Eject,
            ..
        })
    )));

    driver.send(Message::PauseJob(job_id));
    driver.send(Message::LockDevice(wid, Box::new(dev.clone())));
    assert!(driver.shows(&tr!("lock-when-finished")));
    assert!(driver.shows(&tr!("cancel-transfers-and-lock")));
    assert!(
        driver
            .texts()
            .iter()
            .any(|text| text.contains(&tr!("drive-transfers-paused-warning")))
    );
}

#[test]
fn queue_device_action_auto_ejects_on_clean_finish_and_aborts_on_failure() {
    let (_dir, mut driver, wid, dev, job_id) = setup_active_usb_transfer();
    driver.send(Message::QueueDeviceAction(
        wid,
        Box::new(dev.clone()),
        state::DeviceBusyAction::Eject,
    ));
    assert_eq!(
        driver.with(|app| dev.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::WaitingForTransfers)
    );
    assert!(driver.shows(&tr!("drive-eject-queued", name = "Thumb Drive")));

    finish_job_event(&mut driver, job_id, crate::ops::JobStatus::Done, None);
    assert!(driver.with(|app| app.pending_device_actions.is_empty()));
    assert_eq!(
        driver.with(|app| dev.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::Ejecting)
    );

    let mut immediate_fail = dev.clone();
    immediate_fail.id = "smb:immediate-fail".into();
    immediate_fail.object_path = None;
    immediate_fail.fs_type = spiral_vfs_common::FSTYPE_SMB.into();
    driver.send(Message::EjectDevice(wid, Box::new(immediate_fail.clone())));
    assert_eq!(
        driver.with(|app| immediate_fail.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::Ejecting)
    );
    let mut immediate_lock = immediate_fail;
    immediate_lock.id = "luks:immediate-fail".into();
    driver.send(Message::LockDevice(wid, Box::new(immediate_lock.clone())));
    assert_eq!(
        driver.with(|app| immediate_lock.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::Locking)
    );

    let (_dir2, mut driver2, wid2, dev2, job_id2) = setup_active_usb_transfer();
    driver2.send(Message::QueueDeviceAction(
        wid2,
        Box::new(dev2.clone()),
        state::DeviceBusyAction::Lock,
    ));
    finish_job_event(
        &mut driver2,
        job_id2,
        crate::ops::JobStatus::Failed,
        Some("I/O error".into()),
    );
    assert!(driver2.with(|app| app.pending_device_actions.is_empty()));
    assert_eq!(driver2.with(|app| dev2.busy_op(&app.busy_devices)), None);
    assert!(driver2.texts().iter().any(|text| {
        text.contains(&tr!("drive-lock-queue-aborted", name = "Thumb Drive"))
            && text.contains("I/O error")
    }));
}

#[test]
fn cancel_transfers_and_eject_cancels_active_jobs_and_proceeds_when_stopped() {
    let (_dir, mut driver, wid, dev, job_id) = setup_active_usb_transfer();
    driver.send(Message::CancelTransfersAndDeviceAction(
        wid,
        Box::new(dev.clone()),
        state::DeviceBusyAction::Eject,
    ));
    assert_eq!(
        driver.with(|app| dev.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::Ejecting)
    );
    assert!(driver.with(|app| app.pending_device_actions.contains_key(dev.busy_key())));

    finish_job_event(&mut driver, job_id, crate::ops::JobStatus::Cancelled, None);
    assert!(driver.with(|app| app.pending_device_actions.is_empty()));
    assert_eq!(
        driver.with(|app| dev.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::Ejecting)
    );
    assert!(driver.with(|app| app.device_op_tokens.contains_key(dev.busy_key())));
}

#[test]
fn slow_eject_shows_writing_toast_ignores_stale_token_and_confirms_safe_removal() {
    let dir = tempfile::tempdir().unwrap();
    let dev = test_usb_device(dir.path().to_path_buf());
    let key = dev.busy_key().to_owned();
    let key_setup = key.clone();
    let name_setup = dev.name.clone();
    let (mut driver, wid) = driven_window_as(dir.path(), move |app| {
        let wid = app.windows[0].id;
        app.set_device_busy(key_setup.clone(), disks::DeviceOp::Ejecting);
        app.begin_device_slow_timer(wid, &key_setup, name_setup);
    });
    let token = driver.with(|app| app.device_op_tokens[&key]);

    driver.send(Message::DeviceOpSlow(
        wid,
        key.clone(),
        token.wrapping_add(1),
        dev.name.clone(),
    ));
    assert!(!driver.shows(&tr!("drive-writing-data", name = "Thumb Drive")));

    driver.send(Message::DeviceOpSlow(
        wid,
        key.clone(),
        token,
        dev.name.clone(),
    ));
    assert!(driver.shows(&tr!("drive-writing-data", name = "Thumb Drive")));

    driver.send(Message::DeviceUnmounted(
        wid,
        Some(key.clone()),
        None,
        None,
        Ok(crate::disks::UnmountOutcome::Ejected),
    ));
    assert!(driver.shows(&tr!("drive-safe-to-remove", name = "Thumb Drive")));
    assert!(driver.with(|app| app.busy_devices.is_empty()));

    let key_fast = key.clone();
    let name_fast = dev.name.clone();
    let (mut fast_driver, fast_wid) = driven_window_as(dir.path(), move |app| {
        let wid = app.windows[0].id;
        app.set_device_busy(key_fast.clone(), disks::DeviceOp::Ejecting);
        app.begin_device_slow_timer(wid, &key_fast, name_fast);
    });
    fast_driver.send(Message::DeviceUnmounted(
        fast_wid,
        Some(key),
        None,
        None,
        Ok(crate::disks::UnmountOutcome::Ejected),
    ));
    assert!(fast_driver.shows(&tr!("drive-ejected")));
}

#[test]
fn eject_or_lock_while_already_busy_does_not_reopen_transfers_dialog() {
    let (_dir, mut driver, wid, dev, _job_id) = setup_active_usb_transfer();
    driver.send(Message::QueueDeviceAction(
        wid,
        Box::new(dev.clone()),
        state::DeviceBusyAction::Eject,
    ));
    assert_eq!(
        driver.with(|app| dev.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::WaitingForTransfers)
    );

    driver.send(Message::EjectDevice(wid, Box::new(dev.clone())));
    assert!(
        driver.with(|app| app.win(wid).unwrap().dialog.is_none()),
        "second eject click while waiting for transfers must not reopen dialog"
    );
    driver.send(Message::LockDevice(wid, Box::new(dev.clone())));
    assert!(
        driver.with(|app| app.win(wid).unwrap().dialog.is_none()),
        "lock click while waiting for transfers must not reopen dialog"
    );
    assert_eq!(
        driver.with(|app| dev.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::WaitingForTransfers)
    );

    let (_dir2, mut driver2, wid2, dev2, _job_id2) = setup_active_usb_transfer();
    driver2.send(Message::CancelTransfersAndDeviceAction(
        wid2,
        Box::new(dev2.clone()),
        state::DeviceBusyAction::Eject,
    ));
    assert_eq!(
        driver2.with(|app| dev2.busy_op(&app.busy_devices)),
        Some(disks::DeviceOp::Ejecting)
    );
    driver2.send(Message::EjectDevice(wid2, Box::new(dev2.clone())));
    assert!(
        driver2.with(|app| app.win(wid2).unwrap().dialog.is_none()),
        "eject click while canceling transfers must not reopen dialog"
    );
}
