use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::appimage::{AppImagePaths, appimage_id};
use crate::ui::dialogs::item_menu::item_menu;

fn synthetic_type2_elf() -> Vec<u8> {
    let mut buf = vec![0u8; 128];
    buf[..6].copy_from_slice(b"\x7fELF\x02\x01");
    buf[8..11].copy_from_slice(b"AI\x02");
    buf[0x28..0x30].copy_from_slice(&128u64.to_le_bytes());
    buf[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
    buf[0x3c..0x3e].copy_from_slice(&0u16.to_le_bytes());
    buf
}

fn isolated_paths(root: &Path) -> AppImagePaths {
    AppImagePaths {
        applications_dir: root.join("Applications"),
        desktop_dir: root.join("share/applications"),
        icons_dir: root.join("share/spiral/appimage-icons"),
        lock_path: root.join("state/spiral/appimages.lock"),
    }
}

fn remove_trashed_file(trashed: &Path) {
    let _ = fs::remove_file(trashed);
    if let (Some(files_dir), Some(name)) = (trashed.parent(), trashed.file_name())
        && let Some(trash_dir) = files_dir.parent()
    {
        let mut info = name.to_os_string();
        info.push(".trashinfo");
        let _ = fs::remove_file(trash_dir.join("info").join(info));
    }
}

#[test]
fn appimage_management_defaults_off_with_no_menu_or_dialog_changes() {
    let settings = tempfile::tempdir().unwrap();
    crate::prefs::use_folder(settings.path());
    let env_root = tempfile::tempdir().unwrap();
    let _paths_guard = crate::appimage::integrate::use_paths(isolated_paths(env_root.path()));

    let dir = tempfile::tempdir().unwrap();
    let app_file = dir.path().join("Editor.AppImage");
    fs::write(&app_file, synthetic_type2_elf()).unwrap();
    fs::set_permissions(&app_file, fs::Permissions::from_mode(0o644)).unwrap();

    assert!(!crate::prefs::manage_appimages());
    let (mut driver, wid) = driven(dir.path(), &[]);

    let labels = driver.with(|app| {
        menu_labels(item_menu(
            &app.windows[0],
            std::slice::from_ref(&app_file),
            &app.devices,
            false,
        ))
    });
    assert!(!labels.contains(&tr!("install-to-applications")));
    assert!(!labels.contains(&tr!("uninstall-appimage-menu")));

    driver.send(Message::ItemActivate(wid, 0, 0));
    assert!(driver.with(|app| matches!(
        app.windows[0].dialog,
        Some(WindowDialog::TrustExecutable { .. })
    )));
    assert!(!driver.with(|app| matches!(
        app.windows[0].dialog,
        Some(WindowDialog::AppImageOpen { .. })
    )));

    driver.send(Message::OpenPreferences(wid));
    driver.press(&tr!("behaviour"));
    assert!(driver.shows(&tr!("appimage-management")));
}

#[test]
fn appimage_management_opt_in_drives_open_dialog_install_and_uninstall() {
    let settings = tempfile::tempdir().unwrap();
    crate::prefs::use_folder(settings.path());
    let data_home = meridian_dirs::data_home();
    fs::create_dir_all(&data_home).unwrap();
    let env_root = tempfile::tempdir_in(&data_home).unwrap();
    let paths = isolated_paths(env_root.path());
    let _paths_guard = crate::appimage::integrate::use_paths(paths.clone());

    let downloads = tempfile::tempdir().unwrap();
    let app_file = downloads.path().join("Studio.AppImage");
    fs::write(&app_file, synthetic_type2_elf()).unwrap();
    fs::set_permissions(&app_file, fs::Permissions::from_mode(0o644)).unwrap();

    let (mut driver, wid) = driven(downloads.path(), &[]);
    driver.send(Message::OpenPreferences(wid));
    driver.press(&tr!("behaviour"));
    driver.press(&tr!("appimage-management"));
    assert!(crate::prefs::manage_appimages());
    driver.send(Message::DismissDialog(wid));

    // Context menu outside ~/Applications offers Install to Applications.
    let outside_labels = driver.with(|app| {
        menu_labels(item_menu(
            &app.windows[0],
            std::slice::from_ref(&app_file),
            &app.devices,
            false,
        ))
    });
    assert!(outside_labels.contains(&tr!("install-to-applications")));
    assert!(!outside_labels.contains(&tr!("uninstall-appimage-menu")));

    // Activating outside ~/Applications opens the Install and Run / Run Once / Cancel dialog.
    driver.send(Message::ItemActivate(wid, 0, 0));
    assert!(driver.with(|app| matches!(
        &app.windows[0].dialog,
        Some(WindowDialog::AppImageOpen { path, .. }) if *path == app_file
    )));
    assert!(driver.shows(&tr!("install-and-run")));
    assert!(driver.shows(&tr!("run-once")));
    assert!(driver.shows(&tr!("cancel")));

    // Installing moves into ~/Applications, marks +x, and writes managed .desktop.
    let installed_path = paths.applications_dir.join("Studio.AppImage");
    let id = appimage_id(installed_path.file_name().unwrap());
    let desktop_file = paths.desktop_file(&id);
    driver.send(Message::InstallAppImage(wid, app_file.clone(), false));
    driver.run_until("AppImage installed and integrated", |_| {
        installed_path.is_file() && desktop_file.is_file() && !app_file.exists()
    });
    assert_ne!(
        fs::metadata(&installed_path).unwrap().permissions().mode() & 0o111,
        0
    );

    // Navigating to ~/Applications uses localized label and exposes Uninstall... in menu.
    let apps_loc = Location::Path(paths.applications_dir.clone());
    assert_eq!(apps_loc.display_name(), tr!("applications"));
    assert!(
        apps_loc
            .crumbs()
            .last()
            .is_some_and(|(_, label, _)| label == &tr!("applications"))
    );

    driver.send(Message::Navigate(wid, 0, apps_loc.clone()));
    load_pane_sync(&mut driver, wid, 0, 0, &apps_loc);

    let inside_labels = driver.with(|app| {
        menu_labels(item_menu(
            &app.windows[0],
            std::slice::from_ref(&installed_path),
            &app.devices,
            false,
        ))
    });
    assert!(inside_labels.contains(&tr!("uninstall-appimage-menu")));
    assert!(!inside_labels.contains(&tr!("install-to-applications")));

    // Activating an already-installed AppImage inside ~/Applications does not show a prompt.
    driver.send(Message::ItemActivate(wid, 0, 0));
    assert!(driver.with(|app| app.windows[0].dialog.is_none()));

    // Uninstall confirmation moves to Trash and removes managed desktop entry.
    driver.send(Message::AskUninstallAppImage(
        wid,
        installed_path.clone(),
        "Studio.AppImage".into(),
    ));
    assert!(driver.with(|app| matches!(
        app.windows[0].dialog,
        Some(WindowDialog::ConfirmUninstallAppImage { .. })
    )));
    assert!(driver.shows(&tr!("uninstall-appimage")));

    let trashed_before: Vec<PathBuf> = crate::trash::list()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    driver.send(Message::ConfirmUninstallAppImage(wid));
    driver.run_until("AppImage uninstalled", |_| {
        !installed_path.exists() && !desktop_file.exists()
    });
    for entry in crate::trash::list() {
        if !trashed_before.contains(&entry.path)
            && entry.trash_original.as_deref() == Some(installed_path.as_path())
        {
            remove_trashed_file(&entry.path);
        }
    }
}

#[test]
fn appimage_open_dialog_stacks_full_width_action_buttons_across_widths() {
    let settings = tempfile::tempdir().unwrap();
    crate::prefs::use_folder(settings.path());
    let env_root = tempfile::tempdir().unwrap();
    let _paths_guard = crate::appimage::integrate::use_paths(isolated_paths(env_root.path()));

    let downloads = tempfile::tempdir().unwrap();
    let app_file = downloads.path().join("DemoStudio-1.0-x86_64.AppImage");
    fs::write(&app_file, synthetic_type2_elf()).unwrap();
    fs::set_permissions(&app_file, fs::Permissions::from_mode(0o644)).unwrap();
    crate::prefs::change_general(|g| g.manage_appimages = true);

    for (width, height, min_btn_w) in [(1000.0, 680.0, 300.0), (360.0, 640.0, 260.0)] {
        let root = downloads.path().to_path_buf();
        let mut driver = meridian_toolkit::testing::AppDriver::with_size(width, height, |sender| {
            SpiralApp::for_test(sender, Location::Path(root))
        });
        let wid = driver.with(|app| app.windows[0].id);
        load_pane_sync(
            &mut driver,
            wid,
            0,
            0,
            &Location::Path(downloads.path().to_path_buf()),
        );
        driver.send(Message::ItemActivate(wid, 0, 0));

        assert!(driver.shows(&tr!("install-and-run")));
        assert!(driver.shows(&tr!("run-once")));
        assert!(driver.shows(&tr!("cancel")));

        let install = driver
            .drawn_background_of_key("appimage-install-and-run")
            .expect("Install and Run button rendered");
        let run_once = driver
            .drawn_background_of_key("appimage-run-once")
            .expect("Run Once button rendered");
        assert!(
            install.rect.width >= min_btn_w,
            "Install and Run button too narrow at {width}x{height}: {}",
            install.rect.width
        );
        assert!(
            run_once.rect.width >= min_btn_w,
            "Run Once button too narrow at {width}x{height}: {}",
            run_once.rect.width
        );
        assert!(
            run_once.rect.y > install.rect.y,
            "Run Once should stack below Install and Run"
        );
    }
}
