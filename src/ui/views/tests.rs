use super::chrome::FILTER_BAR_BOTTOM;
use super::chrome::FILTER_BAR_TOP;
use super::chrome::SelPillKey;
use super::chrome::build_search_filters;
use super::chrome::filter_clearance_transition_key;
use super::chrome::filter_dropdown;
use super::chrome::render_sel_pill;
use super::computer::ComputerActions;
use super::computer::DEVICE_TILE;
use super::computer::computer_page;
use super::computer::total_local_storage;
use super::grid::GridTiles;
use super::grid::build_grid;
use super::grid::drag_uris_for;
use super::grid::grid_cell;
use super::list::build_list;
use super::list::list_row_key;
use super::strip::build_strip;
use super::*;
use crate::disks::DeviceGroup;
use meridian_style::Tier;
use meridian_toolkit::Axis;
use meridian_toolkit::Selection;
use meridian_toolkit::button;
use meridian_toolkit::lazy_grid;
use meridian_toolkit::memo;
use meridian_toolkit::overlay;
use meridian_toolkit::scroll;

fn test_device(
    id: &str,
    group: DeviceGroup,
    device_path: Option<&str>,
    mounted: bool,
    free: Option<u64>,
    total: Option<u64>,
) -> DiskDevice {
    DiskDevice {
        id: id.to_owned(),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: id.to_owned(),
        mount_point: mounted.then(|| PathBuf::from(format!("/{id}"))),
        device_path: device_path.map(str::to_owned),
        fs_type: String::new(),
        icon_name: "drive-harddisk-symbolic".to_owned(),
        group,
        is_system: false,
        is_mounted: mounted,
        is_encrypted: false,
        can_eject: false,
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: free,
        total_bytes: total,
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    }
}

#[test]
fn total_local_storage_deduplicates_backing_device_and_skips_removable() {
    let devices = vec![
        test_device(
            "root",
            DeviceGroup::Local,
            Some("/dev/nvme0n1p2"),
            true,
            Some(100),
            Some(500),
        ),
        test_device(
            "home",
            DeviceGroup::Local,
            Some("/dev/nvme0n1p2"),
            true,
            Some(100),
            Some(500),
        ),
        test_device(
            "data",
            DeviceGroup::Local,
            Some("/dev/nvme0n1p3"),
            true,
            Some(200),
            Some(1000),
        ),
        test_device("anon-a", DeviceGroup::Local, None, true, Some(10), Some(50)),
        test_device("anon-b", DeviceGroup::Local, None, true, Some(20), Some(50)),
        test_device(
            "usb",
            DeviceGroup::Removable,
            Some("/dev/sda1"),
            true,
            Some(999),
            Some(999),
        ),
        test_device(
            "unmounted",
            DeviceGroup::Local,
            Some("/dev/nvme0n1p4"),
            false,
            Some(50),
            Some(50),
        ),
    ];
    assert_eq!(total_local_storage(&devices), (330, 1600));
}

#[test]
fn item_opacity_prioritizes_cut_then_dragging_then_hidden() {
    let uri = "file:///tmp/demo.txt";
    let empty_set = HashSet::new();
    let with_uri = HashSet::from([uri.to_owned()]);

    assert_eq!(item_opacity(&empty_set, &empty_set, uri, false), None);
    assert_eq!(
        item_opacity(&empty_set, &empty_set, uri, true),
        Some(HIDDEN)
    );
    assert_eq!(
        item_opacity(&empty_set, &with_uri, uri, true),
        Some(DRAGGING)
    );
    assert_eq!(item_opacity(&with_uri, &with_uri, uri, true), Some(CUT));

    let mut hidden = FileEntry {
        path: PathBuf::from("/tmp/demo.txt"),
        is_hidden: true,
        ..FileEntry::default()
    };
    assert_eq!(entry_opacity(&empty_set, &empty_set, &hidden), Some(HIDDEN));
    hidden.is_hidden = false;
    assert_eq!(entry_opacity(&empty_set, &empty_set, &hidden), None);
    assert_eq!(
        entry_opacity(&empty_set, &with_uri, &hidden),
        Some(DRAGGING)
    );
}

#[test]
fn file_drag_phase_maps_drag_phases_to_begin_end_and_refused() {
    let uris: Rc<[String]> = Rc::from(["file:///tmp/a.txt".to_owned()]);
    let origin = (110.0, 75.0);
    let mut built = 0_usize;
    assert!(matches!(
        file_drag_phase_lazy(WindowId(1), meridian_toolkit::DragPhase::Began, origin, || {
            built += 1;
            Rc::clone(&uris)
        }),
        Message::DragBegan(WindowId(1), (110.0, 75.0), carried) if *carried == *uris
    ));
    assert_eq!(built, 1);
    assert!(matches!(
        file_drag_phase_lazy(
            WindowId(1),
            meridian_toolkit::DragPhase::Moved,
            origin,
            || {
                built += 1;
                Rc::clone(&uris)
            }
        ),
        Message::Noop
    ));
    assert!(matches!(
        file_drag_phase_lazy(
            WindowId(1),
            meridian_toolkit::DragPhase::Ended,
            origin,
            || {
                built += 1;
                Rc::clone(&uris)
            }
        ),
        Message::DragEnded(WindowId(1), false)
    ));
    assert!(matches!(
        file_drag_phase_lazy(
            WindowId(1),
            meridian_toolkit::DragPhase::Refused,
            origin,
            || {
                built += 1;
                Rc::clone(&uris)
            }
        ),
        Message::DragEnded(WindowId(1), true)
    ));
    assert_eq!(built, 1, "non-Began phases must not build drag URIs");
}

#[test]
fn ctrl_a_shares_selection_and_defers_drag_uris_until_drag() {
    let entries: Rc<Vec<FileEntry>> = Rc::new(
        (0..1_000)
            .map(|i| FileEntry {
                path: PathBuf::from(format!("/tmp/bulk/file_{i:04}.txt")),
                name: format!("file_{i:04}.txt"),
                display_name: format!("file_{i:04}.txt"),
                size: 128,
                mime_type: "text/plain".to_owned(),
                icon_name: "text-x-generic".to_owned(),
                ..FileEntry::default()
            })
            .collect(),
    );
    let mut selection = Selection::default();
    selection.all(entries.len());
    let selection = Rc::new(selection);

    let tiles = GridTiles {
        win_id: WindowId(1),
        pane_idx: 0,
        entries: Rc::clone(&entries),
        selection: Rc::clone(&selection),
        sel_mode: false,
        show_tags: false,
        zoom: 96.0,
        captions: Rc::from([]),
        cell: grid_cell(96.0, 0.0),
        cut: Rc::new(HashSet::new()),
        dragging: Rc::new(HashSet::new()),
        on_wallpaper: false,
        wallpaper_light: false,
        clock_24h: true,
        alone: None,
        thumbnails: false,
        thumbnail_store: crate::thumbnails::ThumbnailStore::default(),
        is_network_page: false,
    };

    // Building 40 visible tiles under Ctrl+A keeps a single shared Selection allocation
    // and builds the 1,000-element URI list lazily on demand.
    let built_tiles: Vec<View<Message>> = (0..40).map(|idx| tiles.tile(idx)).collect();
    assert_eq!(built_tiles.len(), 40);
    assert_eq!(
        drag_uris_for(&entries, &selection, 0).len(),
        1_000,
        "lazy drag provider must yield all selected URIs when a chosen item drags"
    );

    let mut single = Selection::default();
    single.press(5, meridian_toolkit::Modifiers::default());
    assert_eq!(
        drag_uris_for(&entries, &single, 0),
        vec!["file:///tmp/bulk/file_0000.txt".to_owned()],
        "dragging an unselected item must carry only that item's URI"
    );

    let pill_a = SelPillKey {
        entries: Rc::clone(&entries),
        selection: Rc::clone(&selection),
        density: meridian_toolkit::Density::Default,
    };
    let pill_b = SelPillKey {
        entries: Rc::clone(&entries),
        selection: Rc::clone(&selection),
        density: meridian_toolkit::Density::Default,
    };
    assert!(pill_a == pill_b, "SelPillKey must compare by Rc::ptr_eq");
}

