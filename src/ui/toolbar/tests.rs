use super::*;
use meridian_toolkit::surface::{Component, Surface, WindowOptions, window};
use meridian_toolkit::testing::Driver;
use meridian_toolkit::{Context, Placed};

#[derive(Clone)]
enum Probe {
    Capsule(Placed),
    Button(Placed),
    Field(Placed),
}

struct ProbeView {
    density: meridian_toolkit::Density,
    active: bool,
    capsule: Option<Placed>,
    button: Option<Placed>,
    field: Option<Placed>,
}

impl Component for ProbeView {
    type Message = Probe;

    fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
        meridian_style::Choices {
            density: self.density,
            ..session
        }
    }

    fn update(&mut self, message: Probe) {
        match message {
            Probe::Capsule(placed) => self.capsule = Some(placed),
            Probe::Button(placed) => self.button = Some(placed),
            Probe::Field(placed) => self.field = Some(placed),
        }
    }

    fn view(&self, _: &Context) -> Vec<Surface<Probe>> {
        let btn = icon_button("document-edit-symbolic", tr!("edit-location"))
            .active(self.active)
            .on_placed(Probe::Button)
            .key("edit-btn");
        let min_capsule = meridian_toolkit::density_metrics().capsule_height;
        let field = pill(
            entry("/tmp").align(Align::Fill, Align::Center),
            Insets {
                left: 12.0,
                ..Insets::all(3.0)
            },
        )
        .min_width(240.0_f32.max(min_capsule))
        .on_placed(Probe::Field);
        let content = row![
            field,
            capsule([btn]).on_placed(Probe::Capsule).key("edit-cap")
        ]
        .spacing(8.0)
        .align(Align::Center, Align::Center);
        vec![window(
            "probe",
            WindowOptions::new().size(480, 120),
            content,
        )]
    }
}

fn assert_capsule_alignment(
    density: meridian_toolkit::Density,
    active: bool,
    driver: &Driver<ProbeView>,
) {
    let metrics = density.metrics();
    driver.with(|state| {
        let cap = state.capsule.expect("capsule placed");
        let btn = state.button.expect("button placed");
        let field = state.field.expect("field placed");

        assert!(
            (cap.width - metrics.capsule_height).abs() < 0.01
                && (cap.height - metrics.capsule_height).abs() < 0.01,
            "{density:?}: cap={cap:?}"
        );
        assert!(
            (btn.width - metrics.small_button).abs() < 0.01
                && (btn.height - metrics.small_button).abs() < 0.01,
            "{density:?}: btn={btn:?}"
        );
        let dx = (btn.x + btn.width / 2.0) - (cap.x + cap.width / 2.0);
        let dy = (btn.y + btn.height / 2.0) - (cap.y + cap.height / 2.0);
        assert!(
            dx.abs() < 0.01 && dy.abs() < 0.01,
            "{density:?} active={active}: button not centered in capsule (dx={dx}, dy={dy})"
        );
        assert!(
            (field.height - metrics.capsule_height).abs() < 0.01
                && ((field.y + field.height / 2.0) - (cap.y + cap.height / 2.0)).abs() < 0.01,
            "{density:?}: location pill must match capsule height and vertical center: {field:?}"
        );
    });
    if active {
        let cap_bg = driver
            .drawn_background_of_key("edit-cap")
            .expect("capsule drawn");
        let btn_bg = driver
            .drawn_background_of_key("edit-btn")
            .expect("active button drawn");
        assert!(
            btn_bg.radii[0] > 0.0 && btn_bg.radii[0] < cap_bg.radii[0],
            "{density:?}: inner button radius {} must stay concentric inside capsule radius {}",
            btn_bg.radii[0],
            cap_bg.radii[0]
        );
    }
}

