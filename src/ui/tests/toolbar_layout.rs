use super::*;

fn test_local_devices(count: usize) -> Vec<DiskDevice> {
    (0..count)
        .map(|i| DiskDevice {
            id: format!("disk-{i}"),
            object_path: None,
            drive_path: None,
            encrypted_path: None,
            name: format!("Drive {i}"),
            mount_point: Some(PathBuf::from(format!("/mnt/d{i}"))),
            device_path: Some(format!("/dev/nvme0n1p{i}")),
            fs_type: "ext4".to_owned(),
            icon_name: "drive-harddisk".to_owned(),
            group: crate::disks::DeviceGroup::Local,
            is_system: i == 0,
            is_mounted: true,
            is_encrypted: false,
            can_eject: false,
            ejectable: false,
            can_power_off: false,
            has_active_siblings: false,
            protocol_tag: None,
            free_bytes: Some(100 << 30),
            total_bytes: Some(500 << 30),
            vfs_mount_id: None,
            remote_uri: None,
            is_saved_server: false,
            subtitle: None,
        })
        .collect()
}

fn tab_pill_rects(
    driver: &meridian_toolkit::testing::AppDriver<SpiralApp>,
    toolbar_h: f32,
    below_y: f32,
) -> Vec<meridian_canvas::Rect> {
    let capsule_h = meridian_toolkit::density_metrics().capsule_height;
    driver
        .drawn_backgrounds()
        .into_iter()
        .map(|r| r.rect)
        .filter(|r| {
            (r.height - capsule_h).abs() < 1.5
                && r.y >= toolbar_h - 0.5
                && r.y + r.height <= below_y + 0.5
                && r.width >= capsule_h - 1.0
        })
        .collect()
}

fn dual_folder_tabs_driver(
    dir: &Path,
) -> (
    meridian_toolkit::testing::AppDriver<SpiralApp>,
    WindowId,
    PathBuf,
    PathBuf,
) {
    let left_dir = dir.join("left");
    let right_dir = dir.join("right");
    fs::create_dir(&left_dir).unwrap();
    fs::create_dir(&right_dir).unwrap();
    for i in 0..64 {
        fs::write(left_dir.join(format!("left_{i:02}.txt")), "l").unwrap();
        fs::write(right_dir.join(format!("right_{i:02}.txt")), "r").unwrap();
    }
    let root = left_dir.clone();
    let mut driver = meridian_toolkit::testing::AppDriver::with_size(1100.0, 560.0, |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        let pane = app.windows[0].pane_mut();
        pane.view_mode = ViewMode::Grid;
        pane.grid_zoom = 64;
        app
    });
    let wid = driver.with(|app| app.windows[0].id);
    load_pane_sync(&mut driver, wid, 0, 0, &Location::Path(left_dir.clone()));
    driver.send(Message::NewTab(
        wid,
        Some(Location::Path(right_dir.clone())),
    ));
    driver.send(Message::SelectTab(wid, 0));
    (driver, wid, left_dir, right_dir)
}

#[test]
fn narrow_toolbar_moves_parent_and_forward_into_window_menu() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, _wid) = driven(dir.path(), &["note.txt"]);
    driver.resize(360.0, 640.0);
    driver.press("Window Menu");
    assert!(
        driver.shows(&tr!("navigation")),
        "expected Navigation submenu in narrow window menu: {:?}",
        driver.texts()
    );
    driver.press(&tr!("navigation"));
    assert!(
        driver.shows(&tr!("parent-folder")),
        "expected Parent Folder in narrow Navigation submenu: {:?}",
        driver.texts()
    );
    assert!(
        driver.shows(&tr!("forward")),
        "expected Forward in narrow Navigation submenu: {:?}",
        driver.texts()
    );
}

#[test]
fn computer_page_omits_sort_and_show_hidden_from_window_menu() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &["note.txt"]);
    driver.send(Message::Navigate(wid, 0, Location::Computer));
    driver.press("Window Menu");
    assert!(
        !driver.shows(&tr!("sort")),
        "Sort should be omitted on Computer page: {:?}",
        driver.texts()
    );
    assert!(
        !driver.shows(&tr!("show-hidden-files")),
        "Show Hidden Files should be omitted on Computer page: {:?}",
        driver.texts()
    );
}

