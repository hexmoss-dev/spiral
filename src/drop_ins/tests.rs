use super::*;

fn write_entry(dir: &Path, filename: &str, name: &str, body: &str) {
    std::fs::write(
        dir.join(filename),
        format!("[Desktop Entry]\nType=Application\nName={name}\n{body}\n"),
    )
    .unwrap();
}

#[test]
fn menu_cache_hits_within_ttl_and_reloads_on_dir_change_or_expiry() {
    MENU_CACHE.with(|cache| cache.borrow_mut().clear());
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    write_entry(dir_a.path(), "a.desktop", "Alpha", "Exec=true");
    write_entry(dir_b.path(), "b.desktop", "Beta", "Exec=true");

    let start = Instant::now();
    let mut loads = 0u32;
    let first = menu_entries_at(
        "test-menu",
        vec![dir_a.path().to_path_buf()],
        start,
        |dirs| {
            loads += 1;
            load(dirs)
        },
    );
    assert_eq!(loads, 1);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].name(), "Alpha");

    let second = menu_entries_at(
        "test-menu",
        vec![dir_a.path().to_path_buf()],
        start + Duration::from_secs(1),
        |dirs| {
            loads += 1;
            load(dirs)
        },
    );
    assert_eq!(loads, 1);
    assert_eq!(second.len(), 1);

    let third = menu_entries_at(
        "test-menu",
        vec![dir_b.path().to_path_buf()],
        start + Duration::from_secs(1),
        |dirs| {
            loads += 1;
            load(dirs)
        },
    );
    assert_eq!(loads, 2);
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].name(), "Beta");

    let fourth = menu_entries_at(
        "test-menu",
        vec![dir_b.path().to_path_buf()],
        start + Duration::from_secs(1) + CACHE_TTL,
        |dirs| {
            loads += 1;
            load(dirs)
        },
    );
    assert_eq!(loads, 3);
    assert_eq!(fourth.len(), 1);
    MENU_CACHE.with(|cache| cache.borrow_mut().clear());
}

#[test]
fn load_deduplicates_skips_hidden_and_sorts_entries() {
    let high = tempfile::tempdir().unwrap();
    let low = tempfile::tempdir().unwrap();
    write_entry(high.path(), "20-second.desktop", "Override", "Exec=true");
    write_entry(
        high.path(),
        "10-hidden.desktop",
        "Hidden",
        "Exec=true\nNoDisplay=true",
    );
    write_entry(low.path(), "20-second.desktop", "Shadowed", "Exec=true");
    write_entry(low.path(), "05-first.desktop", "First", "Exec=true");

    let loaded = load(&[high.path().to_path_buf(), low.path().to_path_buf()]);
    let names: Vec<String> = loaded.into_iter().map(|entry| entry.name()).collect();
    assert_eq!(names, vec!["First", "Override"]);
}

#[test]
fn load_orders_entries_by_x_spiral_order_before_filename() {
    let dir = tempfile::tempdir().unwrap();
    write_entry(
        dir.path(),
        "org.example.Player-append.desktop",
        "Add to Queue",
        "Exec=player --append %U\nX-Spiral-Submenu=Player\nX-Spiral-Order=20",
    );
    write_entry(
        dir.path(),
        "org.example.Player-replace.desktop",
        "Play",
        "Exec=player %U\nX-Spiral-Submenu=Player\nX-Spiral-Order=10",
    );

    let loaded = load(&[dir.path().to_path_buf()]);
    let names: Vec<String> = loaded.into_iter().map(|entry| entry.name()).collect();
    assert_eq!(names, vec!["Play", "Add to Queue"]);
}

#[test]
fn group_entries_groups_localized_submenus_and_keeps_top_level_items() {
    let dir = tempfile::tempdir().unwrap();
    write_entry(dir.path(), "05-top.desktop", "Inspect", "Exec=true %U");
    write_entry(
        dir.path(),
        "org.example.Player-append.desktop",
        "Add to Queue",
        "Exec=player --append %U\nX-Spiral-Submenu=Player\nX-Spiral-Submenu[uk]=Плеєр\nX-Spiral-Submenu[ru]=Плеер\nX-Spiral-Order=20",
    );
    write_entry(
        dir.path(),
        "org.example.Player-replace.desktop",
        "Play",
        "Exec=player %U\nX-Spiral-Submenu=Player\nX-Spiral-Submenu[uk]=Плеєр\nX-Spiral-Submenu[ru]=Плеер\nX-Spiral-Order=10",
    );

    let loaded = load(&[dir.path().to_path_buf()]);
    let uk = vec!["uk".to_owned()];
    let grouped_uk = group_entries_in(loaded.clone(), Some(&uk));
    assert_eq!(grouped_uk.len(), 2);
    assert!(matches!(&grouped_uk[0], MenuGroup::Item(entry) if entry.name() == "Inspect"));
    match &grouped_uk[1] {
        MenuGroup::Submenu { label, entries } => {
            assert_eq!(label, "Плеєр");
            let names: Vec<String> = entries.iter().map(DesktopEntry::name).collect();
            assert_eq!(names, vec!["Play", "Add to Queue"]);
        }
        MenuGroup::Item(_) => panic!("expected Player submenu"),
    }

    let ru = vec!["ru".to_owned()];
    let grouped_ru = group_entries_in(loaded, Some(&ru));
    assert!(matches!(
        &grouped_ru[1],
        MenuGroup::Submenu { label, .. } if label == "Плеер"
    ));
}