struct LayoutProbe<F> {
    build: F,
    sizes: [Option<(f32, f32)>; 2],
}

impl<F> meridian_toolkit::surface::Component for LayoutProbe<F>
where
    F: Fn() -> View<Message>,
{
    type Message = Message;

    fn update(&mut self, message: Self::Message) {
        if let Message::WindowChanged {
            win, width, height, ..
        } = message
        {
            self.sizes[win.0 as usize] = Some((width, height));
        }
    }

    fn view(
        &self,
        _: &meridian_toolkit::Context,
    ) -> Vec<meridian_toolkit::surface::Surface<Self::Message>> {
        vec![meridian_toolkit::surface::window(
            "layout-probe",
            meridian_toolkit::surface::WindowOptions::new(),
            (self.build)(),
        )]
    }
}

fn size_msg(slot: u64, width: f32, height: f32) -> Message {
    Message::WindowChanged {
        win: WindowId(slot),
        width,
        height,
        maximized: false,
        active: false,
    }
}

fn probe_sizes(
    width: f32,
    height: f32,
    build: impl Fn() -> View<Message> + 'static,
) -> [Option<(f32, f32)>; 2] {
    let driver = meridian_toolkit::testing::Driver::with_size(width, height, |_| LayoutProbe {
        build,
        sizes: [None, None],
    });
    driver.with(|p| p.sizes)
}

fn two_tab_window() -> WindowState {
    use crate::ui::state::{TabState, WindowKind};
    WindowState {
        id: WindowId(1),
        kind: WindowKind::Window,
        details_visible: false,
        window_size: Some((700.0, 200.0)),
        narrow: false,
        tabs: vec![
            TabState::new(Location::Path(PathBuf::from("/tmp"))),
            TabState::new(Location::Path(PathBuf::from("/usr"))),
        ],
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
    }
}

#[test]
fn tabs_strip_leaves_vertical_clearance_above_pane_content() {
    let win = two_tab_window();
    let sizes = probe_sizes(700.0, 200.0, move || {
        let strip = crate::ui::toolbar::tabs_strip(&win, false, None)
            .expect("two tabs render a tab strip")
            .on_sized(|w, h| size_msg(0, w, h));
        let body = empty().expand().on_sized(|w, h| size_msg(1, w, h));
        meridian_toolkit::column![strip, body].expand().into()
    });
    let (strip_w, strip_h) = sizes[0].expect("tab strip measured");
    let (_, body_h) = sizes[1].expect("body measured");
    let vertical_gap = 200.0 - strip_h - body_h;
    assert!(
        vertical_gap >= 8.0,
        "tab strip must leave >= 8 px below it (got {vertical_gap} px; strip_h={strip_h}, body_h={body_h})"
    );
    assert!(
        (700.0 - strip_w - 8.0).abs() < 0.5,
        "tab strip horizontal margin must reserve 8 px total (got strip_w={strip_w})"
    );
}

#[test]
fn search_filters_wrap_instead_of_clipping_at_narrow_width() {
    let build_pane = || {
        let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
        pane.search_open = true;
        pane
    };
    let wide = probe_sizes(600.0, 200.0, move || {
        let pane = build_pane();
        let filters = build_search_filters(WindowId(1), 0, &pane, 0.0)
            .expect("path folder renders search filters")
            .on_sized(|w, h| size_msg(0, w, h));
        meridian_toolkit::column![filters, empty().expand()]
            .expand()
            .into()
    });
    let narrow = probe_sizes(220.0, 200.0, move || {
        let pane = build_pane();
        let filters = build_search_filters(WindowId(1), 0, &pane, 0.0)
            .expect("path folder renders search filters")
            .on_sized(|w, h| size_msg(0, w, h));
        meridian_toolkit::column![filters, empty().expand()]
            .expand()
            .into()
    });
    let (_, wide_h) = wide[0].expect("wide filter strip measured");
    let (_, narrow_h) = narrow[0].expect("narrow filter strip measured");
    assert!(
        narrow_h > wide_h + 20.0,
        "narrow filter strip must wrap onto another row instead of clipping (wide_h={wide_h}, narrow_h={narrow_h})"
    );

    let overlay_narrow = probe_sizes(220.0, 200.0, move || {
        let pane = build_pane();
        let filters = build_search_filters(WindowId(1), 0, &pane, 0.0)
            .expect("path folder renders search filters")
            .on_sized(|w, h| size_msg(0, w, h));
        overlay![empty().expand(), filters].expand().into()
    });
    let (_, overlay_narrow_h) = overlay_narrow[0].expect("narrow overlay filter strip measured");
    assert!(
        overlay_narrow_h > wide_h + 20.0,
        "narrow floating filter strip must wrap inside overlay (wide_h={wide_h}, overlay_narrow_h={overlay_narrow_h})"
    );
}

fn test_file_entry(name: &str) -> FileEntry {
    FileEntry {
        path: PathBuf::from(format!("/tmp/{name}")),
        name: name.to_owned(),
        display_name: name.to_owned(),
        size: 1024,
        mime_type: "application/octet-stream".to_owned(),
        icon_name: "text-x-generic".to_owned(),
        ..FileEntry::default()
    }
}

fn test_grid_tiles(
    entries: Vec<FileEntry>,
    zoom: f32,
    selection: Selection,
    alone: Option<usize>,
    on_wallpaper: bool,
) -> GridTiles {
    let cell = grid_cell(zoom, 0.0);
    GridTiles {
        win_id: WindowId(1),
        pane_idx: 0,
        entries: Rc::new(entries),
        selection: Rc::new(selection),
        sel_mode: false,
        show_tags: false,
        zoom,
        captions: Rc::from([]),
        cell,
        cut: Rc::new(HashSet::new()),
        dragging: Rc::new(HashSet::new()),
        on_wallpaper,
        wallpaper_light: false,
        clock_24h: true,
        alone,
        thumbnails: false,
        thumbnail_store: crate::thumbnails::ThumbnailStore::default(),
        is_network_page: false,
    }
}

struct InteractionProbe<F> {
    build: F,
    messages: Vec<Message>,
}

impl<F> meridian_toolkit::surface::Component for InteractionProbe<F>
where
    F: Fn() -> View<Message>,
{
    type Message = Message;

    fn update(&mut self, message: Self::Message) {
        self.messages.push(message);
    }

    fn view(
        &self,
        _: &meridian_toolkit::Context,
    ) -> Vec<meridian_toolkit::surface::Surface<Self::Message>> {
        vec![meridian_toolkit::surface::window(
            "interaction-probe",
            meridian_toolkit::surface::WindowOptions::new(),
            (self.build)(),
        )]
    }
}

