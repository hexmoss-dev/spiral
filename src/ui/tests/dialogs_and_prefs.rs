use super::*;
use crate::ui::state::Choosing;

#[test]
fn multi_selection_properties_computes_summary_and_ignores_stale_results() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.txt"), "hello").unwrap();
    fs::write(dir.path().join("b.txt"), "world!!").unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::SelectAll(wid));
    driver.send(Message::OpenProperties(wid, None));
    let (count, summary_gen) = driver.with(|app| match &app.windows[0].dialog {
        Some(WindowDialog::MultiProperties {
            entries,
            summary_gen,
            ..
        }) => (entries.len(), *summary_gen),
        other => panic!("expected MultiProperties, got {other:?}"),
    });
    assert_eq!(count, 2);

    driver.send(Message::PropertiesSummaryReady(
        wid,
        summary_gen + 99,
        999,
        999,
    ));
    let after_stale = driver.with(|app| match &app.windows[0].dialog {
        Some(WindowDialog::MultiProperties { summary, .. }) => *summary,
        _ => None,
    });
    assert_ne!(after_stale, Some((999, 999)));

    driver.run_until("multi-properties summary ready", |d| {
        d.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::MultiProperties { summary, .. }) => *summary == Some((12, 2)),
            _ => false,
        })
    });
}

#[test]
fn reveal_from_properties_navigates_and_selects_target() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    let target = sub.join("note.txt");
    fs::write(&target, "hi").unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    let entry = crate::entry::inspect_path(&target, false).unwrap();
    driver.send(Message::OpenProperties(wid, Some(Box::new(entry))));
    driver.send(Message::RevealFromProperties(
        wid,
        sub.clone(),
        Some(target.clone()),
    ));
    driver.run_until("revealed target selected", |d| {
        d.with(|app| {
            app.windows[0].dialog.is_none()
                && app.windows[0].pane().location == Location::Path(sub.clone())
                && app.windows[0]
                    .pane()
                    .selected_entries()
                    .iter()
                    .any(|e| e.path == target)
        })
    });
}

#[test]
fn open_properties_for_path_loads_asynchronously() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("docs");
    fs::create_dir(&folder).unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::OpenPropertiesForPath(wid, folder.clone()));
    driver.run_until("properties loaded off-thread", |d| {
        d.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::Properties { entry, .. }) if entry.path == folder
            )
        })
    });
}

#[test]
fn preferences_handlers_update_terminal_and_desktop_settings() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::OpenPreferences(wid));
    driver.send(Message::PrefTerminal("org.example.Term.desktop".into()));
    driver.send(Message::PrefDesktopSortKey(SortKey::Modified));
    driver.send(Message::PrefDesktopSortReversed);
    driver.send(Message::PrefDesktopMainDisplay("DP-2".into()));

    assert_eq!(crate::prefs::general().terminal, "org.example.Term.desktop");
    let dp = crate::prefs::desktop();
    assert_eq!(dp.sort_key, SortKey::Modified);
    assert!(dp.sort_reversed);
    assert_eq!(dp.main_display, "DP-2");
}

#[test]
fn about_and_shortcuts_describe_summary_and_preferences() {
    let about = SpiralApp::about();
    assert_eq!(about.name, tr!("files"));
    assert_eq!(about.developer, "");
    assert_eq!(about.comments, tr!("about-summary"));
    let sections = SpiralApp::shortcut_sections();
    let has_prefs = sections.iter().any(|section| {
        section.shortcuts.iter().any(|(label, keys)| {
            label == &tr!("preferences") && keys.iter().any(|k| k == "<Control>comma")
        })
    });
    let has_selection_mode = sections.iter().any(|section| {
        section.shortcuts.iter().any(|(label, keys)| {
            label == &tr!("selection-mode") && keys.iter().any(|k| k == "<Control><Shift>s")
        })
    });
    assert!(has_prefs);
    assert!(has_selection_mode);
}

#[test]
fn preferences_search_filters_rows_across_pages() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::OpenPreferences(wid));
    driver.send(Message::SetPreferencesSearch(wid, "every display".into()));
    driver.with(|app| {
        assert!(matches!(
            app.win(wid).unwrap().dialog,
            Some(WindowDialog::Preferences { ref query, .. }) if query == "every display"
        ));
    });
    assert!(driver.shows(&tr!("show-on-every-display")));
    assert!(!driver.shows(&tr!("file-sizes")));
}

#[test]
fn preferences_places_sidebar_on_its_own_tab_and_keeps_desktop_page_aligned() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::OpenPreferences(wid));
    assert!(driver.shows(&tr!("file-sizes")));
    assert!(!driver.shows(&tr!("show-file-system")));

    driver.press(&tr!("sidebar"));
    assert!(driver.shows(&tr!("show-file-system")));
    assert!(driver.shows(&tr!("colour-tags")));

    driver.send(Message::OpenPreferencesAt(wid, 3));
    assert!(driver.shows(&tr!("show-on-every-display")));
}