#[test]
fn under_toolbar_grid_clears_toolbar_scrolls_underneath_and_keeps_step_visible() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 32, 920.0, 420.0);
    let first_path = dir.path().join("item_00.txt");
    select_first_two(&mut driver, wid, 0);

    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
    let spacing = views::grid_spacing();
    let path_bar = driver
        .drawn_background_of_key("path-bar")
        .expect("toolbar path-bar drawn")
        .rect;
    assert!(path_bar.y + path_bar.height <= toolbar_h + 0.5);

    let first_at_top = driver
        .drawn_background_of_key(&first_path)
        .expect("first selected tile drawn")
        .rect;
    assert!(
        (first_at_top.y - (toolbar_h + spacing)).abs() < 1.5,
        "grid tile y={} must match toolbar_h ({toolbar_h}) + spacing ({spacing}) once",
        first_at_top.y
    );

    driver.scroll_in("item_00.txt", 96.0);
    let scrolled = driver
        .drawn_background_of_key(&first_path)
        .expect("scrolled tile remains rendered under toolbar")
        .rect;
    assert!(scrolled.y < toolbar_h);

    // Clicking the toolbar handle while scrolled tiles sit behind it must not alter selection.
    let before_sel = chosen(&mut driver);
    driver.click_at(path_bar.x - 4.0, toolbar_h / 2.0);
    assert_eq!(chosen(&mut driver), before_sel);

    // Stepping back to item 0 after scrolling past it restores it cleanly below the toolbar.
    driver.scroll_in("item_00.txt", 220.0);
    driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    select_first_two(&mut driver, wid, 0);
    let revealed = driver
        .drawn_background_of_key(&first_path)
        .expect("stepped tile visible")
        .rect;
    assert!(revealed.y >= toolbar_h + spacing - 0.5);
}

#[test]
fn under_toolbar_list_and_columns_clear_toolbar_and_filters() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 28, 920.0, 440.0);
    let first_path = dir.path().join("item_00.txt");
    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
    let header_h = meridian_toolkit::density_metrics().table_row;

    driver.send(Message::SetViewMode(wid, ViewMode::List));
    select_first_two(&mut driver, wid, 0);
    let list_row = driver
        .drawn_background_of_key(views::list::list_row_key(wid, 0, &first_path))
        .expect("list row 0 drawn")
        .rect;
    assert!(
        list_row.y >= toolbar_h + header_h - 0.5 && list_row.y < 2.0 * toolbar_h + header_h,
        "list row 0 y={} must clear toolbar ({toolbar_h}) + header ({header_h}) once",
        list_row.y
    );

    driver.send(Message::ToggleSearch(wid));
    let filter_pill = driver
        .drawn_background_of_key("filter-kind")
        .expect("list search filter pill drawn")
        .rect;
    let search_row = driver
        .drawn_background_of_key(views::list::list_row_key(wid, 0, &first_path))
        .expect("list row 0 drawn with search open")
        .rect;
    assert!(filter_pill.y >= toolbar_h + 3.5);
    assert!(search_row.y >= filter_pill.y + filter_pill.height + header_h - 0.5);
    driver.send(Message::ClearSearch(wid));

    driver.scroll_in("item_00.txt", 40.0);
    let list_scrolled = driver
        .drawn_background_of_key(views::list::list_row_key(wid, 0, &first_path))
        .expect("list row 0 remains rendered while scrolling under header band")
        .rect;
    assert!(
        list_scrolled.y < toolbar_h + header_h,
        "scrolled list row 0 y={} must flow under sticky header band ({})",
        list_scrolled.y,
        toolbar_h + header_h
    );

    driver.send(Message::SetViewMode(wid, ViewMode::Columns));
    let col_row = driver
        .drawn_background_of_key(views::list::list_row_key(wid, 0, &first_path))
        .expect("columns row 0 drawn")
        .rect;
    assert!((col_row.y - (toolbar_h + 6.0)).abs() < 1.5);
    driver.scroll_in("item_00.txt", 80.0);
    let col_scrolled = driver
        .drawn_background_of_key(views::list::list_row_key(wid, 0, &first_path))
        .expect("columns row 0 rendered after scroll")
        .rect;
    assert!(col_scrolled.y < toolbar_h);
}