#[test]
fn grid_tile_shrink_wraps_short_name_and_keeps_touch_target_at_min_zoom() {
    for zoom in [48.0_f32, 96.0_f32] {
        let (cell_w, cell_h) = grid_cell(zoom, 0.0);
        let sizes = probe_sizes(cell_w, cell_h, move || {
            let tiles = test_grid_tiles(
                vec![test_file_entry("big.bin")],
                zoom,
                Selection::default(),
                None,
                false,
            );
            lazy_grid(1, 1, (cell_w, cell_h), move |idx| {
                tiles.tile(idx).on_sized(|w, h| size_msg(0, w, h))
            })
            .into()
        });
        let (tile_w, tile_h) = sizes[0].expect("grid tile measured");
        assert!(
            tile_w < cell_w,
            "zoom {zoom}: short-name tile width ({tile_w}) must shrink inside cell_w ({cell_w})"
        );
        assert!(
            tile_h < cell_h,
            "zoom {zoom}: 1-line tile height ({tile_h}) must shrink inside cell_h ({cell_h})"
        );
        assert!(
            tile_w >= 48.0 && tile_h >= 48.0,
            "zoom {zoom}: touch target ({tile_w}x{tile_h}) must stay >= 48x48"
        );
    }
}

#[test]
fn grid_empty_canvas_inside_cell_passes_clicks_and_band_drag_to_background() {
    let zoom = 96.0_f32;
    let (cell_w, cell_h) = grid_cell(zoom, 0.0);
    let mut driver =
        meridian_toolkit::testing::Driver::with_size(cell_w, cell_h, |_| InteractionProbe {
            build: move || {
                let tiles = test_grid_tiles(
                    vec![test_file_entry("big.bin")],
                    zoom,
                    Selection::default(),
                    None,
                    false,
                );
                scroll(
                    Axis::Down,
                    lazy_grid(1, 1, (cell_w, cell_h), move |idx| tiles.tile(idx))
                        .on_band(|band| Message::BandSelect(WindowId(1), 0, band.into())),
                )
                .expand()
                .into()
            },
            messages: Vec::new(),
        });

    // Clicking the side flank or the empty space below a 1-line filename must not hit the item.
    driver.click_at(2.0, 24.0);
    driver.click_at(cell_w / 2.0, cell_h - 4.0);
    let flank_or_bottom_hits = driver.with(|p| {
        p.messages
            .iter()
            .any(|m| matches!(m, Message::ItemClick(..)))
    });
    assert!(
        !flank_or_bottom_hits,
        "clicks on open canvas beside or below a 1-line tile must not hit ItemClick"
    );

    // Clicking the icon center hits the item.
    driver.click_at(cell_w / 2.0, 48.0);
    assert!(
        driver.with(|p| {
            p.messages
                .iter()
                .any(|m| matches!(m, Message::ItemClick(_, _, 0, _)))
        }),
        "click on the icon must hit ItemClick(0)"
    );

    // Starting a rubber-band drag in the empty space below the 1-line tile selects cell 0.
    driver.drag_pointer((cell_w / 2.0, cell_h - 4.0), (cell_w / 2.0, 24.0));
    assert!(
        driver.with(|p| {
            p.messages
                .iter()
                .any(|m| matches!(m, Message::BandSelect(_, _, band) if band.cells.contains(&0)))
        }),
        "band drag started in empty space below a 1-line tile must select the cell"
    );
}

#[test]
fn single_selected_alone_tile_shrink_wraps_short_name_and_overflows_long_name() {
    let zoom = 96.0_f32;
    let (cell_w, cell_h) = grid_cell(zoom, 0.0);

    let mut short_sel = Selection::default();
    short_sel.press(0, Modifiers::default());
    let short_sizes = probe_sizes(cell_w, cell_h, move || {
        let tiles = test_grid_tiles(
            vec![test_file_entry("big.bin")],
            zoom,
            short_sel.clone(),
            Some(0),
            false,
        );
        lazy_grid(1, 1, (cell_w, cell_h), move |idx| {
            tiles.tile(idx).on_sized(|w, h| size_msg(0, w, h))
        })
        .into()
    });
    let (short_w, short_h) = short_sizes[0].expect("short alone tile measured");
    assert!(
        short_w < cell_w && short_h < cell_h,
        "short alone tile ({short_w}x{short_h}) must wrap only the compact tile inside ({cell_w}x{cell_h})"
    );

    let long_name =
        "very_long_archive_filename_that_wraps_across_multiple_lines_when_expanded_in_grid.tar.gz";
    let mut long_sel = Selection::default();
    long_sel.press(0, Modifiers::default());
    let mut driver =
        meridian_toolkit::testing::Driver::with_size(cell_w, cell_h * 2.0, |_| InteractionProbe {
            build: move || {
                let tiles = test_grid_tiles(
                    vec![test_file_entry(long_name)],
                    zoom,
                    long_sel.clone(),
                    Some(0),
                    false,
                );
                lazy_grid(1, 1, (cell_w, cell_h), move |idx| tiles.tile(idx))
                    .raise(Some(0))
                    .into()
            },
            messages: Vec::new(),
        });
    driver.click_at(cell_w / 2.0, cell_h + 6.0);
    assert!(
        driver.with(|p| {
            p.messages
                .iter()
                .any(|m| matches!(m, Message::ItemClick(_, _, 0, _)))
        }),
        "expanded alone filename must remain clickable past cell_h"
    );
}

#[test]
fn tagged_and_emblemed_tiles_fit_within_grid_cell_width_across_zooms() {
    let mut entry = test_file_entry("doc");
    entry.is_locked = true;
    entry.is_symlink = true;
    entry.tags = vec!["Red".to_owned(), "Blue".to_owned()];

    for zoom in [48.0_f32, 64.0, 96.0, 168.0, 256.0] {
        let (cell_w, cell_h) = grid_cell(zoom, 0.0);
        let entry = entry.clone();
        let sizes = probe_sizes(cell_w + 64.0, cell_h, move || {
            let mut tiles =
                test_grid_tiles(vec![entry.clone()], zoom, Selection::default(), None, false);
            tiles.show_tags = true;
            overlay![tiles.tile(0).on_sized(|w, h| size_msg(0, w, h))]
                .align(Align::Start, Align::Start)
                .into()
        });
        let (tile_w, _) = sizes[0].expect("tagged and emblemed tile measured");
        assert!(
            tile_w <= cell_w + 0.01,
            "zoom {zoom}: tagged+emblemed tile width ({tile_w}) must fit inside cell_w ({cell_w})"
        );
    }
}

pub(crate) use self::style_probes::{StyleMsg, StyleProbe, assert_squircle_radius};

pub(crate) mod style_probes {
    use super::{Message, View, Widget};

    #[derive(Clone)]
    pub(crate) enum StyleMsg {
        SetChoices(meridian_style::Choices),
        Noop,
    }

    pub(crate) struct StyleProbe<F> {
        pub(crate) choices: meridian_style::Choices,
        pub(crate) build: F,
    }

    impl<F: Fn() -> View<Message>> StyleProbe<F> {
        pub(crate) fn new(choices: meridian_style::Choices, build: F) -> Self {
            Self { choices, build }
        }
    }

    impl<F> meridian_toolkit::surface::Component for StyleProbe<F>
    where
        F: Fn() -> View<Message>,
    {
        type Message = StyleMsg;

        fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
            meridian_style::Choices {
                density: self.choices.density,
                corner_scale: self.choices.corner_scale,
                simple_corners: self.choices.simple_corners,
                glass: self.choices.glass,
                ..session
            }
        }