#[test]
fn default_disabled_drop_ins_stay_hidden_until_enabled_and_persist_across_reload() {
    let settings_dir = tempfile::tempdir().unwrap();
    crate::prefs::use_folder(settings_dir.path());

    let data_dir = tempfile::tempdir().unwrap();
    let item_dir = data_dir.path().join("spiral").join(ITEM_MENU);
    std::fs::create_dir_all(&item_dir).unwrap();
    write_entry(
        &item_dir,
        "10-regular.desktop",
        "Regular Action",
        "Comment=Always offered by default\nExec=true %F\nMimeType=text/plain;",
    );
    write_entry(
        &item_dir,
        "20-opt-in.desktop",
        "Opt-In Action",
        "Comment=Hidden until enabled\nExec=true %F\nMimeType=text/plain;\nX-Spiral-DefaultDisabled=true",
    );
    write_entry(
        &item_dir,
        "30-explicit-enabled.desktop",
        "Explicitly Default Enabled",
        "Exec=true %F\nMimeType=text/plain;\nX-Spiral-DefaultDisabled=false",
    );

    let _guard = use_data_folders(vec![data_dir.path().to_path_buf()]);

    let discovered = discover(ITEM_MENU);
    assert_eq!(discovered.len(), 3);
    assert!(!is_default_disabled(&discovered[0]));
    assert!(is_default_disabled(&discovered[1]));
    assert!(!is_default_disabled(&discovered[2]));

    let mimes = vec!["text/plain".to_owned()];
    let ids = |entries: Vec<DesktopEntry>| -> Vec<String> {
        entries
            .into_iter()
            .map(|entry| entry.id().to_owned())
            .collect()
    };
    assert_eq!(
        ids(for_selection(&mimes)),
        vec!["10-regular.desktop", "30-explicit-enabled.desktop"]
    );

    crate::prefs::set_item_menu_drop_in_enabled("20-opt-in.desktop", true, true);
    crate::prefs::flush_writes();
    crate::prefs::use_folder(settings_dir.path());
    assert_eq!(
        ids(for_selection(&mimes)),
        vec![
            "10-regular.desktop",
            "20-opt-in.desktop",
            "30-explicit-enabled.desktop",
        ]
    );

    crate::prefs::set_item_menu_drop_in_enabled("10-regular.desktop", false, false);
    crate::prefs::flush_writes();
    crate::prefs::use_folder(settings_dir.path());
    assert_eq!(
        ids(for_selection(&mimes)),
        vec!["20-opt-in.desktop", "30-explicit-enabled.desktop"]
    );

    crate::prefs::set_item_menu_drop_in_enabled("20-opt-in.desktop", false, true);
    crate::prefs::set_item_menu_drop_in_enabled("10-regular.desktop", true, false);
    crate::prefs::flush_writes();
    crate::prefs::use_folder(settings_dir.path());
    assert_eq!(
        ids(for_selection(&mimes)),
        vec!["10-regular.desktop", "30-explicit-enabled.desktop"]
    );
}

#[test]
fn for_selection_respects_mime_types_and_multi_file_exec_when_enabled() {
    let settings_dir = tempfile::tempdir().unwrap();
    crate::prefs::use_folder(settings_dir.path());

    let data_dir = tempfile::tempdir().unwrap();
    let item_dir = data_dir.path().join("spiral").join(ITEM_MENU);
    std::fs::create_dir_all(&item_dir).unwrap();
    write_entry(
        &item_dir,
        "single-image.desktop",
        "Single Image Action",
        "Exec=true %f\nMimeType=image/*;\nX-Spiral-DefaultDisabled=true",
    );
    write_entry(
        &item_dir,
        "multi-image.desktop",
        "Multi Image Action",
        "Exec=true %U\nMimeType=image/*;\nX-Spiral-DefaultDisabled=true",
    );

    let _guard = use_data_folders(vec![data_dir.path().to_path_buf()]);
    crate::prefs::set_item_menu_drop_in_enabled("single-image.desktop", true, true);
    crate::prefs::set_item_menu_drop_in_enabled("multi-image.desktop", true, true);

    let single_png = vec!["image/png".to_owned()];
    let two_pngs = vec!["image/png".to_owned(), "image/jpeg".to_owned()];
    let text_file = vec!["text/plain".to_owned()];

    let for_one: Vec<String> = for_selection(&single_png)
        .into_iter()
        .map(|entry| entry.id().to_owned())
        .collect();
    assert_eq!(for_one, vec!["multi-image.desktop", "single-image.desktop"]);

    let for_two: Vec<String> = for_selection(&two_pngs)
        .into_iter()
        .map(|entry| entry.id().to_owned())
        .collect();
    assert_eq!(for_two, vec!["multi-image.desktop"]);

    let two_identical_pngs = vec!["image/png".to_owned(), "image/png".to_owned()];
    let for_two_identical: Vec<String> = for_selection(&two_identical_pngs)
        .into_iter()
        .map(|entry| entry.id().to_owned())
        .collect();
    assert_eq!(for_two_identical, vec!["multi-image.desktop"]);

    let for_text: Vec<String> = for_selection(&text_file)
        .into_iter()
        .map(|entry| entry.id().to_owned())
        .collect();
    assert_eq!(for_text, Vec::<String>::new());
}
