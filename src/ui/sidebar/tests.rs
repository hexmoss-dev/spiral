use super::*;
use crate::disks::DeviceGroup;
use crate::ui::state::TabState;
use crate::ui::views::tests::{StyleMsg, StyleProbe};
use meridian_toolkit::Density;
use meridian_toolkit::testing::Driver;
use std::path::PathBuf;

fn sample_device() -> DiskDevice {
    DiskDevice {
        id: "usb-1".into(),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: "Backup".into(),
        mount_point: Some(PathBuf::from("/run/media/backup")),
        device_path: None,
        fs_type: "ext4".into(),
        icon_name: "drive-removable-media-symbolic".into(),
        group: DeviceGroup::Removable,
        is_system: false,
        is_mounted: true,
        is_encrypted: false,
        can_eject: false,
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: Some(500_000),
        total_bytes: Some(1_000_000),
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    }
}

#[test]
fn sidebar_custom_rows_follow_density_tiers_and_invalidate_memo() {
    let win = WindowState::test_window(
        TabState::new(Location::Path(PathBuf::from("/run/media/backup"))),
        (260.0, 500.0),
    );
    let devices = Rc::new(vec![sample_device()]);
    let busy = Rc::new(HashMap::new());
    let jobs = JobManager::new();
    let initial = meridian_style::Choices {
        density: Density::Compact,
        ..meridian_style::Choices::default()
    };
    let mut driver = Driver::with_size(260.0, 500.0, |_| {
        StyleProbe::new(initial, move || {
            build(&win, &devices, &busy, &jobs, false, None)
        })
    });

    for density in Density::ALL {
        driver.send(StyleMsg::SetChoices(meridian_style::Choices {
            density,
            ..meridian_style::Choices::default()
        }));
        let rect = driver
            .drawn_background_of_key(("dev", "usb-1".to_owned()))
            .expect("selected device row background drawn");
        let expected = density.metrics().sidebar_row;
        assert!(
            (rect.rect.height - expected).abs() < 0.5,
            "{density:?}: device sidebar row height {} != expected {expected}",
            rect.rect.height
        );
    }
}

#[test]
fn duplicate_device_ids_emit_no_duplicate_sibling_key_warnings() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing::field::{Field, Visit};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::{Context, SubscriberExt};

    struct DupCounter(Arc<AtomicUsize>);
    struct MsgCheck<'a>(&'a AtomicUsize);
    impl Visit for MsgCheck<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" && format!("{value:?}").contains("duplicate sibling key") {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    impl<S: tracing::Subscriber> Layer<S> for DupCounter {
        fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
            event.record(&mut MsgCheck(&self.0));
        }
    }

    let count = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(DupCounter(Arc::clone(&count)));
    let _guard = tracing::subscriber::set_default(subscriber);

    let win = WindowState::test_window(
        TabState::new(Location::Path(PathBuf::from("/tmp"))),
        (260.0, 500.0),
    );
    let mut first = sample_device();
    first.id = "device:/dev/mapper/cryptroot".into();
    first.name = "TEMP".into();
    first.mount_point = Some(PathBuf::from("/home/ada/TEMP"));
    let mut second = first.clone();
    second.name = "Pictures".into();
    second.mount_point = Some(PathBuf::from("/home/ada/Pictures"));

    let devices = Rc::new(vec![first, second]);
    let busy = Rc::new(HashMap::new());
    let jobs = JobManager::new();
    let _driver = Driver::with_size(260.0, 500.0, |_| {
        StyleProbe::new(meridian_style::Choices::default(), move || {
            build(&win, &devices, &busy, &jobs, false, None)
        })
    });
    assert_eq!(
        count.load(Ordering::Relaxed),
        0,
        "sidebar devices with duplicate dev.id must not emit duplicate sibling key warnings"
    );
}

