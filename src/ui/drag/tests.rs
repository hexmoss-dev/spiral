use std::path::PathBuf;

use meridian_toolkit::testing::AppDriver;
use meridian_toolkit::{App, Body, Context, Modifiers, Page};

use super::*;

fn sample_entry(name: &str) -> FileEntry {
    FileEntry {
        path: PathBuf::from(format!("/tmp/{name}")),
        name: name.to_owned(),
        display_name: name.to_owned(),
        is_dir: false,
        is_symlink: false,
        is_broken_symlink: false,
        is_hidden: false,
        is_executable: false,
        is_locked: false,
        size: 1024,
        modified: None,
        accessed: None,
        created: None,
        mime_type: "text/plain".to_owned(),
        icon_name: "text-x-generic".to_owned(),
        is_launcher_icon: false,
        is_type2_appimage: false,
        mode: 0o644,
        uid: 1000,
        gid: 1000,
        symlink_target: None,
        tags: Vec::new(),
        is_starred: false,
        item_count: None,
        thumbnail: None,
        trash_original: None,
        trash_deleted: None,
        trash_info: None,
        target_uri: None,
        protocol_tag: None,
    }
}

struct PreviewHarness {
    view: Box<dyn Fn() -> View<Message>>,
}

impl App for PreviewHarness {
    type Message = Message;

    fn update(&mut self, _message: Message) {}

    fn body(&self, _cx: &Context) -> Body<Message> {
        Body::page(Page::new((self.view)()))
    }
}

#[test]
fn clamp_gather_offset_preserves_angle_and_bounds_magnitude() {
    assert_eq!(clamp_gather_offset((90.0, -40.0), 220.0), (90.0, -40.0));

    let (cx, cy) = clamp_gather_offset((600.0, 800.0), MAX_GATHER_DISTANCE);
    let dist = cx.hypot(cy);
    assert!((dist - MAX_GATHER_DISTANCE).abs() < 1e-3);
    let original_angle = 800.0_f32.atan2(600.0);
    let clamped_angle = cy.atan2(cx);
    assert!((original_angle - clamped_angle).abs() < 1e-5);

    assert_eq!(clamp_gather_offset((f32::NAN, 10.0), 220.0), (0.0, 0.0));
    assert_eq!(
        clamp_gather_offset((f32::INFINITY, 10.0), 220.0),
        (0.0, 0.0)
    );
}

#[test]
fn prepare_fellows_sorts_by_distance_caps_at_three_backing_cards_and_clamps() {
    let fellows: Vec<PileFellow> = [
        (1, (500.0, 0.0)),
        (2, (30.0, 40.0)),
        (3, (0.0, -300.0)),
        (4, (-100.0, 0.0)),
        (5, (0.0, 180.0)),
    ]
    .into_iter()
    .map(|(key, offset)| PileFellow {
        icon: empty(),
        offset,
        key,
    })
    .collect();

    let prepared = prepare_fellows(fellows);
    let keys: Vec<usize> = prepared.iter().map(|f| f.key).collect();
    assert_eq!(keys, [2, 4, 5], "nearest 3 backing cards (4 total)");
    assert_eq!(prepared[0].offset, (30.0, 40.0));
    assert_eq!(prepared[1].offset, (-100.0, 0.0));
    assert_eq!(prepared[2].offset, (0.0, 180.0));

    let far = prepare_fellows(vec![PileFellow {
        icon: empty(),
        offset: (0.0, -900.0),
        key: 9,
    }]);
    assert_eq!(far[0].offset, (0.0, -MAX_GATHER_DISTANCE));
}

#[test]
fn pile_layout_shrinks_on_settle_while_keeping_screen_anchor_exact() {
    let fellows = vec![
        PileFellow {
            icon: empty(),
            offset: (-150.4, -80.6),
            key: 1,
        },
        PileFellow {
            icon: empty(),
            offset: (110.2, 60.3),
            key: 2,
        },
    ];
    for by_touch in [false, true] {
        let gathering = pile_layout(&fellows, false, by_touch);
        let settled = pile_layout(&fellows, true, by_touch);

        assert!(gathering.size.0 > settled.size.0);
        assert!(gathering.size.1 > settled.size.1);
        assert_eq!(
            settled.size,
            (CARD_SIDE + 2.0 * PILE_ROOM, CARD_SIDE + 2.0 * PILE_ROOM)
        );
        if by_touch {
            assert_eq!(
                settled.hotspot,
                (
                    settled.origin.0 + CARD_SIDE / 2.0,
                    settled.origin.1 + CARD_SIDE + TOUCH_DRAG_CLEARANCE,
                )
            );
        } else {
            assert_eq!(
                settled.hotspot,
                (
                    settled.origin.0 + CARD_SIDE / 2.0,
                    settled.origin.1 + CARD_SIDE / 2.0,
                )
            );
        }
        // Screen anchor of lead card's top-left relative to pointer is (origin - hotspot).
        let anchor_before = (
            gathering.origin.0 - gathering.hotspot.0,
            gathering.origin.1 - gathering.hotspot.1,
        );
        let anchor_after = (
            settled.origin.0 - settled.hotspot.0,
            settled.origin.1 - settled.hotspot.1,
        );
        assert_eq!(anchor_before, anchor_after);
        assert_eq!(gathering.hotspot.0.fract(), 0.0);
        assert_eq!(gathering.hotspot.1.fract(), 0.0);
        assert_eq!(settled.hotspot.0.fract(), 0.0);
        assert_eq!(settled.hotspot.1.fract(), 0.0);
    }
}

