use std::fs;
use std::path::{Path, PathBuf};

use meridian_toolkit::settings::Settings;
use meridian_toolkit::testing::AppDriver;

use crate::drop_ins::{self, ITEM_MENU};
use crate::location::Location;
use crate::prefs::{self, General};
use crate::tr;
use crate::ui::SpiralApp;
use crate::ui::dialogs::item_menu::item_menu;
use crate::ui::state::{Message, WindowId};

fn write_item_drop_in(data_root: &Path, filename: &str, contents: &str) {
    let dir = data_root.join("spiral").join(ITEM_MENU);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(filename), contents).unwrap();
}

fn spawn_app(folder: &Path) -> (AppDriver<SpiralApp>, WindowId) {
    let start = folder.to_path_buf();
    let mut driver =
        AppDriver::new(move |sender| SpiralApp::headless(sender, Location::Path(start)));
    let wid = driver.with(|app| app.windows()[0].id);
    let expected = Location::Path(folder.to_path_buf());
    driver.run_until("folder loaded", |d| {
        d.with(|app| {
            let pane = app.windows()[0].pane();
            pane.location == expected && pane.listed && !pane.loading
        })
    });
    (driver, wid)
}

fn item_menu_labels(driver: &AppDriver<SpiralApp>, path: &Path) -> Vec<String> {
    let paths = vec![path.to_path_buf()];
    driver.with(|app| {
        item_menu(
            &app.windows()[0],
            &paths,
            &app.devices,
            &app.connect_devices,
            false,
        )
        .into_iter()
        .flatten()
        .map(|item| item.label().to_owned())
        .collect()
    })
}

#[test]
fn preferences_displays_item_drop_ins_and_toggles_context_menu_visibility() {
    let settings_dir = tempfile::tempdir().unwrap();
    prefs::use_folder(settings_dir.path());

    let data_dir = tempfile::tempdir().unwrap();
    write_item_drop_in(
        data_dir.path(),
        "10-regular.desktop",
        "[Desktop Entry]\nType=Application\nName=Send to Archive Tool\nComment=Pack selected text files\nExec=true %F\nMimeType=text/plain;\n",
    );
    write_item_drop_in(
        data_dir.path(),
        "20-opt-in.desktop",
        "[Desktop Entry]\nType=Application\nName=Inspect Checksum\nComment=Compute digest for chosen files\nExec=true %F\nMimeType=text/plain;\nX-Spiral-DefaultDisabled=true\n",
    );
    write_item_drop_in(
        data_dir.path(),
        "30-no-comment.desktop",
        "[Desktop Entry]\nType=Application\nName=Count Lines\nExec=true %F\nMimeType=text/plain;\n",
    );
    let _drop_in_guard = drop_ins::use_data_folders(vec![data_dir.path().to_path_buf()]);

    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("note.txt");
    fs::write(&file, "hello").unwrap();

    let (mut driver, wid) = spawn_app(folder.path());

    let initial_labels = item_menu_labels(&driver, &file);
    assert!(initial_labels.contains(&"Send to Archive Tool".to_owned()));
    assert!(initial_labels.contains(&"Count Lines".to_owned()));
    assert!(!initial_labels.contains(&"Inspect Checksum".to_owned()));

    driver.send(Message::OpenPreferences(wid));
    driver.press(&tr!("behaviour"));
    assert!(driver.shows(&tr!("application-actions")));
    assert!(driver.shows(&tr!("application-actions-description")));
    assert!(driver.shows("Send to Archive Tool"));
    assert!(driver.shows("Pack selected text files"));
    assert!(driver.shows("Inspect Checksum"));
    assert!(driver.shows("Compute digest for chosen files"));
    assert!(driver.shows("Count Lines"));

    driver.press("Inspect Checksum");
    driver.press("Send to Archive Tool");

    let settings_path: PathBuf = settings_dir.path().to_path_buf();
    driver.run_until("drop-in overrides flushed to disk", |_| {
        let on_disk: General = Settings::in_folder(&settings_path).get();
        on_disk.item_menu_drop_ins.get("20-opt-in.desktop") == Some(&true)
            && on_disk.item_menu_drop_ins.get("10-regular.desktop") == Some(&false)
    });

    prefs::use_folder(settings_dir.path());
    let updated_labels = item_menu_labels(&driver, &file);
    assert!(updated_labels.contains(&"Inspect Checksum".to_owned()));
    assert!(updated_labels.contains(&"Count Lines".to_owned()));
    assert!(!updated_labels.contains(&"Send to Archive Tool".to_owned()));

    driver.press("Inspect Checksum");
    driver.press("Send to Archive Tool");
    driver.run_until("drop-in defaults restored on disk", |_| {
        let on_disk: General = Settings::in_folder(&settings_path).get();
        on_disk.item_menu_drop_ins.is_empty()
    });
    prefs::use_folder(settings_dir.path());
    let restored_labels = item_menu_labels(&driver, &file);
    assert!(restored_labels.contains(&"Send to Archive Tool".to_owned()));
    assert!(!restored_labels.contains(&"Inspect Checksum".to_owned()));
}

