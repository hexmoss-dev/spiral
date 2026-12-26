use super::*;

#[test]
fn windows_start_at_the_computer_page_only_while_it_is_shown() {
    assert!(!start_at_computer());
    change_views(|v| v.start_location = StartLocation::Computer);
    assert!(!start_at_computer());
    change_views(|v| v.show_computer = true);
    assert!(start_at_computer());
    change_views(|v| v.start_location = StartLocation::Home);
    assert!(!start_at_computer());
}

#[test]
fn a_hidden_place_follows_its_folder_and_its_tag() {
    set_place_hidden("file:///home/u/Old", true);
    set_place_hidden("file:///home/u/Old/Inner", true);
    set_place_hidden("tag:///Red", true);
    set_place_hidden("uuid:1234", true);
    relocate_hidden_places(Path::new("/home/u/Old"), Path::new("/home/u/New"));
    move_hidden_place("tag:///Red", Some("tag:///Work"));
    assert_eq!(
        hidden_places(),
        [
            "file:///home/u/New",
            "file:///home/u/New/Inner",
            "tag:///Work",
            "uuid:1234"
        ]
    );
    move_hidden_place("tag:///Work", None);
    assert!(!hidden_places().iter().any(|k| k.starts_with("tag:")));
}

#[test]
fn a_disk_hidden_on_the_computer_page_stays_in_the_sidebar() {
    set_hidden_on_computer("uuid:5678", true);
    assert!(hidden_on_computer().contains(&"uuid:5678".to_owned()));
    assert!(!hidden_places().contains(&"uuid:5678".to_owned()));
    set_place_hidden("uuid:9abc", true);
    assert!(!hidden_on_computer().contains(&"uuid:9abc".to_owned()));
    set_hidden_on_computer("uuid:5678", false);
    assert!(!hidden_on_computer().contains(&"uuid:5678".to_owned()));
}

#[test]
fn a_list_view_follows_its_tag() {
    set_remembered_view("tag:///Red", ViewMode::List, SortKey::Size, true);
    move_list_view("tag:///Red", Some("tag:///Work"));
    assert!(remembered_view("tag:///Red").is_none());
    assert_eq!(
        remembered_view("tag:///Work"),
        Some((ViewMode::List, SortKey::Size, true))
    );
    move_list_view("tag:///Work", None);
    assert!(remembered_view("tag:///Work").is_none());
}

#[test]
fn invalidate_keeps_cached_views_while_async_write_is_in_flight() {
    struct Dummy;
    impl meridian_toolkit::surface::Component for Dummy {
        type Message = ();
        fn update(&mut self, (): ()) {}
        fn view(
            &self,
            _: &meridian_toolkit::Context,
        ) -> Vec<meridian_toolkit::surface::Surface<()>> {
            Vec::new()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let _driver = meridian_toolkit::testing::Driver::new(move |_| {
        use_folder(&root);
        change_views(|v| v.grid_zoom = 64);
        change_views(|v| v.grid_zoom = 48);
        // Simulate a SettingsReloaded inotify event arriving before the queued
        // background write flushes to disk.
        invalidate();
        assert_eq!(views().grid_zoom, 48);
        Dummy
    });
}

#[test]
fn item_menu_drop_in_overrides_persist_across_reloads_and_prune_defaults() {
    let dir = tempfile::tempdir().unwrap();
    use_folder(dir.path());

    let opt_in = "org.example.OptIn.desktop";
    let regular = "org.example.Regular.desktop";

    assert!(!item_menu_drop_in_enabled(
        &general().item_menu_drop_ins,
        opt_in,
        true,
    ));
    assert!(item_menu_drop_in_enabled(
        &general().item_menu_drop_ins,
        regular,
        false,
    ));

    set_item_menu_drop_in_enabled(opt_in, true, true);
    set_item_menu_drop_in_enabled(regular, false, false);
    flush_writes();

    use_folder(dir.path());
    let reloaded = general();
    assert_eq!(reloaded.item_menu_drop_ins.get(opt_in), Some(&true));
    assert_eq!(reloaded.item_menu_drop_ins.get(regular), Some(&false));
    assert!(item_menu_drop_in_enabled(
        &reloaded.item_menu_drop_ins,
        opt_in,
        true,
    ));
    assert!(!item_menu_drop_in_enabled(
        &reloaded.item_menu_drop_ins,
        regular,
        false,
    ));

    set_item_menu_drop_in_enabled(opt_in, false, true);
    set_item_menu_drop_in_enabled(regular, true, false);
    flush_writes();
    use_folder(dir.path());
    let restored = general();
    assert!(restored.item_menu_drop_ins.is_empty());
    assert!(!item_menu_drop_in_enabled(
        &restored.item_menu_drop_ins,
        opt_in,
        true,
    ));
    assert!(item_menu_drop_in_enabled(
        &restored.item_menu_drop_ins,
        regular,
        false,
    ));
}

#[test]
fn item_menu_drop_in_respects_explicit_toml_override_matching_default() {
    let dir = tempfile::tempdir().unwrap();
    let general_toml = dir.path().join("config").join("general.toml");
    std::fs::create_dir_all(general_toml.parent().unwrap()).unwrap();
    std::fs::write(
        &general_toml,
        "[item-menu-drop-ins]\n\"opt-in.desktop\" = false\n\"regular.desktop\" = true\n",
    )
    .unwrap();

    use_folder(dir.path());
    let loaded = general();
    assert!(!item_menu_drop_in_enabled(
        &loaded.item_menu_drop_ins,
        "opt-in.desktop",
        true,
    ));
    assert!(item_menu_drop_in_enabled(
        &loaded.item_menu_drop_ins,
        "regular.desktop",
        false,
    ));
}
