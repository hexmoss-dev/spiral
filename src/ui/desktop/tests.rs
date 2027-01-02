use super::*;
use crate::ui::views::grid::grid_cell;

fn test_output(name: &str, x: i32) -> DesktopOutput {
    DesktopOutput {
        name: name.to_owned(),
        description: String::new(),
        x,
        y: 0,
        width: 1280,
        height: 800,
    }
}

#[test]
fn a_file_added_takes_a_free_cell_and_the_others_stay_where_they_were() {
    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let output = test_output("HEADLESS-1", 0);
    let mut desktop = Desktop::new(
        WindowId(1),
        vec![output.clone()],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    let entry = |name: &str| {
        let path = files.path().join(name);
        std::fs::write(&path, "").unwrap();
        crate::entry::inspect_path(&path, false).unwrap()
    };
    let (a, c) = (entry("a"), entry("c"));
    desktop.keep_places(&[a.clone(), c.clone()]);
    let b = entry("b");
    desktop.keep_places(&[a, b, c]);
    let prefs = crate::prefs::desktop();
    let cell = grid_cell(icon_size(&prefs), 0.0);
    let (area, grid) = grid_on(desktop.surface_size(&output), cell, &prefs);
    let kept = Positions::open(&state.path().join("positions")).kept(
        &output.name,
        true,
        area,
        grid.cell_size(),
        EDGE,
    );
    let at = |name: &str| {
        kept.get(&Place::File(name.to_owned()))
            .map(|at| (at.x, at.y))
    };
    assert_eq!(at("a"), Some((0.0, 0.0)));
    assert_eq!(at("c"), Some((0.0, 1.0)), "where it was");
    assert_eq!(at("b"), Some((0.0, 2.0)), "the first free cell");
}

#[test]
fn icons_dragged_keep_their_places_to_each_other_or_stack_on_another_display() {
    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::new(
        WindowId(1),
        vec![
            test_output("HEADLESS-1", 0),
            test_output("HEADLESS-2", 1280),
        ],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    let entries: Vec<FileEntry> = ["a", "b", "c"]
        .iter()
        .map(|name| {
            let path = files.path().join(name);
            std::fs::write(&path, "").unwrap();
            crate::entry::inspect_path(&path, false).unwrap()
        })
        .collect();
    desktop.keep_places(&entries);
    let cell = grid_cell(icon_size(&crate::prefs::desktop()), 0.0);
    let cells = |desktop: &Desktop, name: &str| {
        let prefs = crate::prefs::desktop();
        let output = desktop
            .outputs
            .iter()
            .find(|output| output.name == name)
            .unwrap();
        let (area, grid) = grid_on(desktop.surface_size(output), cell, &prefs);
        let kept = Positions::open(&state.path().join("positions")).kept(
            name,
            name == "HEADLESS-1",
            area,
            grid.cell_size(),
            EDGE,
        );
        let at = |file: &str| {
            kept.get(&Place::File(file.to_owned()))
                .map(|at| (at.x, at.y))
        };
        (at("a"), at("b"), at("c"))
    };
    assert_eq!(
        cells(&desktop, "HEADLESS-1"),
        (Some((0.0, 0.0)), Some((0.0, 1.0)), Some((0.0, 2.0)))
    );

    // Two cells toward the middle and one down, a and b together.
    let moved = [Place::File("a".to_owned()), Place::File("b".to_owned())];
    let grab = (1200.0, 60.0);
    let drop = (grab.0 - 2.0 * cell.0, grab.1 + cell.1);
    desktop.move_places(&entries, &moved, ("HEADLESS-1", grab), ("HEADLESS-1", drop));
    assert_eq!(
        cells(&desktop, "HEADLESS-1"),
        (Some((2.0, 1.0)), Some((2.0, 2.0)), Some((0.0, 2.0)))
    );

    let moved = [Place::File("c".to_owned())];
    let grab = (1200.0, 60.0 + 2.0 * cell.1);
    desktop.move_places(
        &entries,
        &moved,
        ("HEADLESS-1", grab),
        ("HEADLESS-2", (1200.0, 60.0)),
    );
    let on_second: Vec<usize> = desktop.shown_on(&entries, "HEADLESS-2").0;
    assert_eq!(on_second, [2], "c on the second display");
    assert_eq!(
        cells(&desktop, "HEADLESS-2").2,
        Some((0.0, 0.0)),
        "where it was let go"
    );
}

#[test]
fn a_file_dropped_from_elsewhere_stands_where_it_was_let_go_once_it_arrives() {
    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let output = test_output("HEADLESS-1", 0);
    let mut desktop = Desktop::new(
        WindowId(1),
        vec![output.clone()],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    let entry = |name: &str| {
        let path = files.path().join(name);
        std::fs::write(&path, "").unwrap();
        crate::entry::inspect_path(&path, false).unwrap()
    };
    let a = entry("a");
    desktop.keep_places(std::slice::from_ref(&a));
    let prefs = crate::prefs::desktop();
    let (area, grid) = grid_on(
        desktop.surface_size(&output),
        grid_cell(icon_size(&prefs), 0.0),
        &prefs,
    );
    // In the middle of the third cell from the right, second row.
    let size = grid.cell_size();
    let at = grid.at_cells(Point::new(2.0, 1.0));
    let middle = ((at.x + size.x / 2.0) as f32, (at.y + size.y / 2.0) as f32);
    desktop.expect(vec!["b".to_owned()], output.name.clone(), middle);
    desktop.keep_places(std::slice::from_ref(&a));
    let b = entry("b");
    desktop.keep_places(&[a, b]);
    let kept =
        Positions::open(&state.path().join("positions")).kept(&output.name, true, area, size, EDGE);
    let cell = kept
        .get(&Place::File("b".to_owned()))
        .map(|at| (at.x, at.y));
    assert_eq!(cell, Some((2.0, 1.0)), "not the first free cell, (0, 1)");
}

#[test]
fn a_band_chooses_the_icons_it_touches_and_no_others() {
    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let output = test_output("HEADLESS-1", 0);
    let mut desktop = Desktop::new(
        WindowId(1),
        vec![output.clone()],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    let entries: Vec<FileEntry> = ["a", "b", "c"]
        .iter()
        .map(|name| {
            let path = files.path().join(name);
            std::fs::write(&path, "").unwrap();
            crate::entry::inspect_path(&path, false).unwrap()
        })
        .collect();
    desktop.keep_places(&entries);
    let prefs = crate::prefs::desktop();
    let (_, grid) = grid_on(
        desktop.surface_size(&output),
        grid_cell(icon_size(&prefs), 0.0),
        &prefs,
    );
    let size = grid.cell_size();
    let first = grid.at_cells(Point::new(0.0, 0.0));
    // From left of the column to the middle of its second cell.
    let from = ((first.x - 40.0) as f32, (first.y + 4.0) as f32);
    let to = ((first.x + 10.0) as f32, (first.y + size.y * 1.5) as f32);
    assert_eq!(
        desktop.banded(&entries, &output.name, from, to),
        (vec![0, 1], Vec::new())
    );
    let short = ((first.x - 5.0) as f32, to.1);
    assert_eq!(
        desktop.banded(&entries, &output.name, from, short),
        (Vec::new(), Vec::new()),
        "short of the column"
    );
}

#[test]
fn a_place_s_size_is_what_its_folder_holds_or_the_room_left_on_its_drive() {
    let folder = tempfile::tempdir().unwrap();
    for name in ["a", "b", ".hidden"] {
        std::fs::write(folder.path().join(name), "").unwrap();
    }
    let place = |id: &str, device_id: Option<String>| SpecialItem {
        id: id.to_owned(),
        label: id.to_owned(),
        icon_name: String::new(),
        location: Some(Location::Path(folder.path().to_path_buf())),
        dimmed: false,
        locked: false,
        removable: false,
        spinning: false,
        device_id,
    };
    let facts = place_facts(&[place("home", None), place("drive", Some("sdb1".to_owned()))]);
    assert_eq!(
        facts["home"].caption("size", true),
        Some(crate::format::format_item_count(2)),
        "hidden files left out"
    );
    let free = facts["drive"].caption("size", true).unwrap();
    let room = rustix::fs::statvfs(folder.path()).unwrap();
    let expected = crate::prefs::size(room.f_bavail * room.f_frsize);
    assert!(free.contains(&expected), "{free} tells {expected}");
    assert!(
        facts["home"].caption("type", true).is_some(),
        "the folder's own captions"
    );
}

#[test]
fn wallpaper_brightness_uses_hysteresis_band() {
    let state = tempfile::tempdir().unwrap();
    let output = test_output("HEADLESS-1", 0);
    let mut desktop = Desktop::new(
        WindowId(1),
        vec![output.clone()],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    desktop.set_behind(output.name.clone(), 0.60);
    assert_eq!(desktop.shades.get(&output.name), Some(&true));
    desktop.set_behind(output.name.clone(), 0.50);
    assert_eq!(desktop.shades.get(&output.name), Some(&true));
    desktop.set_behind(output.name.clone(), 0.40);
    assert_eq!(desktop.shades.get(&output.name), Some(&false));
    desktop.set_behind(output.name.clone(), 0.50);
    assert_eq!(desktop.shades.get(&output.name), Some(&false));
}

#[test]
fn menu_anchor_uses_focused_icon_or_display_center() {
    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let output = test_output("HEADLESS-1", 0);
    let mut desktop = Desktop::new(
        WindowId(1),
        vec![output.clone()],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    let path = files.path().join("note.txt");
    std::fs::write(&path, "hi").unwrap();
    let entry = crate::entry::inspect_path(&path, false).unwrap();
    desktop.keep_places(std::slice::from_ref(&entry));
    desktop.cursor = Some(Place::File("note.txt".to_owned()));

    let center = (output.width as f32 / 2.0, output.height as f32 / 2.0);
    assert_eq!(
        desktop.menu_anchor(std::slice::from_ref(&entry), false),
        Some(center)
    );
    let on_icon = desktop
        .menu_anchor(std::slice::from_ref(&entry), true)
        .unwrap();
    assert_ne!(on_icon, center);
}

struct DesktopProbe {
    win: WindowState,
    desktop: Desktop,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    messages: Vec<Message>,
}

impl meridian_toolkit::surface::Component for DesktopProbe {
    type Message = Message;

    fn update(&mut self, message: Self::Message) {
        if let Message::DesktopSurfaceSized(output, width, height) = message {
            let _ = self.desktop.set_surface_size(output, width, height);
            return;
        }
        self.messages.push(message);
    }

    fn view(
        &self,
        _: &meridian_toolkit::Context,
    ) -> Vec<meridian_toolkit::surface::Surface<Self::Message>> {
        let thumbnails = crate::thumbnails::ThumbnailStore::default();
        let marks = FileMarks {
            cut: &self.cut,
            dragging: &self.dragging,
            thumbnails: &thumbnails,
            clock_24h: true,
        };
        self.desktop.surfaces(&self.win, Vec::new(), marks)
    }
}

fn desktop_test_window(path: PathBuf, entries: Vec<FileEntry>) -> WindowState {
    let mut win = WindowState {
        id: WindowId(1),
        kind: crate::ui::state::WindowKind::Desktop,
        details_visible: false,
        window_size: None,
        narrow: false,
        tabs: vec![crate::ui::state::TabState::new(Location::Path(path))],
        active_tab: 0,
        closed_tabs: Vec::new(),
        sidebar_show_hidden: false,
        context_menu: None,
        dialog: None,
        details_path: None,
        details_facts: None,
        toast: None,
        edit_left_out: false,
        maximized: false,
        last_size: None,
        action_pill_clearance: meridian_toolkit::Page::action_pill_clearance_for(0.0),
    };
    win.pane_mut().entries = Rc::new(entries);
    win
}

#[test]
fn desktop_wallpaper_tiles_pass_empty_canvas_clicks_to_background() {
    fn unwrapped(msg: &Message) -> &Message {
        match msg {
            Message::DesktopOn(_, inner) => inner.as_ref(),
            other => other,
        }
    }

    let state = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let output = test_output("HEADLESS-1", 0);
    let mut desktop = Desktop::new(
        WindowId(1),
        vec![output.clone()],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    let path = files.path().join("big.bin");
    std::fs::write(&path, "hi").unwrap();
    let entry = crate::entry::inspect_path(&path, false).unwrap();
    desktop.specials = vec![SpecialItem {
        id: "home".to_owned(),
        label: "Home".to_owned(),
        icon_name: "user-home".to_owned(),
        location: Some(Location::Path(files.path().to_path_buf())),
        removable: false,
        dimmed: false,
        locked: false,
        spinning: false,
        device_id: None,
    }];
    desktop.keep_places(std::slice::from_ref(&entry));
    let (_, tiles) = desktop
        .tiles_on(std::slice::from_ref(&entry), &output.name)
        .unwrap();
    let prefs = crate::prefs::desktop();
    let (cell_w, cell_h) = grid_cell(icon_size(&prefs), captions(&prefs).len() as f32);
    let pos_of = |target: Place| {
        tiles
            .iter()
            .find(|(place, _)| *place == target)
            .map(|(_, at)| *at)
            .unwrap()
    };
    let file_at = pos_of(Place::File("big.bin".to_owned()));
    let home_at = pos_of(Place::Special("home".to_owned()));
    let win = desktop_test_window(files.path().to_path_buf(), vec![entry]);

    let mut driver = meridian_toolkit::testing::Driver::with_size(
        output.width as f32,
        output.height as f32,
        |_| DesktopProbe {
            win,
            desktop,
            cut: Rc::new(HashSet::new()),
            dragging: Rc::new(HashSet::new()),
            messages: Vec::new(),
        },
    );

    for at in [file_at, home_at] {
        let (x, y) = (at.x.round() as f32, at.y.round() as f32);
        driver.click_at(x + 2.0, y + 24.0);
        driver.click_at(x + cell_w / 2.0, y + cell_h - 4.0);
    }
    assert!(driver.with(|p| {
        p.messages
            .iter()
            .all(|m| matches!(unwrapped(m), Message::ClearSelection(_)))
            && p.messages.len() >= 4
    }));

    driver.click_at(
        file_at.x.round() as f32 + cell_w / 2.0,
        file_at.y.round() as f32 + 32.0,
    );
    driver.click_at(
        home_at.x.round() as f32 + cell_w / 2.0,
        home_at.y.round() as f32 + 32.0,
    );
    assert!(driver.with(|p| {
        p.messages
            .iter()
            .any(|m| matches!(unwrapped(m), Message::ItemClick(_, _, 0, _)))
    }));
    assert!(driver.with(|p| {
        p.messages
            .iter()
            .any(|m| matches!(unwrapped(m), Message::DesktopSpecialClick(_, id, _) if id == "home"))
    }));

    let (fx, fy) = (file_at.x.round() as f32, file_at.y.round() as f32);
    driver.drag_pointer(
        (fx + cell_w / 2.0, fy + cell_h - 4.0),
        (fx + 4.0, fy + 24.0),
    );
    assert!(driver.with(|p| {
        p.messages
            .iter()
            .any(|m| matches!(unwrapped(m), Message::DesktopBand(..)))
    }));
}

#[test]
fn desktop_spinner_badge_uses_squircle_radii_across_corner_tiers() {
    use crate::ui::views::tests::{StyleProbe, assert_squircle_radius};

    let mut radii = Vec::new();
    for corner_scale in [1.0_f32, 1.5_f32] {
        let choices = meridian_style::Choices {
            corner_scale,
            simple_corners: false,
            ..meridian_style::Choices::default()
        };
        let driver = meridian_toolkit::testing::Driver::with_size(120.0, 120.0, |_| {
            StyleProbe::new(choices, || desktop_spinner_badge(64.0).key("spinner-badge"))
        });
        let rect = driver
            .drawn_background_of_key("spinner-badge")
            .expect("desktop spinner badge background drawn");
        radii.push(assert_squircle_radius("spinner badge", corner_scale, &rect));
    }
    assert!(radii[1] > radii[0]);
}

#[test]
fn desktop_update_placement_keeps_cached_density_outside_view() {
    let state = tempfile::tempdir().unwrap();
    let output = test_output("HEADLESS-1", 0);
    let desktop = Desktop::new(
        WindowId(1),
        vec![output],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    let prefs = crate::prefs::desktop();
    desktop.density.set(meridian_toolkit::Density::Compact);
    assert_eq!(
        desktop.cell_size(&prefs),
        grid_cell_for(
            meridian_toolkit::Density::Compact,
            icon_size(&prefs),
            captions(&prefs).len() as f32
        )
    );
    desktop.density.set(meridian_toolkit::Density::Comfortable);
    assert_eq!(
        desktop.cell_size(&prefs),
        grid_cell_for(
            meridian_toolkit::Density::Comfortable,
            icon_size(&prefs),
            captions(&prefs).len() as f32
        )
    );
}

#[test]
fn desktop_settings_card_window_locks_resize_while_preview_stays_resizable() {
    let mut win = WindowState::test_window(
        crate::ui::state::TabState::new(Location::Path(PathBuf::from("/tmp"))),
        (1280.0, 800.0),
    );
    win.dialog = Some(crate::ui::state::WindowDialog::Preferences {
        page: 3,
        query: String::new(),
        terminals: Vec::new(),
        displays: Vec::new(),
        item_drop_ins: Vec::new(),
    });
    let (_, _, cards) = crate::ui::dialogs::desktop_parts(&win, None, &[], &[], false, None, true);
    assert_eq!(cards.len(), 1);
    let (resizable, options) = card_window_options(&cards[0]);
    assert!(!resizable);
    assert!(
        !options.resizable,
        "Desktop Settings card window must set WindowOptions::resizable(false)"
    );
    assert!(options.modal);

    let preview_card = DesktopCard {
        tag: "preview",
        title: "Preview".into(),
        view: empty(),
        size: (640, 480),
        min_size: (320, 240),
    };
    let (preview_resizable, preview_options) = card_window_options(&preview_card);
    assert!(preview_resizable);
    assert!(preview_options.resizable);
    assert!(!preview_options.modal);
}

#[test]
fn desktop_banded_returns_exact_file_indices_and_special_ids() {
    let state = tempfile::tempdir().unwrap();
    let output = test_output("HEADLESS-1", 0);
    let mut desktop = Desktop::new(
        WindowId(1),
        vec![output],
        Displays::open(&state.path().join("displays")),
        Positions::open(&state.path().join("positions")),
    );
    desktop.specials = vec![SpecialItem {
        id: "home".into(),
        label: "Home".into(),
        icon_name: "user-home".into(),
        location: Some(Location::Path(PathBuf::from("/tmp"))),
        removable: false,
        locked: false,
        spinning: false,
        dimmed: false,
        device_id: None,
    }];
    let entries: Vec<FileEntry> = ["alpha.txt", "beta.txt", "gamma.txt"]
        .into_iter()
        .map(|name| FileEntry {
            path: PathBuf::from("/tmp").join(name),
            name: name.to_owned(),
            display_name: name.to_owned(),
            ..FileEntry::default()
        })
        .collect();

    let (files, places) = desktop.banded(&entries, "HEADLESS-1", (0.0, 0.0), (1920.0, 1080.0));
    assert_eq!(files, vec![0, 1, 2]);
    assert_eq!(places, vec!["home".to_owned()]);
}