        fn update(&mut self, message: Self::Message) {
            if let StyleMsg::SetChoices(choices) = message {
                self.choices = choices;
            }
        }

        fn view(
            &self,
            _: &meridian_toolkit::Context,
        ) -> Vec<meridian_toolkit::surface::Surface<Self::Message>> {
            vec![meridian_toolkit::surface::window(
                "style-probe",
                meridian_toolkit::surface::WindowOptions::new(),
                (self.build)().map(|_| StyleMsg::Noop),
            )]
        }
    }

    pub(crate) fn assert_squircle_radius(
        name: &str,
        corner_scale: f32,
        rect: &meridian_canvas::Rectangle,
    ) -> f32 {
        let half = rect.rect.width.min(rect.rect.height) / 2.0;
        let r = rect.radii[0];
        assert!(
            r > 0.0 && r < half - 0.01,
            "{name} at corner_scale={corner_scale}: radius {r} must stay below half={half} (rect={:?})",
            rect.rect
        );
        r
    }
}

fn approx_color(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3)
}

fn two_tile_grid_driver(
    alpha: FileEntry,
    beta: FileEntry,
    choices: meridian_style::Choices,
) -> meridian_toolkit::testing::Driver<StyleProbe<impl Fn() -> View<Message>>> {
    let zoom = 64.0_f32;
    let (cell_w, cell_h) = grid_cell(zoom, 0.0);
    let entries = vec![alpha, beta];
    let mut selection = Selection::default();
    selection.press(0, Modifiers::default());
    meridian_toolkit::testing::Driver::with_size(cell_w * 2.0 + 32.0, cell_h + 32.0, |_| {
        StyleProbe {
            choices,
            build: move || {
                let tiles = test_grid_tiles(entries.clone(), zoom, selection.clone(), None, false);
                row![tiles.tile(0), tiles.tile(1)]
                    .spacing(12.0)
                    .margin(Insets::all(8.0))
                    .into()
            },
        }
    })
}

#[test]
fn grid_tile_hover_distinguishes_selected_from_unselected_and_matches_washed_item() {
    let alpha = test_file_entry("alpha.txt");
    let beta = test_file_entry("beta.txt");
    let (alpha_path, beta_path) = (alpha.path.clone(), beta.path.clone());
    let choices = meridian_style::Choices::default();
    let style = meridian_style::Style::new(choices);
    let mut driver = two_tile_grid_driver(alpha, beta, choices);

    let selected_rest = driver
        .drawn_background_of_key(&alpha_path)
        .expect("selected grid tile has background fill");
    assert!(approx_color(selected_rest.color, style.accent.soft));
    assert!(driver.drawn_background_of_key(&beta_path).is_none());

    let selected_x = selected_rest.rect.x + selected_rest.rect.width / 2.0;
    let selected_y = selected_rest.rect.y + selected_rest.rect.height / 2.0;
    let unselected_x = selected_rest.rect.x + selected_rest.rect.width + 52.0;

    driver.pointer_move(unselected_x, selected_y);
    let unsel_hover = driver
        .drawn_background_of_key(&beta_path)
        .expect("hovered unselected grid tile has background fill");
    assert!(approx_color(
        unsel_hover.color,
        meridian_style::alpha(style.accent.soft, 0.5)
    ));

    driver.pointer_move(selected_x, selected_y);
    let sel_hover = driver
        .drawn_background_of_key(&alpha_path)
        .expect("hovered selected grid tile has background fill");
    let expected_sel_hover = meridian_style::alpha(style.accent.soft, 1.4);
    assert!(approx_color(sel_hover.color, expected_sel_hover));
    assert!(!approx_color(sel_hover.color, unsel_hover.color));

    driver.pointer_down(selected_x, selected_y);
    let sel_pressed = driver
        .drawn_background_of_key(&alpha_path)
        .expect("pressed selected grid tile has background fill");
    assert!(
        sel_pressed.color[3] > sel_hover.color[3]
            && (sel_pressed.color[0] - style.accent.soft[0]).abs() < 1e-3
            && (sel_pressed.color[1] - style.accent.soft[1]).abs() < 1e-3
            && (sel_pressed.color[2] - style.accent.soft[2]).abs() < 1e-3,
        "pressed selected fill {:?} must deepen accent wash beyond hover {:?}",
        sel_pressed.color,
        sel_hover.color
    );
    driver.pointer_up();
    let sel_after = driver
        .drawn_background_of_key(&alpha_path)
        .expect("selected hover restored after release");
    assert!(approx_color(sel_after.color, expected_sel_hover));
}

#[test]
fn selection_pill_and_filter_pills_use_squircle_radii_across_corner_tiers() {
    let entries = Rc::new(vec![test_file_entry("report.pdf")]);
    let mut sel = Selection::default();
    sel.press(0, Modifiers::default());
    let selection = Rc::new(sel);
    let (mut sel_radii, mut filter_radii) = (Vec::new(), Vec::new());

    for corner_scale in [1.0_f32, 1.5_f32] {
        let entries = Rc::clone(&entries);
        let selection = Rc::clone(&selection);
        let choices = meridian_style::Choices {
            corner_scale,
            simple_corners: false,
            ..meridian_style::Choices::default()
        };
        let driver = meridian_toolkit::testing::Driver::with_size(400.0, 200.0, |_| StyleProbe {
            choices,
            build: move || {
                let sel_pill = render_sel_pill(&SelPillKey {
                    entries: Rc::clone(&entries),
                    selection: Rc::clone(&selection),
                    density: meridian_toolkit::density(),
                });
                let filter = filter_dropdown(
                    "Anything".into(),
                    false,
                    vec![("Anything".into(), true, Message::Noop)],
                    "filter-kind",
                );
                meridian_toolkit::column![sel_pill, filter]
                    .spacing(8.0)
                    .align(Align::Start, Align::Start)
                    .into()
            },
        });

        let style = meridian_style::Style::new(choices);
        let expected_fill = if style.glass {
            style.glass(Tier::Bar).fill
        } else {
            style.sidebar.background
        };
        let sel_rect = driver
            .drawn_background_of_key("selection-pill-body")
            .expect("sel_pill background drawn");
        let filter_rect = driver
            .drawn_background_of_key("filter-kind")
            .expect("filter_pill background drawn");
        assert!(approx_color(sel_rect.color, expected_fill));
        assert!(approx_color(filter_rect.color, expected_fill));
        sel_radii.push(assert_squircle_radius("sel_pill", corner_scale, &sel_rect));
        filter_radii.push(assert_squircle_radius(
            "filter_pill",
            corner_scale,
            &filter_rect,
        ));
    }

    assert!(sel_radii[1] > sel_radii[0]);
    assert!(filter_radii[1] > filter_radii[0]);
}