#[test]
fn preferences_search_finds_item_drop_ins_by_name_and_comment() {
    let settings_dir = tempfile::tempdir().unwrap();
    prefs::use_folder(settings_dir.path());

    let data_dir = tempfile::tempdir().unwrap();
    write_item_drop_in(
        data_dir.path(),
        "opt-in.desktop",
        "[Desktop Entry]\nType=Application\nName=Verify Signature\nComment=Check detached cryptographic proof\nExec=true %f\nX-Spiral-DefaultDisabled=true\n",
    );
    let _drop_in_guard = drop_ins::use_data_folders(vec![data_dir.path().to_path_buf()]);

    let folder = tempfile::tempdir().unwrap();
    let (mut driver, wid) = spawn_app(folder.path());

    driver.send(Message::OpenPreferences(wid));
    driver.send(Message::SetPreferencesSearch(wid, "cryptographic".into()));
    assert!(driver.shows("Verify Signature"));
    assert!(driver.shows("Check detached cryptographic proof"));
    assert!(!driver.shows(&tr!("file-sizes")));
}

#[test]
fn preferences_omits_application_actions_section_when_no_drop_ins_exist() {
    let settings_dir = tempfile::tempdir().unwrap();
    prefs::use_folder(settings_dir.path());

    let empty_data = tempfile::tempdir().unwrap();
    let _drop_in_guard = drop_ins::use_data_folders(vec![empty_data.path().to_path_buf()]);

    let folder = tempfile::tempdir().unwrap();
    let (mut driver, wid) = spawn_app(folder.path());

    driver.send(Message::OpenPreferences(wid));
    driver.press(&tr!("behaviour"));
    assert!(driver.shows(&tr!("context-menu")));
    assert!(!driver.shows(&tr!("application-actions")));
}

#[test]
fn item_menu_groups_submenu_drop_ins_and_prefixes_preferences_rows() {
    let settings_dir = tempfile::tempdir().unwrap();
    prefs::use_folder(settings_dir.path());

    let data_dir = tempfile::tempdir().unwrap();
    write_item_drop_in(
        data_dir.path(),
        "05-inspect.desktop",
        "[Desktop Entry]\nType=Application\nName=Inspect Audio\nExec=true %U\nMimeType=audio/*;\n",
    );
    write_item_drop_in(
        data_dir.path(),
        "org.example.Player-append.desktop",
        "[Desktop Entry]\nType=Application\nName=Add to Queue\nComment=Append selected tracks\nExec=true --append %U\nMimeType=audio/*;\nX-Spiral-DefaultDisabled=true\nX-Spiral-Submenu=Player\nX-Spiral-Order=20\n",
    );
    write_item_drop_in(
        data_dir.path(),
        "org.example.Player-replace.desktop",
        "[Desktop Entry]\nType=Application\nName=Play\nComment=Play selected tracks\nExec=true %U\nMimeType=audio/*;\nX-Spiral-DefaultDisabled=true\nX-Spiral-Submenu=Player\nX-Spiral-Order=10\n",
    );
    let _drop_in_guard = drop_ins::use_data_folders(vec![data_dir.path().to_path_buf()]);

    let folder = tempfile::tempdir().unwrap();
    let track = folder.path().join("song.flac");
    fs::write(&track, b"fLaC").unwrap();

    let (mut driver, wid) = spawn_app(folder.path());

    let initial = item_menu_labels(&driver, &track);
    assert!(initial.contains(&"Inspect Audio".to_owned()));
    assert!(!initial.contains(&"Player".to_owned()));

    driver.send(Message::OpenPreferences(wid));
    driver.press(&tr!("behaviour"));
    assert!(driver.shows("Player: Play"));
    assert!(driver.shows("Player: Add to Queue"));
    driver.press("Player: Play");
    driver.press("Player: Add to Queue");

    let settings_path = settings_dir.path().to_path_buf();
    driver.run_until("submenu drop-ins enabled on disk", |_| {
        let on_disk: General = Settings::in_folder(&settings_path).get();
        on_disk
            .item_menu_drop_ins
            .get("org.example.Player-replace.desktop")
            == Some(&true)
            && on_disk
                .item_menu_drop_ins
                .get("org.example.Player-append.desktop")
                == Some(&true)
    });

    prefs::use_folder(settings_dir.path());
    let enabled = item_menu_labels(&driver, &track);
    assert!(enabled.contains(&"Inspect Audio".to_owned()));
    assert!(enabled.contains(&"Player".to_owned()));
    assert!(!enabled.contains(&"Play".to_owned()));
    assert!(!enabled.contains(&"Add to Queue".to_owned()));

    driver.send(Message::DismissDialog(wid));
    driver.send(Message::OpenItemMenu(wid, 0, 0, (40.0, 40.0), false));
    assert!(driver.shows("Player"));
    assert!(!driver.shows("Add to Queue"));
}