#[test]
fn hover_tightens_backing_poses_and_scales_stack() {
    assert_eq!(hover_scale(false), 1.0);
    assert!(hover_scale(true) < 1.0);

    for i in 0..MAX_BACKING {
        let (rx, ry, rt) = backing_pose(i, false);
        let (tx, ty, tt) = backing_pose(i, true);
        assert!(tx.abs() < rx.abs());
        assert!(ty.abs() < ry.abs());
        assert!(tt.abs() < rt.abs());
    }
}

#[test]
fn row_and_grid_fellows_use_preview_positions_and_supplement_offscreen_selection() {
    let entries: Vec<FileEntry> = (0..6).map(|i| sample_entry(&format!("f{i}.txt"))).collect();
    let mut selection = Selection::default();
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    for i in [0, 2, 4, 5] {
        selection.press(i, ctrl);
    }
    let realized = [Fellow {
        cell: 2,
        x: 0.0,
        y: 68.0,
    }];

    let thumbs = crate::thumbnails::ThumbnailStore::default();
    let rows = selection_fellows(&entries, 0, &selection, &thumbs, &realized, true);
    assert_eq!(rows.len(), MAX_BACKING);
    assert_eq!(rows[0].key, 2);
    assert_eq!(rows[0].offset, (0.0, 68.0));
    assert_eq!(rows[1].offset.0, 0.0, "list fallback gathers vertically");
    assert!(rows[1].offset.1 > 0.0);

    let grid = selection_fellows(&entries, 0, &selection, &thumbs, &realized, false);
    assert_eq!(grid.len(), MAX_BACKING);
    assert_eq!(grid[0].key, 2);
    assert!(grid[1].offset.0 > 0.0 && grid[1].offset.1 > 0.0);
}

#[test]
fn drag_preview_renders_count_and_action_badges_matching_preview_state() {
    let entries = vec![sample_entry("a.txt"), sample_entry("b.txt")];
    let mut selection = Selection::default();
    let ctrl = Modifiers {
        control: true,
        ..Modifiers::default()
    };
    selection.press(0, ctrl);
    selection.press(1, ctrl);

    let entries_single = entries.clone();
    let single_driver = AppDriver::new(move |_| PreviewHarness {
        view: Box::new(move || {
            build_pile_for(
                file_icon(&entries_single[0], None, CARD_ICON_SIDE, CARD_ICON_RADIUS),
                Vec::new(),
                DragState::default(),
                1,
            )
        }),
    });
    assert!(
        !single_driver.shows("1"),
        "single-file card omits count badge"
    );
    assert!(!single_driver.shows("+"));
    assert!(!single_driver.shows("?"));

    let entries_copy = entries.clone();
    let sel_copy = selection.clone();
    let copy_driver = AppDriver::new(move |_| PreviewHarness {
        view: Box::new(move || {
            let thumbs = crate::thumbnails::ThumbnailStore::default();
            let fellows = selection_fellows(
                &entries_copy,
                0,
                &sel_copy,
                &thumbs,
                &[Fellow {
                    cell: 1,
                    x: 0.0,
                    y: 40.0,
                }],
                true,
            );
            build_pile_for(
                file_icon(&entries_copy[0], None, CARD_ICON_SIDE, CARD_ICON_RADIUS),
                fellows,
                DragState {
                    taken: true,
                    action: Some(DropAction::Copy),
                    settled: false,
                    by_touch: false,
                },
                5,
            )
        }),
    });
    assert!(copy_driver.shows("5"), "multi-item card shows count pill");
    assert!(copy_driver.shows("+"), "Copy action shows + badge");
    assert!(!copy_driver.shows("?"));

    let ask_driver = AppDriver::new(move |_| PreviewHarness {
        view: Box::new(move || {
            let thumbs = crate::thumbnails::ThumbnailStore::default();
            let fellows = selection_fellows(&entries, 0, &selection, &thumbs, &[], true);
            build_pile_for(
                file_icon(&entries[0], None, CARD_ICON_SIDE, CARD_ICON_RADIUS),
                fellows,
                DragState {
                    taken: true,
                    action: Some(DropAction::Ask),
                    settled: true,
                    by_touch: false,
                },
                2,
            )
        }),
    });
    assert!(ask_driver.shows("2"));
    assert!(ask_driver.shows("?"), "Ask action shows ? badge");
    assert!(!ask_driver.shows("+"));
}