#[test]
fn under_toolbar_computer_and_banners_clear_toolbar() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 4, 920.0, 440.0);
    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
    let dev_gen = driver.with(SpiralApp::devices_generation);
    driver.send(Message::DevicesRefreshed(dev_gen, test_local_devices(10)));
    driver.send(Message::Navigate(wid, 0, Location::Computer));
    let summary_top = driver
        .drawn_background_of_key("computer-summary")
        .expect("computer summary drawn")
        .rect;
    assert!((summary_top.y - (toolbar_h + 20.0)).abs() < 1.5);
    driver.scroll(90.0);
    let summary_scrolled = driver
        .drawn_background_of_key("computer-summary")
        .expect("computer summary rendered after scroll")
        .rect;
    assert!(summary_scrolled.y < toolbar_h);

    let trash_a = FileEntry {
        path: dir.path().join("trashed_a.txt"),
        name: "trashed_a.txt".to_owned(),
        display_name: "trashed_a.txt".to_owned(),
        ..FileEntry::default()
    };
    let trash_b = FileEntry {
        path: dir.path().join("trashed_b.txt"),
        name: "trashed_b.txt".to_owned(),
        display_name: "trashed_b.txt".to_owned(),
        ..FileEntry::default()
    };
    let trash_path = trash_a.path.clone();
    let mut trash_driver =
        meridian_toolkit::testing::AppDriver::with_size(920.0, 440.0, |sender| {
            let mut app = SpiralApp::for_test(sender, Location::Computer);
            let pane = app.windows[0].pane_mut();
            pane.location = Location::Trash;
            pane.listed_at = Some(Location::Trash);
            pane.listed = true;
            pane.loading = false;
            pane.view_mode = ViewMode::Grid;
            pane.grid_zoom = 64;
            pane.entries = Rc::new(vec![trash_a, trash_b]);
            app
        });
    let trash_wid = trash_driver.with(|app| app.windows[0].id);
    let trash_toolbar_h =
        meridian_toolkit::toolbar_height(trash_driver.with(|app| app.corner_scale));
    select_first_two(&mut trash_driver, trash_wid, 0);
    let banner = trash_driver
        .drawn_background_of_key("trash-banner")
        .expect("trash banner drawn")
        .rect;
    assert!((banner.y - (trash_toolbar_h + 4.0)).abs() < 1.5);
    let trashed_tile = trash_driver
        .drawn_background_of_key(&trash_path)
        .expect("trashed tile drawn")
        .rect;
    assert!(
        trashed_tile.y >= banner.y + banner.height - 0.5
            && trashed_tile.y < banner.y + banner.height + 32.0
    );

    let net_driver = meridian_toolkit::testing::AppDriver::with_size(920.0, 440.0, |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Computer);
        let pane = app.windows[0].pane_mut();
        pane.location = Location::Network;
        pane.listed_at = Some(Location::Network);
        pane.listed = true;
        pane.loading = false;
        app
    });
    let net_toolbar_h = meridian_toolkit::toolbar_height(net_driver.with(|app| app.corner_scale));
    let connect_btn = net_driver
        .drawn_background_of_key("connect-to-server")
        .expect("network connect button drawn")
        .rect;
    assert!(connect_btn.y >= net_toolbar_h + 3.5);
}

