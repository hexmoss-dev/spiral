use std::fs;
use std::path::Path;

use meridian_toolkit::Modifiers;
use meridian_toolkit::testing::AppDriver;

use crate::enums::{SortKey, ViewMode};
use crate::location::Location;
use crate::tr;
use crate::ui::SpiralApp;
use crate::ui::state::{Message, WindowDialog, WindowId};

fn driven_menu_app(
    dir: &Path,
    files: &[&str],
    folders: &[&str],
) -> (AppDriver<SpiralApp>, WindowId, tempfile::TempDir) {
    let settings = tempfile::tempdir().unwrap();
    crate::prefs::use_folder(settings.path());
    for folder in folders {
        fs::create_dir(dir.join(folder)).unwrap();
    }
    for file in files {
        fs::write(dir.join(file), "body").unwrap();
    }
    let root = dir.to_path_buf();
    let mut driver = AppDriver::with_about(SpiralApp::about(), 960.0, 640.0, move |sender| {
        SpiralApp::for_test(sender, Location::Path(root))
    });
    let wid = driver.with(|app| app.windows()[0].id);
    let listing = crate::folder::load(
        &Location::Path(dir.to_path_buf()),
        false,
        SortKey::Name,
        false,
    );
    let generation = driver.with(|app| app.windows()[0].pane().load_gen);
    driver.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: listing.entries,
        error: None,
        finished: true,
    });
    (driver, wid, settings)
}

fn find_item(
    driver: &AppDriver<SpiralApp>,
    menu_label: &str,
    item_label: &str,
) -> (u32, bool, bool, String, Option<String>) {
    let snapshot = driver.app_menu_snapshot().expect("global menu snapshot");
    let menu = snapshot
        .menus
        .iter()
        .find(|m| m.label == menu_label)
        .unwrap_or_else(|| panic!("menu {menu_label:?} missing"));
    let item = menu
        .items
        .iter()
        .find(|i| i.label == item_label)
        .unwrap_or_else(|| panic!("item {item_label:?} missing in {menu_label:?}"));
    (
        item.id,
        item.enabled,
        item.destructive,
        format!("{:?}", item.toggle),
        item.accelerator.clone(),
    )
}

fn has_item(driver: &AppDriver<SpiralApp>, menu_label: &str, item_label: &str) -> bool {
    let snapshot = driver.app_menu_snapshot().expect("global menu snapshot");
    snapshot
        .menus
        .iter()
        .find(|m| m.label == menu_label)
        .is_some_and(|m| m.items.iter().any(|i| i.label == item_label))
}

fn entry_index(driver: &AppDriver<SpiralApp>, name: &str) -> usize {
    driver.with(|app| {
        app.windows()[0]
            .pane()
            .entries
            .iter()
            .position(|e| e.name == name)
            .unwrap()
    })
}

#[test]
fn snapshot_publishes_app_menu_and_five_top_menus_with_mnemonics() {
    let dir = tempfile::tempdir().unwrap();
    let (driver, _, _settings) = driven_menu_app(dir.path(), &["note.txt"], &["docs"]);
    let snapshot = driver.app_menu_snapshot().expect("global menu snapshot");

    let headers: Vec<(&str, Option<char>)> = snapshot
        .menus
        .iter()
        .map(|menu| (menu.label.as_str(), menu.mnemonic))
        .collect();
    let expected = [
        (tr!("files"), None),
        (tr!("file"), Some('f')),
        (tr!("edit"), Some('e')),
        (tr!("view"), Some('v')),
        (tr!("go"), Some('g')),
        (tr!("window"), Some('w')),
    ];
    let expected_refs: Vec<(&str, Option<char>)> = expected
        .iter()
        .map(|(label, mnemonic)| (label.as_str(), *mnemonic))
        .collect();
    assert_eq!(headers, expected_refs);

    let (_, prefs_enabled, _, _, prefs_accel) =
        find_item(&driver, &tr!("files"), &tr!("preferences"));
    assert!(prefs_enabled);
    assert_eq!(prefs_accel.as_deref(), Some("Ctrl+,"));

    let (_, trash_enabled, trash_destructive, _, trash_accel) =
        find_item(&driver, &tr!("edit"), &tr!("move-to-trash"));
    assert!(!trash_enabled);
    assert!(trash_destructive);
    assert_eq!(trash_accel.as_deref(), Some("Delete"));
}