#[test]
fn floating_pills_use_floating_surface_and_active_accent_state() {
    let entries = Rc::new(vec![test_file_entry("report.pdf")]);
    let mut sel = Selection::default();
    sel.press(0, Modifiers::default());
    let selection = Rc::new(sel);

    for glass in [false, true] {
        let entries = Rc::clone(&entries);
        let selection = Rc::clone(&selection);
        let choices = meridian_style::Choices {
            glass,
            ..meridian_style::Choices::default()
        };
        let style = meridian_style::Style::new(choices);
        let expected_surface = if glass {
            style.glass(Tier::Bar).fill
        } else {
            style.sidebar.background
        };
        let mut driver =
            meridian_toolkit::testing::Driver::with_size(400.0, 200.0, |_| StyleProbe {
                choices,
                build: move || {
                    let sel_pill = render_sel_pill(&SelPillKey {
                        entries: Rc::clone(&entries),
                        selection: Rc::clone(&selection),
                        density: meridian_toolkit::density(),
                    });
                    let inactive = filter_dropdown(
                        "Anything".into(),
                        false,
                        vec![("Anything".into(), true, Message::Noop)],
                        "filter-kind",
                    );
                    let active = filter_dropdown(
                        "Today".into(),
                        true,
                        vec![("Today".into(), true, Message::Noop)],
                        "filter-date",
                    );
                    meridian_toolkit::column![sel_pill, inactive, active]
                        .spacing(8.0)
                        .align(Align::Start, Align::Start)
                        .into()
                },
            });

        for key in ["selection-pill-body", "filter-kind", "filter-date"] {
            let rect = driver
                .drawn_background_of_key(key)
                .expect("floating surface pill drawn");
            assert!(approx_color(rect.color, expected_surface));
        }
        assert!(
            driver
                .drawn_background_of_key(("filter-kind", "trigger"))
                .is_none()
        );
        let active_rest = driver
            .drawn_background_of_key(("filter-date", "trigger"))
            .expect("active filter trigger draws accent wash");
        assert!(approx_color(active_rest.color, style.accent.soft));

        let inactive_rect = driver.drawn_background_of_key("filter-kind").unwrap();
        driver.pointer_move(
            inactive_rect.rect.x + inactive_rect.rect.width / 2.0,
            inactive_rect.rect.y + inactive_rect.rect.height / 2.0,
        );
        assert!(
            driver
                .drawn_background_of_key(("filter-kind", "trigger"))
                .is_some()
        );
        assert!(approx_color(
            driver.drawn_background_of_key("filter-kind").unwrap().color,
            expected_surface,
        ));

        driver.pointer_move(
            active_rest.rect.x + active_rest.rect.width / 2.0,
            active_rest.rect.y + active_rest.rect.height / 2.0,
        );
        let active_hover = driver
            .drawn_background_of_key(("filter-date", "trigger"))
            .expect("hovered active filter trigger drawn");
        assert!(approx_color(
            active_hover.color,
            meridian_style::alpha(style.accent.soft, 1.4),
        ));
    }
}

fn search_clearance_driver(
    search_open: bool,
    search_filters_height: Option<f32>,
) -> (
    meridian_toolkit::testing::Driver<StyleProbe<impl Fn() -> View<Message>>>,
    PathBuf,
) {
    let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
    pane.view_mode = ViewMode::Grid;
    pane.grid_zoom = 64;
    pane.search_open = search_open;
    pane.search_filters_height = search_filters_height;
    pane.entries = Rc::new(
        (0..16)
            .map(|i| test_file_entry(&format!("file-{i:02}.txt")))
            .collect(),
    );
    let first_path = pane.entries[0].path.clone();
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    let mut sel = Selection::default();
    sel.press(0, ctrl);
    sel.press(1, ctrl);
    pane.selection = Rc::new(sel);
    let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
    let thumbnails = crate::thumbnails::ThumbnailStore::default();
    let devices = Rc::new(Vec::new());
    let busy = Rc::new(HashMap::new());
    let driver = meridian_toolkit::testing::Driver::with_size(480.0, 280.0, |_| StyleProbe {
        choices: meridian_style::Choices::default(),
        build: move || {
            let marks = FileMarks {
                cut: &cut,
                dragging: &dragging,
                thumbnails: &thumbnails,
                clock_24h: true,
            };
            pane_files(
                WindowId(1),
                0,
                true,
                &pane,
                None,
                &devices,
                &busy,
                marks,
                PaneChrome::default(),
            )
        },
    });
    (driver, first_path)
}

#[test]
fn search_filters_float_over_grid_with_clearance_and_scroll_underneath() {
    let (mut open_driver, first_path) = search_clearance_driver(true, None);
    let filter_rect = open_driver
        .drawn_background_of_key("filter-kind")
        .expect("filter pill drawn");
    let first_tile = open_driver
        .drawn_background_of_key(&first_path)
        .expect("first grid tile drawn");
    let filter_bottom = filter_rect.rect.y + filter_rect.rect.height;
    assert!((filter_rect.rect.y - FILTER_BAR_TOP).abs() < 0.5);
    assert!(
        first_tile.rect.y >= filter_bottom + FILTER_BAR_BOTTOM - 0.5,
        "first tile y={} must start below floating filter bar (bottom={filter_bottom})",
        first_tile.rect.y
    );

    open_driver.scroll(48.0);
    let filter_after = open_driver
        .drawn_background_of_key("filter-kind")
        .expect("filter pill stays pinned after scroll");
    let scrolled_tile = open_driver
        .drawn_background_of_key(&first_path)
        .expect("scrolled tile remains rendered under floating filter bar");
    assert!((filter_after.rect.y - FILTER_BAR_TOP).abs() < 0.5);
    assert!(
        scrolled_tile.rect.y < filter_bottom,
        "scrolled tile y={} must pass underneath floating filter bar (bottom={filter_bottom})",
        scrolled_tile.rect.y
    );

    let (wrapped_driver, wrapped_path) = search_clearance_driver(true, Some(64.0));
    let wrapped_tile = wrapped_driver
        .drawn_background_of_key(&wrapped_path)
        .expect("first tile drawn below wrapped filter bar");
    assert!(
        wrapped_tile.rect.y >= FILTER_BAR_TOP + 64.0 + FILTER_BAR_BOTTOM - 0.5,
        "wrapped clearance must shift first tile down (got y={})",
        wrapped_tile.rect.y
    );

    let (closed_driver, closed_path) = search_clearance_driver(false, None);
    assert!(
        closed_driver
            .drawn_background_of_key("filter-kind")
            .is_none()
    );
    let closed_tile = closed_driver
        .drawn_background_of_key(&closed_path)
        .expect("first tile drawn when search is closed");
    assert!(
        closed_tile.rect.y + 20.0 < first_tile.rect.y,
        "closing search must remove filter top clearance (closed y={}, open y={})",
        closed_tile.rect.y,
        first_tile.rect.y
    );
}

#[test]
fn search_filter_transition_key_tracks_only_clearance_changes() {
    let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
    let closed = filter_clearance_transition_key(&pane);
    pane.search_open = true;
    let open_single = filter_clearance_transition_key(&pane);
    assert_ne!(
        closed, open_single,
        "toggling search open must trigger the Spring::SWIFT layout transition"
    );

    pane.search.text = "report".into();
    assert_eq!(
        filter_clearance_transition_key(&pane),
        open_single,
        "typing search text without changing filter clearance must not retrigger the layout transition"
    );

    pane.search_filters_height = Some(68.0);
    let open_wrapped = filter_clearance_transition_key(&pane);
    assert_ne!(open_single, open_wrapped);

    pane.search_open = false;
    pane.search_filters_height = None;
    assert_eq!(filter_clearance_transition_key(&pane), closed);
}