#[test]
fn capsule_edit_button_and_location_pill_center_symmetrically() {
    for density in meridian_toolkit::Density::ALL {
        for active in [false, true] {
            let driver = Driver::new(move |_| ProbeView {
                density,
                active,
                capsule: None,
                button: None,
                field: None,
            });
            assert_capsule_alignment(density, active, &driver);
        }
    }
}

struct ToolbarApp {
    density: meridian_toolkit::Density,
    search_open: bool,
    location_editing: bool,
}

impl meridian_toolkit::App for ToolbarApp {
    type Message = Message;

    fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
        meridian_style::Choices {
            density: self.density,
            ..session
        }
    }

    fn update(&mut self, _message: Message) {}

    fn body(&self, _: &Context) -> meridian_toolkit::Body<Message> {
        use crate::ui::state::TabState;
        let mut tab = TabState::new(Location::Path(std::path::PathBuf::from("/tmp")));
        tab.pane_mut().search_open = self.search_open;
        tab.pane_mut().location_editing = self.location_editing;
        let win = WindowState::test_window(tab, (800.0, 200.0));
        let jobs = JobManager::new();
        let page = decorate(Page::new(meridian_toolkit::empty()), &win, &jobs, false);
        meridian_toolkit::Body::page(page)
    }
}

#[test]
fn toolbar_search_pill_and_edit_capsule_follow_density_tiers() {
    for density in meridian_toolkit::Density::ALL {
        let metrics = density.metrics();
        let search_driver =
            meridian_toolkit::testing::AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
                density,
                search_open: true,
                location_editing: false,
            });
        let search_rect = search_driver
            .drawn_background_of_key(search_bar_key(WindowId(1)))
            .expect("search pill background drawn");
        assert!(
            (search_rect.rect.height - metrics.capsule_height).abs() < 0.5,
            "{density:?}: search pill height {} != capsule_height {}",
            search_rect.rect.height,
            metrics.capsule_height
        );

        let edit_driver =
            meridian_toolkit::testing::AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
                density,
                search_open: false,
                location_editing: true,
            });
        let cap_rect = edit_driver.drawn_backgrounds().into_iter().find(|r| {
            (r.rect.width - metrics.small_button).abs() < 0.5
                && (r.rect.height - metrics.small_button).abs() < 0.5
        });
        assert!(
            cap_rect.is_some(),
            "{density:?}: expected active edit button sized to small_button ({})",
            metrics.small_button
        );
    }
}

#[test]
fn toolbar_toggle_buttons_report_active_state() {
    use meridian_toolkit::{CheckState, Density, testing::AppDriver};

    let browse = AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
        density: Density::Default,
        search_open: false,
        location_editing: false,
    });
    assert_eq!(
        browse.check_state(&tr!("edit-location")),
        Some(CheckState::Unchecked)
    );
    assert_eq!(
        browse.check_state(&tr!("search")),
        Some(CheckState::Unchecked)
    );

    let editing = AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
        density: Density::Default,
        search_open: false,
        location_editing: true,
    });
    assert_eq!(
        editing.check_state(&tr!("edit-location")),
        Some(CheckState::Checked)
    );
    assert_eq!(
        editing.check_state(&tr!("search")),
        Some(CheckState::Unchecked)
    );

    let searching = AppDriver::with_size(800.0, 200.0, |_| ToolbarApp {
        density: Density::Default,
        search_open: true,
        location_editing: false,
    });
    assert_eq!(
        searching.check_state(&tr!("search")),
        Some(CheckState::Checked)
    );
}

#[test]
fn search_pill_clear_button_uses_clear_accessible_name() {
    use meridian_toolkit::surface::{Component, Surface, WindowOptions, window};
    use meridian_toolkit::testing::Driver;

    struct SearchPillProbe;

    impl Component for SearchPillProbe {
        type Message = Message;

        fn update(&mut self, _: Message) {}

        fn view(&self, _: &meridian_toolkit::Context) -> Vec<Surface<Message>> {
            let pill_view = search_pill(
                "report",
                tr!("search-files"),
                |_| Message::Noop,
                Message::Noop,
                Message::Noop,
                "probe-search",
            );
            vec![window("probe", WindowOptions::new(), pill_view)]
        }
    }

    let driver = Driver::with_size(480.0, 120.0, |_| SearchPillProbe);
    assert!(
        driver.shows(&tr!("clear")),
        "search clear button must expose Clear accessible name"
    );
    assert!(
        !driver.shows(&tr!("cancel")),
        "search clear button must not expose Cancel"
    );
}

