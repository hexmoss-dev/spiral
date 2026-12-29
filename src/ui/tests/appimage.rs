use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::appimage::elf::{EM_X86_64, host_elf_machine};
use crate::appimage::tests::{remove_trashed_file, synthetic_type2_elf_with_sections};
use crate::appimage::{AppImagePaths, appimage_id};
use crate::ui::dialogs::item_menu::item_menu;

fn synthetic_type2_elf() -> Vec<u8> {
    synthetic_type2_elf_with_sections(host_elf_machine().unwrap_or(EM_X86_64), None)
}

fn isolated_paths(root: &Path) -> AppImagePaths {
    AppImagePaths {
        applications_dir: root.join("Applications"),
        desktop_dir: root.join("share/applications"),
        icons_dir: root.join("share/spiral/appimage-icons"),
        lock_path: root.join("state/spiral/appimages.lock"),
        config_path: root.join("config/org.hexmoss.Spiral/appimages.toml"),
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
            &app.connect_devices,
            false,
        ))
    });
    assert!(!labels.contains(&tr!("install-to-applications")));
    assert!(!labels.contains(&tr!("appimage-settings-menu")));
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
            &app.connect_devices,
            false,
        ))
    });
    assert!(outside_labels.contains(&tr!("install-to-applications")));
    assert!(!outside_labels.contains(&tr!("appimage-settings-menu")));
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
            &app.connect_devices,
            false,
        ))
    });
    assert!(inside_labels.contains(&tr!("appimage-settings-menu")));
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

#[test]
fn appimage_settings_dialog_prefills_upd_info_validates_and_writes_exec() {
    let settings = tempfile::tempdir().unwrap();
    crate::prefs::use_folder(settings.path());
    let env_root = tempfile::tempdir().unwrap();
    let paths = isolated_paths(env_root.path());
    let _paths_guard = crate::appimage::integrate::use_paths(paths.clone());

    fs::create_dir_all(&paths.applications_dir).unwrap();
    let installed = paths.applications_dir.join("Writer.AppImage");
    let raw_upd = b"gh-releases-zsync|hexmoss-dev|writer|latest|Writer-*x86_64*.AppImage.zsync\0";
    fs::write(
        &installed,
        synthetic_type2_elf_with_sections(host_elf_machine().unwrap_or(EM_X86_64), Some(raw_upd)),
    )
    .unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o755)).unwrap();

    crate::prefs::change_general(|g| g.manage_appimages = true);
    let (mut driver, wid) = driven(&paths.applications_dir, &[]);

    driver.send(Message::OpenAppImageSettings(wid, installed.clone()));
    driver.run_until("settings dialog loaded", |d| {
        d.with(|app| {
            matches!(
                app.windows[0].dialog,
                Some(WindowDialog::AppImageSettings(_))
            )
        })
    });

    driver.with(|app| {
        let Some(WindowDialog::AppImageSettings(state)) = &app.windows[0].dialog else {
            panic!("expected AppImageSettings dialog");
        };
        assert_eq!(
            state.config.update_url,
            "https://github.com/hexmoss-dev/writer"
        );
        assert_eq!(state.config.asset_pattern, "Writer-*x86_64*.AppImage");
        assert!(!state.config.auto_update);
    });
    assert!(driver.shows(&tr!("appimage-check-for-updates")));
    assert!(driver.shows(&tr!("appimage-auto-update")));

    let url_pill = driver
        .drawn_background_of_key("appimage-update-url")
        .expect("Update URL entry rendered");
    assert!(
        url_pill.rect.width >= 340.0,
        "Update URL entry should be wide enough for forge URLs: {}",
        url_pill.rect.width
    );

    // Invalid HTTP URL shows validation error and blocks Save.
    driver.send(Message::AppImageSettingsUpdateUrl(
        wid,
        "http://insecure.example/repo".to_owned(),
    ));
    assert!(driver.shows(&tr!("appimage-error-https-only")));
    driver.send(Message::SaveAppImageSettings(wid));
    assert!(driver.with(|app| matches!(
        app.windows[0].dialog,
        Some(WindowDialog::AppImageSettings(_))
    )));

    // Restore valid HTTPS URL, enable auto-update, add launch args & env vars, and Save.
    driver.send(Message::AppImageSettingsUpdateUrl(
        wid,
        "https://github.com/hexmoss-dev/writer".to_owned(),
    ));
    driver.send(Message::AppImageSettingsToggleAutoUpdate(wid));
    driver.send(Message::AppImageSettingsLaunchArgs(
        wid,
        "--ozone-platform=wayland".to_owned(),
    ));
    driver.send(Message::AppImageSettingsEnvVars(
        wid,
        "APP_MODE=fast".to_owned(),
    ));
    driver.send(Message::SaveAppImageSettings(wid));

    let id = appimage_id(installed.file_name().unwrap());
    let desktop_file = paths.desktop_file(&id);
    driver.run_until("settings persisted and desktop entry updated", |_| {
        paths.config_path.is_file() && desktop_file.is_file()
    });
    assert!(driver.with(|app| app.windows[0].dialog.is_none()));

    let desktop_text = fs::read_to_string(&desktop_file).unwrap();
    assert!(desktop_text.contains("env APP_MODE=fast"));
    assert!(desktop_text.contains("--ozone-platform=wayland"));

    let store = crate::appimage::config::load_store(&paths.config_path).unwrap();
    let saved = store.apps.get("Writer.AppImage").expect("saved config");
    assert!(saved.auto_update);
    assert_eq!(saved.launch_args, "--ozone-platform=wayland");
    assert_eq!(saved.env_vars, "APP_MODE=fast");
}