#[test]
fn resizing_across_filter_wrap_updates_clearance_key_and_tile_position() {
    use meridian_toolkit::surface::{Component, Surface, WindowOptions, window};

    struct ResizeClearanceProbe {
        pane: PaneState,
        devices: Rc<Vec<DiskDevice>>,
        cut: Rc<HashSet<String>>,
        dragging: Rc<HashSet<String>>,
        thumbnails: crate::thumbnails::ThumbnailStore,
        busy: Rc<HashMap<String, DeviceOp>>,
    }

    impl Component for ResizeClearanceProbe {
        type Message = Message;

        fn update(&mut self, msg: Message) {
            if let Message::SearchFiltersSized(_, _, height) = msg {
                self.pane.search_filters_height = (height > 0.0).then_some(height);
            }
        }

        fn view(&self, _: &meridian_toolkit::Context) -> Vec<Surface<Message>> {
            let marks = FileMarks {
                cut: &self.cut,
                dragging: &self.dragging,
                thumbnails: &self.thumbnails,
                clock_24h: true,
            };
            let body = pane_files(
                WindowId(1),
                0,
                true,
                &self.pane,
                None,
                &self.devices,
                &self.busy,
                marks,
                PaneChrome::default(),
            );
            vec![window("probe", WindowOptions::new(), body)]
        }
    }

    let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
    pane.view_mode = ViewMode::Grid;
    pane.grid_zoom = 64;
    pane.search_open = true;
    pane.entries = Rc::new(vec![
        test_file_entry("alpha.txt"),
        test_file_entry("beta.txt"),
    ]);
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    let mut selection = Selection::default();
    selection.press(0, ctrl);
    selection.press(1, ctrl);
    pane.selection = Rc::new(selection);
    let first_path = pane.entries[0].path.clone();

    let mut driver =
        meridian_toolkit::testing::Driver::with_size(640.0, 320.0, |_| ResizeClearanceProbe {
            pane,
            devices: Rc::new(Vec::new()),
            cut: Rc::new(HashSet::new()),
            dragging: Rc::new(HashSet::new()),
            thumbnails: crate::thumbnails::ThumbnailStore::default(),
            busy: Rc::new(HashMap::new()),
        });
    let wide_key = driver.with(|p| filter_clearance_transition_key(&p.pane));
    let wide_tile_y = driver
        .drawn_background_of_key(&first_path)
        .expect("first tile drawn at wide width")
        .rect
        .y;

    driver.resize(260.0, 320.0);
    let narrow_key = driver.with(|p| filter_clearance_transition_key(&p.pane));
    let narrow_height = driver
        .with(|p| p.pane.search_filters_height)
        .expect("wrapped search filters reported height");
    let narrow_tile_y = driver
        .drawn_background_of_key(&first_path)
        .expect("first tile drawn at narrow width")
        .rect
        .y;
    assert_ne!(
        wide_key, narrow_key,
        "resizing across filter wrap must change the resize transition key"
    );
    assert!(
        narrow_tile_y >= FILTER_BAR_TOP + narrow_height + FILTER_BAR_BOTTOM - 0.5,
        "wrapped tile y={narrow_tile_y} must clear wrapped filter bar height {narrow_height}"
    );
    assert!(
        narrow_tile_y > wide_tile_y + 10.0,
        "wrapped filter chips must shift grid content downward (wide={wide_tile_y}, narrow={narrow_tile_y})"
    );

    driver.resize(640.0, 320.0);
    assert_eq!(
        driver.with(|p| filter_clearance_transition_key(&p.pane)),
        wide_key,
        "widening back above filter wrap must restore the original clearance key"
    );
}

fn density_test_pane() -> PaneState {
    let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
    pane.entries = Rc::new(vec![
        test_file_entry("alpha.txt"),
        test_file_entry("beta.txt"),
    ]);
    let mut s = Selection::default();
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    s.press(0, ctrl);
    s.press(1, ctrl);
    pane.selection = Rc::new(s);
    pane.list_zoom = 20;
    pane.grid_zoom = 64;
    pane
}

fn build_density_views(
    pane: &PaneState,
    cut: &Rc<HashSet<String>>,
    dragging: &Rc<HashSet<String>>,
) -> View<Message> {
    let thumbnails = crate::thumbnails::ThumbnailStore::default();
    let marks = FileMarks {
        cut,
        dragging,
        thumbnails: &thumbnails,
        clock_24h: true,
    };
    let filter = filter_dropdown(
        "Anything".into(),
        false,
        vec![("Anything".into(), true, Message::Noop)],
        "filter-kind",
    );
    let list = build_list(WindowId(1), 0, false, pane, marks, PaneChrome::default());
    let grid = build_grid(WindowId(1), 0, false, pane, marks, PaneChrome::default());
    let sel_pill = memo(
        SelPillKey {
            entries: pane.visible_entries_rc(),
            selection: Rc::clone(&pane.selection),
            density: meridian_toolkit::density(),
        },
        render_sel_pill,
    );
    meridian_toolkit::column![
        filter,
        sel_pill,
        overlay![list].min_size(580.0, 160.0).max_height(160.0),
        overlay![grid].min_size(580.0, 220.0).max_height(220.0),
    ]
    .spacing(8.0)
    .into()
}

#[test]
fn views_follow_density_tiers_and_invalidate_memo() {
    let pane = density_test_pane();
    let alpha_path = pane.entries[0].path.clone();
    let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
    let initial = meridian_style::Choices {
        density: meridian_toolkit::Density::Compact,
        ..meridian_style::Choices::default()
    };
    let mut driver = meridian_toolkit::testing::Driver::with_size(600.0, 560.0, |_| {
        StyleProbe::new(initial, move || build_density_views(&pane, &cut, &dragging))
    });

    let mut grid_heights = Vec::new();
    for density in meridian_toolkit::Density::ALL {
        driver.send(StyleMsg::SetChoices(meridian_style::Choices {
            density,
            ..initial
        }));
        let metrics = density.metrics();
        let filter_h = driver
            .drawn_background_of_key("filter-kind")
            .expect("filter pill drawn")
            .rect
            .height;
        let sel_h = driver
            .drawn_background_of_key("selection-pill-body")
            .expect("sel pill drawn")
            .rect
            .height;
        let row_h = driver
            .drawn_background_of_key(list_row_key(WindowId(1), 0, &alpha_path))
            .expect("list row drawn")
            .rect
            .height;
        let expected_row = (20.0 + 2.0 * metrics.row_ends).max(metrics.table_row);
        assert!((filter_h - metrics.small_button).abs() < 0.5);
        assert!((sel_h - metrics.small_button).abs() < 0.5);
        assert!((row_h - expected_row).abs() < 0.5);
        grid_heights.push(
            driver
                .drawn_background_of_key(&alpha_path)
                .expect("grid tile drawn")
                .rect
                .height,
        );
    }

    assert!(grid_heights[0] < grid_heights[1] && grid_heights[1] < grid_heights[2]);
    assert_eq!(grid_cell(64.0, 0.0), (108.0, 136.0));
}

fn build_columns_and_filters(
    pane: &PaneState,
    cut: &Rc<HashSet<String>>,
    dragging: &Rc<HashSet<String>>,
) -> View<Message> {
    let thumbnails = crate::thumbnails::ThumbnailStore::default();
    let marks = FileMarks {
        cut,
        dragging,
        thumbnails: &thumbnails,
        clock_24h: true,
    };
    let one = filter_dropdown(
        "One".into(),
        false,
        vec![("Anything".into(), true, Message::Noop)],
        "filter-one",
    );
    let three = filter_dropdown(
        "Three".into(),
        false,
        vec![
            ("Anything".into(), true, Message::Noop),
            ("Images".into(), false, Message::Noop),
            ("Audio".into(), false, Message::Noop),
        ],
        "filter-three",
    );
    let col = build_strip(WindowId(1), 0, false, pane, marks, PaneChrome::default());
    meridian_toolkit::column![
        one,
        three,
        overlay![col].min_size(260.0, 200.0).max_height(200.0),
    ]
    .spacing(8.0)
    .into()
}

