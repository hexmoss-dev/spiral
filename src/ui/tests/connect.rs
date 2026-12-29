use std::sync::{Arc, Mutex};

use super::*;
use crate::dbus::connect::{ConnectClient, ConnectDevice, ConnectTransport, SendFilesError};
use crate::ui::dialogs::item_menu::item_menu;
use crate::ui::state::DesktopOutput;

type SentLog = Arc<Mutex<Vec<(String, Vec<PathBuf>)>>>;

fn online_peers() -> Vec<ConnectDevice> {
    vec![
        ConnectDevice {
            id: "peer-tablet".to_owned(),
            name: "pipa".to_owned(),
            transport: ConnectTransport::Lan,
        },
        ConnectDevice {
            id: "peer-laptop".to_owned(),
            name: "thinkpad".to_owned(),
            transport: ConnectTransport::Tailscale,
        },
    ]
}

fn driven_with(
    dir: &Path,
    names: &[&str],
    setup: impl FnOnce(&mut SpiralApp) + 'static,
) -> (meridian_toolkit::testing::AppDriver<SpiralApp>, WindowId) {
    for name in names {
        fs::write(dir.join(name), "").unwrap();
    }
    let root = dir.to_path_buf();
    let mut driver = meridian_toolkit::testing::AppDriver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        setup(&mut app);
        app
    });
    let wid = driver.with(|app| app.windows[0].id);
    load_pane_sync(&mut driver, wid, 0, 0, &Location::Path(dir.to_path_buf()));
    (driver, wid)
}

#[test]
fn file_manager_item_menu_shows_send_to_device_only_with_online_peers() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Photos");
    fs::create_dir(&folder).unwrap();
    let file = dir.path().join("report.pdf");
    let (mut driver, wid) = driven(dir.path(), &["report.pdf"]);

    let labels = |driver: &meridian_toolkit::testing::AppDriver<SpiralApp>, paths: &[PathBuf]| {
        driver.with(|app| {
            menu_labels(item_menu(
                &app.windows[0],
                paths,
                &app.devices,
                &app.connect_devices,
                false,
            ))
        })
    };

    // Hidden while Connectivity is stopped, disabled, or has no online peers.
    assert!(!labels(&driver, std::slice::from_ref(&file)).contains(&tr!("send-to-device")));
    assert!(!labels(&driver, std::slice::from_ref(&folder)).contains(&tr!("send-to-device")));

    driver.send(Message::ConnectDevicesChanged(online_peers()));
    assert!(labels(&driver, std::slice::from_ref(&file)).contains(&tr!("send-to-device")));
    assert!(labels(&driver, std::slice::from_ref(&folder)).contains(&tr!("send-to-device")));
    assert!(labels(&driver, &[file.clone(), folder.clone()]).contains(&tr!("send-to-device")));

    // Opening the item menu renders the Send to Device submenu entry.
    driver.send(Message::OpenItemMenu(wid, 0, 0, (24.0, 24.0), false));
    assert!(driver.shows(&tr!("send-to-device")));
    driver.press(&tr!("send-to-device"));
    assert!(driver.shows("pipa (LAN)"));
    assert!(driver.shows("thinkpad (Tailscale)"));

    // Clearing online peers hides Send to Device again.
    driver.send(Message::ConnectDevicesChanged(Vec::new()));
    assert!(!labels(&driver, std::slice::from_ref(&file)).contains(&tr!("send-to-device")));
}

#[test]
fn connect_devices_update_changed_redraws_only_while_item_menu_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("notes.txt");
    fs::write(&file, "").unwrap();

    let (driver, _) = driven(dir.path(), &[]);
    let sender = driver.sender();
    let mut app = SpiralApp::for_test(sender, Location::Path(dir.path().to_path_buf()));
    let wid = app.windows[0].id;
    let peers = online_peers();

    // No item menu open -> state updates without requesting a redraw.
    assert!(!App::update_changed(
        &mut app,
        Message::ConnectDevicesChanged(peers.clone()),
    ));
    assert_eq!(app.connect_devices.as_slice(), peers.as_slice());

    // Identical update -> never redraws even with an item menu open.
    app.windows[0].context_menu = Some(ContextMenu::Item {
        at: (10.0, 10.0),
        paths: vec![file],
        by_finger: false,
    });
    assert!(!App::update_changed(
        &mut app,
        Message::ConnectDevicesChanged(peers),
    ));

    // Real change while item menu is open -> triggers redraw.
    assert!(App::update_changed(
        &mut app,
        Message::ConnectDevicesChanged(Vec::new()),
    ));
    assert!(app.connect_devices.is_empty());
    let _ = wid;
}