#[test]
fn tabs_strip_and_search_filters_clear_toolbar_in_single_pane() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid, left_dir, _) = dual_folder_tabs_driver(dir.path());
    let left_first = left_dir.join("left_00.txt");
    driver.send(Message::ToggleSearch(wid));
    select_first_two(&mut driver, wid, 0);

    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
    let search_bar = driver
        .drawn_background_of_key(toolbar::search_bar_key(wid))
        .expect("search bar pill drawn")
        .rect;
    let filter_pill = driver
        .drawn_background_of_key("filter-kind")
        .expect("search filter pill drawn")
        .rect;
    let tab_pills = tab_pill_rects(&driver, toolbar_h, filter_pill.y);
    assert!(tab_pills.len() >= 2);
    let tab_pill = tab_pills[0];
    let tab_bottom = tab_pill.y + tab_pill.height;
    let filter_bottom = filter_pill.y + filter_pill.height;
    let first_tile = driver
        .drawn_background_of_key(&left_first)
        .expect("first grid tile drawn")
        .rect;

    assert!(search_bar.y + search_bar.height <= toolbar_h + 0.5);
    assert!(tab_pill.y >= toolbar_h + toolbar::TABS_STRIP_TOP - 0.5);
    assert!(filter_pill.y >= tab_bottom + toolbar::TABS_STRIP_BOTTOM - 0.5);
    assert!(first_tile.y >= filter_bottom - 0.5);

    driver.scroll_in("left_00.txt", 120.0);
    let tab_after = tab_pill_rects(&driver, toolbar_h, filter_pill.y)[0];
    let filter_after = driver
        .drawn_background_of_key("filter-kind")
        .expect("filter pill stays pinned after scroll")
        .rect;
    let tile_after = driver
        .drawn_background_of_key(&left_first)
        .expect("scrolled tile remains rendered")
        .rect;
    assert!((tab_after.y - tab_pill.y).abs() < 0.5);
    assert!((filter_after.y - filter_pill.y).abs() < 0.5);
    assert!(tile_after.y < tab_bottom);
}

#[test]
fn tabs_strip_and_search_filters_clear_toolbar_in_split_pane() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid, left_dir, right_dir) = dual_folder_tabs_driver(dir.path());
    let left_first = left_dir.join("left_00.txt");
    let right_first = right_dir.join("right_00.txt");

    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::Navigate(wid, 1, Location::Path(right_dir.clone())));
    load_pane_sync(&mut driver, wid, 0, 1, &Location::Path(right_dir));
    select_first_two(&mut driver, wid, 0);
    driver.send(Message::FocusPane(wid, 1));
    driver.send(Message::ToggleSearch(wid));
    select_first_two(&mut driver, wid, 1);

    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
    let split_divider = driver
        .drawn_background_of_key("split-divider-line")
        .expect("split divider line drawn")
        .rect;
    assert!(
        split_divider.y >= toolbar_h - 0.5,
        "split divider y={} must clear toolbar ({toolbar_h})",
        split_divider.y
    );
    let active_indicator = driver
        .drawn_background_of_key("active-pane-indicator")
        .expect("active split pane indicator drawn")
        .rect;
    assert!(active_indicator.y > toolbar_h);

    let split_filter = driver
        .drawn_background_of_key("filter-kind")
        .expect("pane 1 filter pill drawn in split mode")
        .rect;
    let split_tabs = tab_pill_rects(&driver, toolbar_h, split_filter.y);
    assert!(split_tabs.len() >= 2);
    let split_tab_bottom = split_tabs[0].y + split_tabs[0].height;
    let split_filter_bottom = split_filter.y + split_filter.height;
    assert!(split_tabs[0].y >= toolbar_h + toolbar::TABS_STRIP_TOP - 0.5);
    assert!(split_filter.y >= split_tab_bottom + toolbar::TABS_STRIP_BOTTOM - 0.5);

    let pane0_tile = driver
        .drawn_background_of_key(&left_first)
        .expect("pane 0 tile drawn in split mode")
        .rect;
    let pane1_tile = driver
        .drawn_background_of_key(&right_first)
        .expect("pane 1 tile drawn in split mode")
        .rect;
    assert!(pane0_tile.y >= split_tab_bottom + toolbar::TABS_STRIP_BOTTOM - 0.5);
    assert!(pane1_tile.y >= split_filter_bottom - 0.5);

    driver.scroll_in("right_00.txt", 120.0);
    let pane1_scrolled = driver
        .drawn_background_of_key(&right_first)
        .expect("scrolled pane 1 tile remains rendered")
        .rect;
    assert!(pane1_scrolled.y < split_tab_bottom);
}