#[test]
fn columns_rows_and_filter_menu_items_follow_density_tiers() {
    let pane = density_test_pane();
    let alpha_path = pane.entries[0].path.clone();
    let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
    let initial = meridian_style::Choices {
        density: meridian_toolkit::Density::Compact,
        ..meridian_style::Choices::default()
    };
    let mut driver = meridian_toolkit::testing::Driver::with_size(400.0, 360.0, |_| {
        StyleProbe::new(initial, move || {
            build_columns_and_filters(&pane, &cut, &dragging)
        })
    });

    for density in meridian_toolkit::Density::ALL {
        driver.send(StyleMsg::SetChoices(meridian_style::Choices {
            density,
            ..initial
        }));
        let metrics = density.metrics();
        let col_row = driver
            .drawn_background_of_key(list_row_key(WindowId(1), 0, &alpha_path))
            .expect("columns row drawn");
        let expected_row = (20.0 + 2.0 * metrics.row_ends).max(metrics.table_row);
        assert!((col_row.rect.height - expected_row).abs() < 0.5);

        driver.press_key("filter-one");
        let one_h = driver
            .drawn_background_of_key(("filter-one", "menu"))
            .expect("one-item filter menu opened")
            .rect
            .height;
        driver.shortcut("Escape");

        driver.press_key("filter-three");
        let three_h = driver
            .drawn_background_of_key(("filter-three", "menu"))
            .expect("three-item filter menu opened")
            .rect
            .height;
        driver.shortcut("Escape");

        let item_h = (three_h - one_h) / 2.0;
        assert!(
            (item_h - metrics.menu_item).abs() < 0.5,
            "{density:?}: filter menu item height {item_h} != {}",
            metrics.menu_item
        );
    }
}

#[test]
fn computer_page_fits_narrow_split_pane_without_clipping_and_keeps_fixed_grid_when_wide() {
    let make_dev = |id: &str, name: &str| DiskDevice {
        id: id.to_owned(),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: name.to_owned(),
        mount_point: Some(PathBuf::from(format!("/mnt/{id}"))),
        device_path: Some(format!("/dev/{id}")),
        fs_type: "ext4".to_owned(),
        icon_name: "drive-harddisk".to_owned(),
        group: DeviceGroup::Local,
        is_system: id == "sys",
        is_mounted: true,
        is_encrypted: false,
        can_eject: id != "sys",
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: Some(120 << 30),
        total_bytes: Some(512 << 30),
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    };
    let devices = vec![
        make_dev("sys", "System Partition With Very Long Name"),
        make_dev("data1", "Workspace NVMe Storage"),
        make_dev("data2", "Backup Archive Volume"),
    ];
    let build_for = |devs: Vec<DiskDevice>, pane_width: Option<f32>| {
        let actions = ComputerActions {
            activate: Rc::new(|_| Message::Noop),
            open_new_tab: None,
            eject: Some(Rc::new(|_| Message::Noop)),
            menu: None,
            show_hidden: None,
            on_drop: None,
            ask_drop: false,
            connect_server: None,
            busy_devices: Rc::default(),
        };
        computer_page(&devs, false, pane_width, PaneChrome::default(), &actions)
    };

    for split_w in [240.0_f32, 440.0_f32] {
        let devs = devices.clone();
        let driver = meridian_toolkit::testing::Driver::with_size(split_w, 600.0, |_| {
            StyleProbe::new(meridian_style::Choices::default(), move || {
                build_for(devs.clone(), Some(split_w))
            })
        });
        let summary_rect = driver
            .drawn_background_of_key("computer-summary")
            .expect("summary card drawn in split pane")
            .rect;
        assert!(
            summary_rect.x >= 0.0 && summary_rect.x + summary_rect.width <= split_w + 0.5,
            "split_w={split_w}: summary card overflowed split pane ({summary_rect:?})"
        );
        let bar_rect = driver
            .drawn_background_of_key("computer-storage-bar")
            .expect("storage bar drawn in split pane")
            .rect;
        assert!(
            bar_rect.x >= summary_rect.x
                && bar_rect.x + bar_rect.width <= summary_rect.x + summary_rect.width + 0.5,
            "split_w={split_w}: storage bar overflowed summary card (bar={bar_rect:?}, summary={summary_rect:?})"
        );
        let rect = driver
            .drawn_background_of_key(("disk", "data1".to_owned()))
            .expect("disk tile drawn in split pane")
            .rect;
        assert!(
            rect.x >= 0.0 && rect.x + rect.width <= split_w + 0.5,
            "split_w={split_w}: device card clipped past split pane border ({rect:?})"
        );
        assert!(
            rect.width >= split_w - 44.0,
            "split_w={split_w}: single-column device card should fill available line width ({rect:?})"
        );
    }

    let wide_devs = devices;
    let wide_driver = meridian_toolkit::testing::Driver::with_size(1040.0, 600.0, |_| {
        StyleProbe::new(meridian_style::Choices::default(), move || {
            build_for(wide_devs.clone(), Some(1040.0))
        })
    });
    let wide_rect = wide_driver
        .drawn_background_of_key(("disk", "data1".to_owned()))
        .expect("disk tile drawn in wide window")
        .rect;
    assert!(
        (wide_rect.width - DEVICE_TILE.0).abs() < 1.0,
        "wide multi-column card must keep fixed {} px width (got {})",
        DEVICE_TILE.0,
        wide_rect.width
    );
}

#[test]
fn split_pane_loading_view_carries_pane_files_focus_key() {
    let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
    pane.loading = true;
    let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
    let thumbnails = crate::thumbnails::ThumbnailStore::default();
    let devices = Rc::new(Vec::new());
    let busy = Rc::new(HashMap::new());
    let mut driver =
        meridian_toolkit::testing::Driver::with_size(480.0, 320.0, |_| InteractionProbe {
            build: move || {
                let marks = FileMarks {
                    cut: &cut,
                    dragging: &dragging,
                    thumbnails: &thumbnails,
                    clock_24h: true,
                };
                let loading = pane_files(
                    WindowId(1),
                    1,
                    true,
                    &pane,
                    Some(240.0),
                    &devices,
                    &busy,
                    marks,
                    PaneChrome::default(),
                );
                meridian_toolkit::column![
                    button("Other").autofocus().on_press(Message::Noop),
                    loading.expand(),
                ]
                .expand()
                .into()
            },
            messages: Vec::new(),
        });
    assert_eq!(driver.focused().as_deref(), Some("Other"));
    driver.sender().focus(pane_focus_key(WindowId(1), 1));
    driver.settle();
    assert_ne!(
        driver.focused().as_deref(),
        Some("Other"),
        "focusing pane_focus_key on a loading split pane must move focus off prior control"
    );
}