#[test]
fn sidebar_build_exposes_direct_scroll_alignment_matching_bare_sidebar() {
    use meridian_toolkit::testing::AppDriver;
    use meridian_toolkit::{App, Body, Context, Page, Placed};
    use std::cell::Cell;

    struct SidebarProbe {
        bare: bool,
        placed: Rc<Cell<Option<Placed>>>,
    }

    impl App for SidebarProbe {
        type Message = Message;

        fn update(&mut self, _message: Message) {}

        fn body(&self, _: &Context) -> Body<Message> {
            let win = WindowState::test_window(
                TabState::new(Location::Path(meridian_dirs::home())),
                (900.0, 260.0),
            );
            let devices = Rc::new(vec![sample_device()]);
            let busy = Rc::new(HashMap::new());
            let jobs = JobManager::new();
            let placed = Rc::clone(&self.placed);
            let side: View<Message> = if self.bare {
                sidebar(vec![(
                    sidebar_title(tr!("places")),
                    vec![sidebar_item(
                        "user-home-symbolic",
                        tr!("home"),
                        true,
                        Message::Noop,
                    )],
                )])
                .expand()
                .into()
            } else {
                build(&win, &devices, &busy, &jobs, false, None)
            };
            Body::sidebar(
                side.on_placed(move |at| {
                    placed.set(Some(at));
                    Message::Noop
                }),
                Page::new(empty()),
            )
        }
    }

    let bare_placed = Rc::new(Cell::new(None));
    let bare_slot = Rc::clone(&bare_placed);
    let _bare = AppDriver::with_size(900.0, 260.0, move |_| SidebarProbe {
        bare: true,
        placed: bare_slot,
    });

    let spiral_placed = Rc::new(Cell::new(None));
    let spiral_slot = Rc::clone(&spiral_placed);
    let mut spiral_driver = AppDriver::with_size(900.0, 260.0, move |_| SidebarProbe {
        bare: false,
        placed: spiral_slot,
    });

    let bare_at = bare_placed.get().expect("bare sidebar placed");
    let spiral_at = spiral_placed.get().expect("spiral sidebar placed");
    assert!(
        (spiral_at.y - bare_at.y).abs() < 0.5,
        "sidebar::build y={} must match bare sidebar Scroll y={} so AppWindow pads inside the scroll instead of clipping at the top",
        spiral_at.y,
        bare_at.y
    );

    let home_key = Location::Path(meridian_dirs::home()).to_uri();
    let before = spiral_driver
        .drawn_background_of_key(&home_key)
        .expect("selected Home row drawn")
        .rect;
    spiral_driver.scroll_in(&tr!("home"), 60.0);
    let after = spiral_driver
        .drawn_background_of_key(&home_key)
        .expect("scrolled Home row remains rendered into top padding band")
        .rect;
    assert!(
        after.y < before.y - 20.0,
        "scrolling sidebar must move Home row upward (before={}, after={})",
        before.y,
        after.y
    );
}

#[test]
fn sidebar_key_invalidates_on_bookmark_and_location_changes_only() {
    let win_a = WindowState::test_window(
        TabState::new(Location::Path(PathBuf::from("/tmp/a"))),
        (260.0, 500.0),
    );
    let win_b = WindowState::test_window(
        TabState::new(Location::Path(PathBuf::from("/tmp/b"))),
        (260.0, 500.0),
    );
    let devices = Rc::new(vec![sample_device()]);
    let busy = Rc::new(HashMap::new());
    let make_key = |win: &WindowState| SidebarKey {
        win_id: win.id,
        active_pane: win.tab().active_pane,
        active_loc: win.pane().location.clone(),
        show_hidden: win.sidebar_show_hidden,
        trash_full: false,
        devices: Rc::clone(&devices),
        busy_devices: Rc::clone(&busy),
        drag: None,
        prefs_gen: crate::prefs::generation(),
        bookmarks_gen: bookmarks::generation(),
        user_dirs_gen: crate::entry::user_dirs_generation(),
        density: Density::Default,
    };
    let k1 = make_key(&win_a);
    let k2 = make_key(&win_a);
    assert!(k1 == k2, "identical sidebar inputs must hit memo");
    assert!(
        k1 != make_key(&win_b),
        "location change must invalidate memo"
    );

    let loc = Location::Path(PathBuf::from("/tmp/memo-bookmark-test"));
    bookmarks::add(&loc);
    assert!(
        k1 != make_key(&win_a),
        "bookmark mutation must bump generation and invalidate sidebar memo"
    );
    bookmarks::remove(&loc);
}