fn assert_toolbar_field_fits(
    driver: &mut meridian_toolkit::testing::AppDriver<SpiralApp>,
    key: impl std::hash::Hash + Copy,
    widths: &[f32],
    min_width: f32,
    toolbar_h: f32,
) {
    for &width in widths {
        driver.resize(width, 520.0);
        let pill = driver
            .drawn_background_of_key(key)
            .unwrap_or_else(|| panic!("toolbar field pill missing at width {width}"))
            .rect;
        assert!(
            pill.width >= min_width,
            "toolbar field pill squeezed to {} px at width {width}",
            pill.width
        );
        assert!(
            pill.x >= 0.0 && pill.x + pill.width <= width + 0.5,
            "toolbar field pill ({pill:?}) overflowed width {width}"
        );
        assert!(
            pill.y + pill.height <= toolbar_h + 0.5,
            "toolbar field pill ({pill:?}) left toolbar ({toolbar_h}) at width {width}"
        );
    }
}

#[test]
fn narrow_window_keeps_search_bar_visible_across_breakpoints() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 4, 360.0, 520.0);
    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));

    driver.send(Message::ToggleSearch(wid));
    assert_toolbar_field_fits(
        &mut driver,
        toolbar::search_bar_key(wid),
        &[360.0, 400.0, 420.0, 480.0, 520.0, 600.0, 640.0, 920.0],
        100.0,
        toolbar_h,
    );
}

#[test]
fn resizing_window_to_narrow_keeps_search_focus_and_clear_working() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 4, 920.0, 560.0);

    driver.send(Message::ToggleSearch(wid));
    driver.shortcut("i");
    driver.shortcut("t");
    assert_eq!(
        driver.with(|app| app.windows[0].pane().search.text.clone()),
        "it"
    );

    driver.resize(360.0, 520.0);
    let narrowed_pill = driver
        .drawn_background_of_key(toolbar::search_bar_key(wid))
        .expect("search pill must stay drawn after resizing from wide to 360x520")
        .rect;
    assert!(
        narrowed_pill.width >= 100.0,
        "search pill squeezed to {} px after narrowing to 360x520",
        narrowed_pill.width
    );
    driver.shortcut("e");
    driver.shortcut("m");
    assert_eq!(
        driver.with(|app| app.windows[0].pane().search.text.clone()),
        "item",
        "search field must keep accepting typed input after narrowing to 360x520"
    );
    let typed_pill = driver
        .drawn_background_of_key(toolbar::search_bar_key(wid))
        .expect("search pill stays drawn while typing at 360x520")
        .rect;
    assert_eq!(
        typed_pill, narrowed_pill,
        "typing at 360x520 must not shift or resize search pill"
    );

    driver.click_at(
        typed_pill.x + typed_pill.width - 17.0,
        typed_pill.y + typed_pill.height / 2.0,
    );
    assert!(
        driver.with(|app| app.windows[0].pane().search.text.is_empty()),
        "clicking clear button at 360x520 must empty search text"
    );
    driver.shortcut("a");
    assert_eq!(
        driver.with(|app| app.windows[0].pane().search.text.clone()),
        "a",
        "search field must keep focus after clearing at 360x520"
    );
}

#[test]
fn narrow_and_resized_window_keeps_location_bar_visible_and_editable() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven_sized(dir.path(), 2, 920.0, 560.0);
    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));

    driver.send(Message::StartEditLocation(wid));
    assert_toolbar_field_fits(
        &mut driver,
        toolbar::location_bar_key(wid),
        &[920.0, 640.0, 600.0, 520.0, 420.0, 360.0],
        80.0,
        toolbar_h,
    );

    driver.type_into_key(toolbar::location_bar_key(wid), "/tm");
    driver.resize(920.0, 560.0);
    driver.resize(360.0, 520.0);
    driver.shortcut("p");
    assert_eq!(
        driver.with(|app| app.windows[0].pane().location_input.clone()),
        "/tmp",
        "location bar must keep focus and caret when resized from wide to 360x520"
    );
}