#[test]
fn selection_drives_file_and_edit_enabled_states() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid, _settings) = driven_menu_app(dir.path(), &["note.txt"], &["docs"]);

    assert!(!find_item(&driver, &tr!("file"), &tr!("open")).1);
    assert!(!find_item(&driver, &tr!("file"), &tr!("open-in-new-tab")).1);
    assert!(!find_item(&driver, &tr!("file"), &tr!("open-in-new-window")).1);
    assert!(find_item(&driver, &tr!("file"), &tr!("new-folder-2")).1);
    assert!(find_item(&driver, &tr!("file"), &tr!("properties")).1);
    assert!(!find_item(&driver, &tr!("edit"), &tr!("cut")).1);
    assert!(!find_item(&driver, &tr!("edit"), &tr!("copy-2")).1);
    assert!(find_item(&driver, &tr!("edit"), &tr!("paste")).1);
    assert!(find_item(&driver, &tr!("edit"), &tr!("select-all")).1);
    assert!(!find_item(&driver, &tr!("edit"), &tr!("rename-2")).1);

    let file_idx = entry_index(&driver, "note.txt");
    driver.send(Message::ItemClick(wid, 0, file_idx, Modifiers::default()));
    assert!(find_item(&driver, &tr!("file"), &tr!("open")).1);
    assert!(!find_item(&driver, &tr!("file"), &tr!("open-in-new-tab")).1);
    assert!(!find_item(&driver, &tr!("file"), &tr!("open-in-new-window")).1);
    assert!(find_item(&driver, &tr!("edit"), &tr!("cut")).1);
    assert!(find_item(&driver, &tr!("edit"), &tr!("copy-2")).1);
    assert!(find_item(&driver, &tr!("edit"), &tr!("rename-2")).1);
    assert!(find_item(&driver, &tr!("edit"), &tr!("move-to-trash")).1);

    let folder_idx = entry_index(&driver, "docs");
    driver.send(Message::ItemClick(wid, 0, folder_idx, Modifiers::default()));
    assert!(find_item(&driver, &tr!("file"), &tr!("open-in-new-tab")).1);
    assert!(find_item(&driver, &tr!("file"), &tr!("open-in-new-window")).1);
}

#[test]
fn special_locations_and_narrow_width_disable_unsupported_actions() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid, _settings) = driven_menu_app(dir.path(), &["note.txt"], &["docs"]);

    driver.send(Message::Navigate(wid, 0, Location::Computer));
    assert!(!find_item(&driver, &tr!("file"), &tr!("new-folder-2")).1);
    assert!(!find_item(&driver, &tr!("file"), &tr!("properties")).1);
    assert!(!find_item(&driver, &tr!("edit"), &tr!("paste")).1);
    assert!(!find_item(&driver, &tr!("edit"), &tr!("search")).1);
    assert!(!find_item(&driver, &tr!("view"), &tr!("sort")).1);
    assert!(!find_item(&driver, &tr!("view"), &tr!("show-hidden-files")).1);
    assert!(!find_item(&driver, &tr!("go"), &tr!("add-to-bookmarks")).1);
    assert!(find_item(&driver, &tr!("go"), &tr!("back")).1);
    assert!(!find_item(&driver, &tr!("go"), &tr!("forward")).1);

    driver.send(Message::Navigate(wid, 0, Location::Trash));
    assert!(!find_item(&driver, &tr!("file"), &tr!("new-folder-2")).1);
    assert!(!find_item(&driver, &tr!("edit"), &tr!("cut")).1);
    assert!(!find_item(&driver, &tr!("edit"), &tr!("rename-2")).1);
    assert!(!find_item(&driver, &tr!("edit"), &tr!("move-to-trash")).1);

    driver.resize(400.0, 640.0);
    assert!(!find_item(&driver, &tr!("view"), &tr!("split-view")).1);
}

#[test]
fn activating_view_menu_items_updates_mode_and_toggles() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, _, _settings) = driven_menu_app(dir.path(), &["note.txt"], &["docs"]);

    assert_eq!(
        find_item(&driver, &tr!("view"), &tr!("grid")).3,
        "Radio(true)"
    );
    assert_eq!(
        find_item(&driver, &tr!("view"), &tr!("list")).3,
        "Radio(false)"
    );
    assert!(!has_item(&driver, &tr!("view"), &tr!("columns")));

    let list_id = find_item(&driver, &tr!("view"), &tr!("list")).0;
    assert!(driver.activate_global_menu_item(list_id));
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().view_mode),
        ViewMode::List
    );
    assert_eq!(
        find_item(&driver, &tr!("view"), &tr!("list")).3,
        "Radio(true)"
    );

    driver.send(Message::PrefColumnView);
    let columns_id = find_item(&driver, &tr!("view"), &tr!("columns")).0;
    assert!(driver.activate_global_menu_item(columns_id));
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().view_mode),
        ViewMode::Columns
    );

    let hidden_id = find_item(&driver, &tr!("view"), &tr!("show-hidden-files")).0;
    assert!(driver.activate_global_menu_item(hidden_id));
    assert!(driver.with(|app| app.windows()[0].pane().show_hidden));
    assert_eq!(
        find_item(&driver, &tr!("view"), &tr!("show-hidden-files")).3,
        "Checkbox(true)"
    );

    let split_id = find_item(&driver, &tr!("view"), &tr!("split-view")).0;
    assert!(driver.activate_global_menu_item(split_id));
    assert_eq!(driver.with(|app| app.windows()[0].tab().panes.len()), 2);
    assert_eq!(
        find_item(&driver, &tr!("view"), &tr!("split-view")).3,
        "Checkbox(true)"
    );

    let details_id = find_item(&driver, &tr!("view"), &tr!("details")).0;
    assert!(driver.activate_global_menu_item(details_id));
    assert!(driver.with(|app| app.windows()[0].details_visible));
    assert_eq!(
        find_item(&driver, &tr!("view"), &tr!("details")).3,
        "Checkbox(true)"
    );
}