#[test]
fn pane_chrome_applies_top_and_bottom_scroll_insets() {
    let mut pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
    pane.view_mode = ViewMode::Grid;
    pane.grid_zoom = 64;
    pane.entries = Rc::new(
        (0..24)
            .map(|i| test_file_entry(&format!("file-{i:02}.txt")))
            .collect(),
    );
    let first_path = pane.entries[0].path.clone();
    let last_path = pane.entries[23].path.clone();
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    let mut sel = Selection::default();
    sel.press(0, ctrl);
    sel.press(23, ctrl);
    pane.selection = Rc::new(sel);
    let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
    let thumbnails = crate::thumbnails::ThumbnailStore::default();
    let devices = Rc::new(Vec::new());
    let busy = Rc::new(HashMap::new());
    let top_clearance =
        meridian_toolkit::toolbar_height(1.5) + crate::ui::toolbar::tabs_strip_clearance();
    let bottom_clearance = meridian_toolkit::Page::action_pill_clearance_for(0.0);
    let viewport_h = 360.0_f32;
    let mut driver = meridian_toolkit::testing::Driver::with_size(480.0, viewport_h, |_| {
        StyleProbe::new(
            meridian_style::Choices {
                corner_scale: 1.5,
                ..meridian_style::Choices::default()
            },
            move || {
                let marks = FileMarks {
                    cut: &cut,
                    dragging: &dragging,
                    thumbnails: &thumbnails,
                    clock_24h: true,
                };
                pane_files(
                    WindowId(1),
                    0,
                    true,
                    &pane,
                    None,
                    &devices,
                    &busy,
                    marks,
                    PaneChrome {
                        top: top_clearance,
                        bottom: bottom_clearance,
                    },
                )
            },
        )
    });

    let spacing = grid_spacing();
    let first_top = driver
        .drawn_background_of_key(&first_path)
        .expect("first tile drawn at top")
        .rect;
    assert!(
        (first_top.y - (top_clearance + spacing)).abs() < 1.5,
        "first tile y={} must start below top_clearance ({top_clearance}) + spacing ({spacing})",
        first_top.y
    );

    // Scrolling to the end keeps the last tile clear above bottom_clearance (action_pill).
    driver.scroll(4000.0);
    let last_rect = driver
        .drawn_background_of_key(&last_path)
        .expect("last tile drawn at bottom")
        .rect;
    assert!(
        last_rect.y + last_rect.height <= viewport_h - bottom_clearance + 1.5,
        "last tile bottom={} must clear bottom_clearance={bottom_clearance} inside viewport_h={viewport_h}",
        last_rect.y + last_rect.height
    );
}

#[test]
fn split_divider_starts_below_toolbar_and_active_indicator_stays_at_bottom() {
    let mut tab = crate::ui::state::TabState::new(Location::Path(PathBuf::from("/tmp")));
    tab.panes
        .push(PaneState::new(Location::Path(PathBuf::from("/tmp"))));
    tab.active_pane = 1;
    tab.split_width = 800.0;
    let win = WindowState::test_window(tab, (800.0, 500.0));
    let (cut, dragging) = (Rc::new(HashSet::new()), Rc::new(HashSet::new()));
    let thumbnails = crate::thumbnails::ThumbnailStore::default();
    let devices = Rc::new(Vec::new());
    let busy = Rc::new(HashMap::new());
    let top_clearance = meridian_toolkit::toolbar_height(1.5);
    let driver = meridian_toolkit::testing::Driver::with_size(800.0, 500.0, |_| {
        StyleProbe::new(meridian_style::Choices::default(), move || {
            let marks = FileMarks {
                cut: &cut,
                dragging: &dragging,
                thumbnails: &thumbnails,
                clock_24h: true,
            };
            split_panes(
                &win,
                &devices,
                &busy,
                marks,
                PaneChrome {
                    top: top_clearance,
                    bottom: 0.0,
                },
            )
        })
    });
    let divider = driver
        .drawn_background_of_key("split-divider-line")
        .expect("split divider line drawn")
        .rect;
    assert!(
        divider.y >= top_clearance - 0.5,
        "split divider y={} must start below toolbar top_clearance={top_clearance}",
        divider.y
    );
    let indicator = driver
        .drawn_background_of_key("active-pane-indicator")
        .expect("active pane indicator drawn")
        .rect;
    assert!(
        indicator.y > 400.0 && indicator.height <= 3.0,
        "active pane indicator must sit cleanly at bottom, not under toolbar: {indicator:?}"
    );
}

#[test]
fn disabled_thumbnails_do_not_draw_cached_store_thumbnails() {
    let entry = test_file_entry("photo.png");
    let thumb_path = PathBuf::from("/tmp/cached-photo-thumb.png");
    let thumbnails = crate::thumbnails::ThumbnailStore::default();
    thumbnails.insert_batch(&[(
        entry.path.clone(),
        crate::thumbnails::mtime_of(&entry),
        thumb_path,
    )]);
    assert!(
        !crate::prefs::thumbnails_for(&Location::Network),
        "test assumes thumbnails are disabled on non-local locations by default"
    );

    let cut = Rc::new(HashSet::new());
    let dragging = Rc::new(HashSet::new());
    let devices = Rc::new(Vec::new());
    let busy = Rc::new(HashMap::new());

    for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
        thumbnails.reset_lookup_count();
        let mut disabled_pane = PaneState::new(Location::Network);
        disabled_pane.view_mode = mode;
        disabled_pane.entries = Rc::new(vec![entry.clone()]);
        let (cut_d, dragging_d, devices_d, busy_d, thumbs_d) = (
            Rc::clone(&cut),
            Rc::clone(&dragging),
            Rc::clone(&devices),
            Rc::clone(&busy),
            thumbnails.clone(),
        );
        let _driver = meridian_toolkit::testing::Driver::with_size(640.0, 400.0, |_| {
            StyleProbe::new(meridian_style::Choices::default(), move || {
                let marks = FileMarks {
                    cut: &cut_d,
                    dragging: &dragging_d,
                    thumbnails: &thumbs_d,
                    clock_24h: true,
                };
                pane_files(
                    WindowId(1),
                    0,
                    true,
                    &disabled_pane,
                    None,
                    &devices_d,
                    &busy_d,
                    marks,
                    PaneChrome::default(),
                )
            })
        });
        assert_eq!(
            thumbnails.lookup_count(),
            0,
            "mode={mode:?}: disabled thumbnails must not look up ThumbnailStore"
        );

        thumbnails.reset_lookup_count();
        let mut enabled_pane = PaneState::new(Location::Path(PathBuf::from("/tmp")));
        enabled_pane.view_mode = mode;
        enabled_pane.entries = Rc::new(vec![entry.clone()]);
        let (cut_e, dragging_e, devices_e, busy_e, thumbs_e) = (
            Rc::clone(&cut),
            Rc::clone(&dragging),
            Rc::clone(&devices),
            Rc::clone(&busy),
            thumbnails.clone(),
        );
        let _driver = meridian_toolkit::testing::Driver::with_size(640.0, 400.0, |_| {
            StyleProbe::new(meridian_style::Choices::default(), move || {
                let marks = FileMarks {
                    cut: &cut_e,
                    dragging: &dragging_e,
                    thumbnails: &thumbs_e,
                    clock_24h: true,
                };
                pane_files(
                    WindowId(1),
                    0,
                    true,
                    &enabled_pane,
                    None,
                    &devices_e,
                    &busy_e,
                    marks,
                    PaneChrome::default(),
                )
            })
        });
        assert!(
            thumbnails.lookup_count() > 0,
            "mode={mode:?}: enabled thumbnails must still look up ThumbnailStore"
        );
    }
}