fn deep_path_dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let deep = dir
        .path()
        .join("projects")
        .join("archive")
        .join("documents")
        .join("notes")
        .join("drafts");
    fs::create_dir_all(&deep).unwrap();
    (dir, deep)
}

fn toolbar_capsule_rects(
    driver: &meridian_toolkit::testing::AppDriver<SpiralApp>,
    toolbar_h: f32,
) -> Vec<meridian_canvas::Rect> {
    let capsule_h = meridian_toolkit::density_metrics().capsule_height;
    driver
        .drawn_backgrounds()
        .into_iter()
        .map(|bg| bg.rect)
        .filter(|r| (r.height - capsule_h).abs() < 1.5 && r.y + r.height <= toolbar_h + 0.5)
        .collect()
}

#[test]
fn wide_window_path_bar_expands_past_460px_without_overlapping_controls() {
    let (_dir, deep) = deep_path_dir();
    let (mut driver, _wid) = driven_sized(&deep, 2, 1440.0, 600.0);
    driver.resize(1440.0, 600.0);
    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));
    let wide_bar = driver
        .drawn_background_of_key("path-bar")
        .expect("path-bar drawn in wide window")
        .rect;

    assert!(
        wide_bar.width > 460.0,
        "deep path bar in 1440 px window must grow past 460 px, got {} px",
        wide_bar.width
    );
    assert!(
        !driver.shows("…"),
        "deep path bar in 1440 px window must not fold prematurely: {:?}",
        driver.texts()
    );
    for segment in ["projects", "archive", "documents", "notes", "drafts"] {
        assert!(
            driver.shows(segment),
            "expected segment {segment:?} visible in wide path bar: {:?}",
            driver.texts()
        );
    }
    assert!(!driver.with(|app| app.windows[0].edit_left_out));
    assert!(
        wide_bar.x >= 0.0
            && wide_bar.x + wide_bar.width <= 1440.5
            && wide_bar.y + wide_bar.height <= toolbar_h + 0.5,
        "wide path bar ({wide_bar:?}) must stay within toolbar bounds"
    );
    for rect in toolbar_capsule_rects(&driver, toolbar_h) {
        if (rect.x - wide_bar.x).abs() < 0.5 && (rect.width - wide_bar.width).abs() < 0.5 {
            continue;
        }
        let overlaps_x =
            rect.x < wide_bar.x + wide_bar.width - 0.5 && wide_bar.x < rect.x + rect.width - 0.5;
        assert!(
            !overlaps_x,
            "path bar ({wide_bar:?}) overlapped toolbar control ({rect:?})"
        );
    }
}

#[test]
fn narrow_window_path_bar_folds_and_overflows_edit_button() {
    let (_dir, deep) = deep_path_dir();
    let (mut driver, _wid) = driven_sized(&deep, 2, 1440.0, 600.0);
    let toolbar_h = meridian_toolkit::toolbar_height(driver.with(|app| app.corner_scale));

    driver.resize(920.0, 600.0);
    let medium_bar = driver
        .drawn_background_of_key("path-bar")
        .expect("path-bar drawn at 920 px")
        .rect;
    assert!(
        driver.shows("…"),
        "deep path must fold at 920 px when middle room runs short: {:?}",
        driver.texts()
    );
    assert!(
        medium_bar.x >= 0.0
            && medium_bar.x + medium_bar.width <= 920.5
            && medium_bar.y + medium_bar.height <= toolbar_h + 0.5,
        "folded path bar ({medium_bar:?}) must stay within 920 px toolbar"
    );

    driver.resize(340.0, 600.0);
    assert!(
        driver.with(|app| app.windows[0].edit_left_out),
        "narrow window must overflow edit button via EditLeftOut"
    );
    driver.press("Window Menu");
    driver.press(&tr!("navigation"));
    assert!(
        driver.shows(&tr!("edit-location")),
        "overflowed Edit Location must appear in narrow Navigation submenu: {:?}",
        driver.texts()
    );
}