#[test]
fn appimage_update_errors_render_localized_sentences() {
    use crate::appimage::UpdateError;
    use crate::ui::dialogs::appimage_settings::update_error_message;

    let cases = [
        UpdateError::NonHttpsUrl,
        UpdateError::InvalidUrl("bad".to_owned()),
        UpdateError::TooManyRedirects,
        UpdateError::Http("connection timed out".to_owned()),
        UpdateError::HttpStatus(404),
        UpdateError::HttpStatus(503),
        UpdateError::ResponseTooLarge,
        UpdateError::InvalidMetadata("eof".to_owned()),
        UpdateError::NoMatchingAsset,
        UpdateError::InvalidAppImage,
        UpdateError::WrongArchitecture,
        UpdateError::ChecksumMismatch,
        UpdateError::Io("disk full".to_owned()),
    ];
    for err in &cases {
        let msg = update_error_message(err);
        let first = msg.chars().next().expect("non-empty error message");
        assert!(
            first.is_uppercase(),
            "update error message must be sentence-cased: {msg:?}"
        );
        assert!(
            msg.ends_with('.'),
            "update error message must end with a period: {msg:?}"
        );
    }
    assert_eq!(
        update_error_message(&UpdateError::HttpStatus(404)),
        tr!("appimage-update-error-not-found")
    );
    assert_eq!(
        update_error_message(&UpdateError::HttpStatus(503)),
        tr!("appimage-update-error-http", status = 503)
    );

    let settings = tempfile::tempdir().unwrap();
    crate::prefs::use_folder(settings.path());
    let env_root = tempfile::tempdir().unwrap();
    let paths = isolated_paths(env_root.path());
    let _paths_guard = crate::appimage::integrate::use_paths(paths.clone());

    fs::create_dir_all(&paths.applications_dir).unwrap();
    let installed = paths.applications_dir.join("Check.AppImage");
    fs::write(&installed, synthetic_type2_elf()).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o755)).unwrap();
    crate::prefs::change_general(|g| g.manage_appimages = true);

    let (mut driver, wid) = driven(&paths.applications_dir, &[]);
    driver.send(Message::OpenAppImageSettings(wid, installed));
    driver.run_until("settings dialog loaded", |d| {
        d.with(|app| {
            matches!(
                app.windows[0].dialog,
                Some(WindowDialog::AppImageSettings(_))
            )
        })
    });
    let gen_id = driver.with(|app| match &app.windows[0].dialog {
        Some(WindowDialog::AppImageSettings(state)) => state.generation,
        _ => panic!("expected AppImageSettings dialog"),
    });
    driver.send(Message::AppImageUpdateChecked {
        win: wid,
        generation: gen_id,
        result: Err(UpdateError::HttpStatus(404)),
    });
    assert!(driver.shows(&tr!("appimage-update-error-not-found")));
}