#[test]
fn item_menu_hides_send_to_device_in_trash_and_network() {
    let dir = tempfile::tempdir().unwrap();
    let local_file = dir.path().join("notes.txt");
    let (mut driver, wid) = driven(dir.path(), &["notes.txt"]);
    driver.send(Message::ConnectDevicesChanged(online_peers()));

    driver.send(Message::Navigate(wid, 0, Location::Trash));
    let trash_gen = driver.with(|app| app.windows[0].pane().load_gen);
    let trashed_entry = FileEntry {
        path: local_file.clone(),
        name: "notes.txt".to_owned(),
        display_name: "notes.txt".to_owned(),
        trash_original: Some(PathBuf::from("/home/alice/notes.txt")),
        ..Default::default()
    };
    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation: trash_gen,
        entries: vec![trashed_entry],
        error: None,
        finished: true,
    });
    driver.with(|app| {
        let labels = menu_labels(item_menu(
            &app.windows[0],
            std::slice::from_ref(&local_file),
            &app.devices,
            &app.connect_devices,
            false,
        ));
        assert!(!labels.contains(&tr!("send-to-device")));
    });

    let remote_entry = FileEntry {
        path: PathBuf::from("/network/smb-host"),
        name: "NAS".to_owned(),
        display_name: "NAS".to_owned(),
        is_dir: true,
        target_uri: Some("smb://nas.local/share".to_owned()),
        ..Default::default()
    };
    driver.send(Message::Navigate(wid, 0, Location::Network));
    let net_gen = driver.with(|app| app.windows[0].pane().load_gen);
    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation: net_gen,
        entries: vec![remote_entry.clone()],
        error: None,
        finished: true,
    });
    driver.with(|app| {
        let labels = menu_labels(item_menu(
            &app.windows[0],
            std::slice::from_ref(&remote_entry.path),
            &app.devices,
            &app.connect_devices,
            false,
        ));
        assert!(!labels.contains(&tr!("send-to-device")));
    });
}

#[test]
fn item_menu_and_send_filter_mixed_local_and_virtual_entries() {
    let dir = tempfile::tempdir().unwrap();
    let local_file = dir.path().join("notes.txt");
    fs::write(&local_file, "").unwrap();
    let sent: SentLog = Arc::new(Mutex::new(Vec::new()));
    let sent_ref = Arc::clone(&sent);
    let fav_gen = 999_u64;
    let mut driver = meridian_toolkit::testing::AppDriver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Favorites);
        let (client, task) = ConnectClient::for_test(move |device_id, paths| {
            sent_ref.lock().unwrap().push((device_id, paths));
            Ok("xfer-42".to_owned())
        });
        app.connect = Some(client);
        app.background_watches.connect_task = Some(task);
        let pane = app.windows[0].pane_mut();
        pane.load_cancel.cancel();
        pane.load_gen = fav_gen;
        pane.loading = true;
        pane.listed = false;
        app
    });
    let wid = driver.with(|app| app.windows[0].id);
    driver.send(Message::ConnectDevicesChanged(online_peers()));

    let remote_entry = FileEntry {
        path: PathBuf::from("/network/smb-host"),
        name: "NAS".to_owned(),
        display_name: "NAS".to_owned(),
        is_dir: true,
        target_uri: Some("smb://nas.local/share".to_owned()),
        ..Default::default()
    };
    let local_entry = crate::entry::inspect_path(&local_file, false).unwrap();
    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation: fav_gen,
        entries: vec![local_entry, remote_entry.clone()],
        error: None,
        finished: true,
    });
    assert_eq!(driver.with(|app| app.windows[0].pane().entries.len()), 2);
    driver.with(|app| {
        let only_virtual = menu_labels(item_menu(
            &app.windows[0],
            &[
                PathBuf::from("trash:///gone.txt"),
                remote_entry.path.clone(),
            ],
            &app.devices,
            &app.connect_devices,
            false,
        ));
        assert!(!only_virtual.contains(&tr!("send-to-device")));

        let mixed = menu_labels(item_menu(
            &app.windows[0],
            &[local_file.clone(), remote_entry.path.clone()],
            &app.devices,
            &app.connect_devices,
            false,
        ));
        assert!(mixed.contains(&tr!("send-to-device")));
    });

    driver.send(Message::SendToDevice {
        win: wid,
        device_id: "peer-tablet".to_owned(),
        device_name: "pipa".to_owned(),
        paths: vec![
            local_file.clone(),
            PathBuf::from("trash:///deleted.txt"),
            PathBuf::from("smb://nas/share/doc.txt"),
        ],
    });
    driver.run_until("send dispatched", |_| !sent.lock().unwrap().is_empty());
    assert_eq!(
        sent.lock().unwrap().as_slice(),
        &[("peer-tablet".to_owned(), vec![local_file])]
    );
    assert!(driver.with(|app| app.windows[0].toast.is_none()));
}