#[test]
fn activating_window_go_and_app_menu_items_drives_tabs_and_dialogs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid, _settings) = driven_menu_app(dir.path(), &["note.txt"], &["docs"]);

    assert!(!find_item(&driver, &tr!("window"), &tr!("next-tab")).1);
    assert!(!find_item(&driver, &tr!("window"), &tr!("reopen-closed-tab")).1);

    let new_tab_id = find_item(&driver, &tr!("file"), &tr!("new-tab")).0;
    assert!(driver.activate_global_menu_item(new_tab_id));
    assert_eq!(driver.with(|app| app.windows()[0].tabs.len()), 2);
    assert!(find_item(&driver, &tr!("window"), &tr!("next-tab")).1);
    assert!(find_item(&driver, &tr!("window"), &tr!("previous-tab")).1);

    let prev_tab_id = find_item(&driver, &tr!("window"), &tr!("previous-tab")).0;
    assert!(driver.activate_global_menu_item(prev_tab_id));
    assert_eq!(driver.with(|app| app.windows()[0].active_tab), 0);

    let close_tab_id = find_item(&driver, &tr!("file"), &tr!("close-tab")).0;
    assert!(driver.activate_global_menu_item(close_tab_id));
    assert_eq!(driver.with(|app| app.windows()[0].tabs.len()), 1);
    assert!(find_item(&driver, &tr!("window"), &tr!("reopen-closed-tab")).1);

    let reopen_id = find_item(&driver, &tr!("window"), &tr!("reopen-closed-tab")).0;
    assert!(driver.activate_global_menu_item(reopen_id));
    assert_eq!(driver.with(|app| app.windows()[0].tabs.len()), 2);

    let edit_loc_id = find_item(&driver, &tr!("go"), &tr!("edit-location")).0;
    assert!(driver.activate_global_menu_item(edit_loc_id));
    assert!(driver.with(|app| app.windows()[0].pane().location_editing));

    let prefs_id = find_item(&driver, &tr!("files"), &tr!("preferences")).0;
    assert!(driver.activate_global_menu_item(prefs_id));
    assert!(driver.with(|app| matches!(
        app.win(wid).and_then(|w| w.dialog.as_ref()),
        Some(WindowDialog::Preferences { .. })
    )));
}

#[test]
fn fallback_window_menu_keeps_compact_page_actions_and_folds_top_menus() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid, _settings) = driven_menu_app(dir.path(), &["note.txt"], &["docs"]);

    let before = driver.texts();
    driver.press("Window Menu");
    let after = driver.texts();
    for expected in [
        tr!("new-folder-2"),
        tr!("sort"),
        tr!("show-hidden-files"),
        tr!("selection-mode"),
        tr!("split-view"),
        tr!("file"),
        tr!("edit"),
        tr!("view"),
        tr!("go"),
        tr!("window"),
        tr!("preferences"),
    ] {
        let added = after
            .iter()
            .filter(|text| text.as_str() == expected.as_str())
            .count()
            - before
                .iter()
                .filter(|text| text.as_str() == expected.as_str())
                .count();
        assert_eq!(
            added, 1,
            "expected exactly one {expected:?} entry in fallback window menu"
        );
    }
    assert!(!driver.shows(&tr!("new-window")));
    assert!(!driver.shows(&tr!("undo")));
    assert!(!driver.shows(&tr!("show-all-tabs")));

    driver.press(&tr!("preferences"));
    assert!(driver.with(|app| matches!(
        app.win(wid).and_then(|w| w.dialog.as_ref()),
        Some(WindowDialog::Preferences { .. })
    )));
}

#[test]
fn view_menu_exposes_mode_options_and_single_fallback_view_submenu() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid, _settings) = driven_menu_app(dir.path(), &["note.txt"], &["docs"]);

    assert!(has_item(&driver, &tr!("view"), &tr!("captions-2")));
    assert!(!has_item(&driver, &tr!("view"), &tr!("visible-columns-2")));

    driver.press("Window Menu");
    driver.press(&tr!("view"));
    assert!(driver.shows(&tr!("grid")));
    assert!(driver.shows(&tr!("captions-2")));
    assert!(driver.shows(&tr!("larger-icons")));
    assert!(driver.shows(&tr!("reload")));

    driver.send(Message::SetViewMode(wid, ViewMode::List));
    assert!(has_item(&driver, &tr!("view"), &tr!("visible-columns-2")));
    assert!(!has_item(&driver, &tr!("view"), &tr!("captions-2")));
}