#[test]
fn folder_chooser_loads_asynchronously_and_ignores_stale_results() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.txt");
    let sub_a = dir.path().join("sub_a");
    let sub_b = dir.path().join("sub_b");
    let nested_a = sub_a.join("nested_a");
    let nested_b = sub_b.join("nested_b");
    fs::write(&file, "hi").unwrap();
    fs::create_dir_all(&nested_a).unwrap();
    fs::create_dir_all(&nested_b).unwrap();

    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::ItemClick(wid, 0, 2, Modifiers::default()));
    driver.send(Message::OpenFolderChooser(wid, Choosing::CopyTo));
    driver.run_until("folder chooser root loaded", |d| {
        d.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::FolderChooser { loading: false, entries, .. })
                    if entries.iter().any(|e| e.path == sub_a)
                        && entries.iter().any(|e| e.path == sub_b)
            )
        })
    });

    driver.send(Message::FolderChooserOpen(wid, sub_a.clone()));
    let stale_gen = driver.with(|app| match &app.windows[0].dialog {
        Some(WindowDialog::FolderChooser { generation, .. }) => *generation,
        _ => panic!("expected folder chooser"),
    });
    driver.send(Message::FolderChooserOpen(wid, sub_b.clone()));
    driver.run_until("folder chooser sub_b loaded", |d| {
        d.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::FolderChooser {
                    current,
                    loading: false,
                    entries,
                    ..
                }) if *current == sub_b && entries.iter().any(|e| e.path == nested_b)
            )
        })
    });

    // A late result from the earlier generation must not overwrite sub_b.
    let stale_entry = entry::inspect_path(&nested_a, false).unwrap();
    driver.send(Message::FolderChooserLoaded {
        win: wid,
        generation: stale_gen,
        dir: sub_b.clone(),
        entries: vec![stale_entry],
        error: None,
    });
    assert!(driver.with(|app| {
        matches!(
            &app.windows[0].dialog,
            Some(WindowDialog::FolderChooser { entries, .. })
                if entries.iter().any(|e| e.path == nested_b)
                    && !entries.iter().any(|e| e.path == nested_a)
        )
    }));
}

#[test]
fn default_app_save_runs_off_thread_and_toasts_on_error() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 1, 900.0, 500.0);
    let main_thread = std::thread::current().id();
    let ran_off_main = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran_off_main);
    let sender = driver.with(|app| app.sender.clone());

    dialog_actions::report_default_app_save(sender, wid, move || {
        flag.store(
            std::thread::current().id() != main_thread,
            Ordering::Relaxed,
        );
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "cannot write mimeapps.list",
        ))
    });

    driver.run_until("default app error toast displayed", |d| {
        d.with(|app| {
            app.win(wid)
                .and_then(|w| w.toast.as_ref())
                .is_some_and(|t| t.message.contains("cannot write mimeapps.list"))
        })
    });
    assert!(
        ran_off_main.load(Ordering::Relaxed),
        "default app save must execute off the UI thread"
    );
}

#[test]
fn folder_chooser_shows_error_and_empty_states() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let empty_sub = dir.path().join("empty");
    let blocked_sub = dir.path().join("blocked");
    fs::create_dir(&empty_sub).unwrap();
    fs::create_dir(&blocked_sub).unwrap();
    fs::write(dir.path().join("sample.txt"), "hello").unwrap();
    fs::set_permissions(&blocked_sub, fs::Permissions::from_mode(0o000)).unwrap();

    let (mut driver, wid) = driven_sized(dir.path(), 0, 900.0, 500.0);
    driver.send(Message::SelectAll(wid));
    driver.send(Message::OpenFolderChooser(wid, Choosing::CopyTo));
    driver.send(Message::FolderChooserOpen(wid, empty_sub.clone()));
    driver.run_until("empty folder loaded", |d| {
        d.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::FolderChooser {
                    current,
                    loading: false,
                    ..
                }) if *current == empty_sub
            )
        })
    });
    let shows_empty = driver.shows(&tr!("folder-is-empty"));

    driver.send(Message::FolderChooserOpen(wid, blocked_sub.clone()));
    driver.run_until("blocked folder loaded", |d| {
        d.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::FolderChooser {
                    current,
                    loading: false,
                    ..
                }) if *current == blocked_sub
            )
        })
    });
    let shows_error = driver.shows(&tr!("could-not-open-folder"));
    let _ = fs::set_permissions(&blocked_sub, fs::Permissions::from_mode(0o755));

    assert!(shows_empty, "empty folder chooser must show empty state");
    assert!(
        shows_error,
        "unreadable folder chooser must show could-not-open-folder error"
    );
}

#[test]
fn open_with_pick_toasts_when_launch_fails() {
    let dir = tempfile::tempdir().unwrap();
    let desktop_path = dir.path().join("broken-launch.desktop");
    fs::write(
        &desktop_path,
        "[Desktop Entry]\nType=Application\nName=Broken Launch\nExec=/nonexistent-spiral-launch-bin %u\n",
    )
    .unwrap();
    let entry = meridian_desktop::DesktopEntry::load("broken-launch.desktop", &desktop_path)
        .expect("desktop entry parses");

    let (mut driver, wid) = driven_sized(dir.path(), 1, 900.0, 500.0);
    driver.send(Message::SelectAll(wid));
    driver.send(Message::OpenWithPick(wid, Box::new(entry)));

    driver.run_until("failed Open With launch displays an error toast", |d| {
        d.with(|app| app.win(wid).and_then(|w| w.toast.as_ref()).is_some())
    });
}