#[test]
fn selection_fellows_picks_top_three_before_building_icons() {
    let entries: Vec<FileEntry> = (0..40)
        .map(|i| sample_entry(&format!("file_{i:02}.txt")))
        .collect();
    let mut selection = Selection::default();
    selection.all(entries.len());

    // Realized fellows arranged from farthest to nearest so sorting matters.
    let realized: Vec<Fellow> = (1..40)
        .map(|i| Fellow {
            cell: i,
            x: (40 - i) as f32 * 10.0,
            y: 0.0,
        })
        .collect();

    let mut built = 0_usize;
    let fellows = selection_fellows_with(&entries, 0, &selection, &realized, false, |_| {
        built += 1;
        empty()
    });
    assert_eq!(built, MAX_BACKING);
    let keys: Vec<usize> = fellows.iter().map(|f| f.key).collect();
    assert_eq!(keys, vec![39, 38, 37]);
}

fn rgb_close(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 1e-3 && (a[1] - b[1]).abs() < 1e-3 && (a[2] - b[2]).abs() < 1e-3
}

fn pile_backgrounds(
    choices: meridian_style::Choices,
    has_backing: bool,
    gathered: usize,
) -> Vec<meridian_canvas::Rectangle> {
    let driver = meridian_toolkit::testing::Driver::with_size(240.0, 240.0, |_| {
        crate::ui::views::tests::StyleProbe::new(choices, move || {
            let fellows = if has_backing {
                vec![PileFellow {
                    icon: empty(),
                    offset: (24.0, 24.0),
                    key: 1,
                }]
            } else {
                Vec::new()
            };
            build_pile_for(
                empty(),
                fellows,
                DragState {
                    taken: false,
                    action: Some(DropAction::Copy),
                    settled: true,
                    by_touch: false,
                },
                gathered,
            )
        })
    });
    driver.drawn_backgrounds()
}

#[test]
fn drag_badges_use_squircle_radii_across_corner_tiers() {
    let (mut count_radii, mut action_radii) = (Vec::new(), Vec::new());

    for corner_scale in [1.0_f32, 1.5_f32] {
        let choices = meridian_style::Choices {
            corner_scale,
            simple_corners: false,
            ..meridian_style::Choices::default()
        };
        let style = meridian_style::Style::new(choices);
        let bgs = pile_backgrounds(choices, false, 5);
        let count_rect = bgs
            .iter()
            .find(|r| rgb_close(r.color, style.accent.background))
            .expect("count pill background drawn");
        let action_rect = bgs
            .iter()
            .find(|r| rgb_close(r.color, style.success.background))
            .expect("action badge background drawn");

        for (name, rect, out) in [
            ("count_pill", count_rect, &mut count_radii),
            ("action_badge", action_rect, &mut action_radii),
        ] {
            out.push(crate::ui::views::tests::assert_squircle_radius(
                name,
                corner_scale,
                rect,
            ));
        }
    }

    assert!(count_radii[1] > count_radii[0]);
    assert!(action_radii[1] > action_radii[0]);
}

#[test]
fn drag_cards_and_badge_borders_use_translucent_card_fill() {
    let choices = meridian_style::Choices::default();
    let style = meridian_style::Style::new(choices);
    let bgs = pile_backgrounds(choices, true, 3);
    let cards: Vec<_> = bgs
        .iter()
        .filter(|r| {
            (r.rect.width - CARD_SIDE).abs() < 0.5 && (r.rect.height - CARD_SIDE).abs() < 0.5
        })
        .collect();
    assert_eq!(cards.len(), 2, "expected 1 backing card + 1 lead card");
    let (backing, lead) = (cards[0], cards[1]);
    assert!(backing.color[3] > 0.0 && backing.color[3] < 1.0);
    assert!(lead.color[3] > 0.0 && lead.color[3] < 1.0);
    assert!(backing.color[3] < lead.color[3]);

    for color in [style.accent.background, style.success.background] {
        let badge = bgs
            .iter()
            .find(|r| rgb_close(r.color, color))
            .expect("badge drawn");
        let border = badge.border.expect("badge must have a separating border");
        assert!((border.color[3] - lead.color[3]).abs() < 1e-3);
    }
}