#[test]
fn send_to_device_shows_error_toast_on_failure_and_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("archive.tar.zst");

    // Without an active Connect client, sending reports Connectivity unavailable.
    let (mut unavailable_driver, wid) = driven(dir.path(), &["archive.tar.zst"]);
    unavailable_driver.send(Message::SendToDevice {
        win: wid,
        device_id: "peer-tablet".to_owned(),
        device_name: "pipa".to_owned(),
        paths: vec![file.clone()],
    });
    assert!(unavailable_driver.shows(&tr!("send-to-device-unavailable", device = "pipa")));

    // Remote failure displays the error detail in a toast.
    let (mut failing_driver, wid) = driven_with(dir.path(), &[], |app| {
        let (client, task) = ConnectClient::for_test(|_, _| {
            Err(SendFilesError::Remote("peer unreachable".to_owned()))
        });
        app.connect = Some(client);
        app.background_watches.connect_task = Some(task);
    });
    failing_driver.send(Message::SendToDevice {
        win: wid,
        device_id: "peer-tablet".to_owned(),
        device_name: "pipa".to_owned(),
        paths: vec![file],
    });
    failing_driver.run_until("failure toast shown", |d| {
        d.shows(&tr!(
            "send-to-device-failed",
            device = "pipa",
            detail = "peer unreachable"
        ))
    });
}

#[test]
fn desktop_icons_item_menu_shows_send_to_device_and_sends_selection() {
    let dir = tempfile::tempdir().unwrap();
    let kept = tempfile::tempdir().unwrap();
    let folder = dir.path().join("Project");
    fs::create_dir(&folder).unwrap();
    let file = dir.path().join("notes.md");

    let sent: SentLog = Arc::new(Mutex::new(Vec::new()));
    let sent_ref = Arc::clone(&sent);
    let kept_path = kept.path().to_path_buf();
    let (mut driver, wid) = driven_as(dir.path(), &["notes.md"], move |app| {
        app.windows[0].kind = WindowKind::Desktop;
        let output = DesktopOutput {
            name: "HEADLESS-1".to_owned(),
            description: String::new(),
            x: 0,
            y: 0,
            width: 1280,
            height: 800,
        };
        app.desktop = Some(super::super::desktop::Desktop::new(
            app.windows[0].id,
            vec![output],
            crate::desktop::displays::Displays::open(&kept_path.join("displays")),
            crate::desktop::positions::Positions::open(&kept_path.join("positions")),
        ));
        let (client, task) = ConnectClient::for_test(move |device_id, paths| {
            sent_ref.lock().unwrap().push((device_id, paths));
            Err(SendFilesError::Remote("connection refused".to_owned()))
        });
        app.connect = Some(client);
        app.background_watches.connect_task = Some(task);
    });

    // Hidden on desktop icons when no online peers exist.
    driver.with(|app| {
        let labels = menu_labels(item_menu(
            &app.windows[0],
            &[file.clone(), folder.clone()],
            &app.devices,
            &app.connect_devices,
            false,
        ));
        assert!(!labels.contains(&tr!("send-to-device")));
    });

    // Visible on desktop icons once online paired peers are present.
    driver.send(Message::ConnectDevicesChanged(online_peers()));
    driver.with(|app| {
        let labels = menu_labels(item_menu(
            &app.windows[0],
            &[file.clone(), folder.clone()],
            &app.devices,
            &app.connect_devices,
            false,
        ));
        assert!(labels.contains(&tr!("send-to-device")));
    });

    // Desktop right-click menu renders over desktop surface and dispatches SendFiles.
    driver.send(Message::OpenItemMenu(wid, 0, 0, (40.0, 40.0), false));
    assert!(driver.shows(&tr!("send-to-device")));

    driver.send(Message::SendToDevice {
        win: wid,
        device_id: "peer-laptop".to_owned(),
        device_name: "thinkpad".to_owned(),
        paths: vec![file.clone(), folder.clone()],
    });
    driver.run_until("desktop send error toast shown", |d| {
        d.shows(&tr!(
            "send-to-device-failed",
            device = "thinkpad",
            detail = "connection refused"
        ))
    });
    assert_eq!(
        sent.lock().unwrap().as_slice(),
        &[("peer-laptop".to_owned(), vec![file, folder])]
    );
    driver.with(|app| {
        let (_, toast, _) = dialogs::desktop_parts(
            &app.windows[0],
            None,
            &app.devices,
            &app.connect_devices,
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
}