struct NarrowToolbarApp {
    density: meridian_toolkit::Density,
    search_open: bool,
    location_editing: bool,
    search_text: String,
    location_text: String,
}

impl meridian_toolkit::App for NarrowToolbarApp {
    type Message = Message;

    fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
        meridian_style::Choices {
            density: self.density,
            ..session
        }
    }

    fn update(&mut self, message: Message) {
        match message {
            Message::SearchInput(_, text) => self.search_text = text,
            Message::EditLocationInput(_, text) => self.location_text = text,
            _ => {}
        }
    }

    fn body(&self, _: &Context) -> meridian_toolkit::Body<Message> {
        use crate::ui::state::TabState;
        let mut tab = TabState::new(Location::Path(std::path::PathBuf::from("/tmp")));
        tab.pane_mut().search_open = self.search_open;
        tab.pane_mut().search.text = self.search_text.clone();
        tab.pane_mut().location_editing = self.location_editing;
        tab.pane_mut().location_input = self.location_text.clone();
        let mut win = WindowState::test_window(tab, (360.0, 520.0));
        win.narrow = true;
        let jobs = JobManager::new();
        let page = decorate(Page::new(meridian_toolkit::empty()), &win, &jobs, true);
        meridian_toolkit::Body::sidebar(meridian_toolkit::empty(), page)
    }
}

fn assert_narrow_toolbar_field(
    density: meridian_toolkit::Density,
    search_open: bool,
    key: impl std::hash::Hash + Copy,
    min_width: f32,
    typed: &str,
) {
    let metrics = density.metrics();
    let mut driver =
        meridian_toolkit::testing::AppDriver::with_size(360.0, 520.0, move |_| NarrowToolbarApp {
            density,
            search_open,
            location_editing: !search_open,
            search_text: String::new(),
            location_text: if search_open {
                String::new()
            } else {
                "/tmp".into()
            },
        });
    let pill = driver
        .drawn_background_of_key(key)
        .unwrap_or_else(|| panic!("{density:?}: toolbar field pill missing at 360x520"))
        .rect;
    assert!(
        pill.width >= min_width,
        "{density:?}: toolbar field pill too narrow at 360x520: {pill:?}"
    );
    assert!(
        (pill.height - metrics.capsule_height).abs() < 0.5,
        "{density:?}: pill height {} != capsule_height {}",
        pill.height,
        metrics.capsule_height
    );
    assert!(
        pill.x >= 0.0 && pill.x + pill.width <= 360.5,
        "{density:?}: toolbar field pill out of bounds at 360x520: {pill:?}"
    );
    driver.type_into_key(key, typed);
    let actual = driver.with(|app| {
        if search_open {
            app.search_text.clone()
        } else {
            app.location_text.clone()
        }
    });
    assert_eq!(actual, typed, "{density:?}: narrow field must accept input");
}

#[test]
fn narrow_toolbar_search_pill_stays_visible_and_accepts_input_across_densities() {
    for density in meridian_toolkit::Density::ALL {
        assert_narrow_toolbar_field(density, true, search_bar_key(WindowId(1)), 100.0, "report");
    }
}

#[test]
fn narrow_toolbar_location_bar_stays_visible_and_accepts_input_across_densities() {
    for density in meridian_toolkit::Density::ALL {
        assert_narrow_toolbar_field(density, false, location_bar_key(WindowId(1)), 75.0, "/var");
    }
}
