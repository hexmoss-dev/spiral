//! Stacked thumbnail drag-and-drop card previews and gather-to-stack layout.

use std::collections::HashSet;

use meridian_canvas::{Point, Rect};
use meridian_toolkit::{
    Align, BoxShadow, DragPreview, DropAction, Fellow, Font, Insets, Paint, Selection, Spring,
    View, Widget, WidgetInput, WidgetLayout, WidgetLook, WidgetMotion, empty, label, overlay,
    paint,
};

use crate::entry::FileEntry;
use crate::ui::state::Message;
use crate::ui::views::file_icon;

/// Uniform compact size of each dragged thumbnail card across all views.
pub(crate) const CARD_SIDE: f32 = 80.0;
const CARD_PADDING: f32 = 6.0;
/// Thumbnail or icon size drawn inside a dragged card.
pub(crate) const CARD_ICON_SIDE: f32 = CARD_SIDE - 2.0 * CARD_PADDING;
/// Corner radius of thumbnails inside a dragged card.
pub(crate) const CARD_ICON_RADIUS: f32 = 7.0;
const CARD_RADIUS: f32 = 12.0;

/// Maximum number of backing cards stacked beneath the lead card (4 cards total).
pub(crate) const MAX_BACKING: usize = 3;
/// Maximum initial gather distance from the lead item so large displays stay bounded.
pub(crate) const MAX_GATHER_DISTANCE: f32 = 220.0;
/// Margin around the card bounds for tilted corners, shadows, and corner badges.
const PILE_ROOM: f32 = 28.0;
/// Clearance above a fingertip for touch-initiated drags.
const TOUCH_DRAG_CLEARANCE: f32 = 24.0;
/// Subtle scale applied while hovering an accepting drop target.
const HOVER_SCALE: f32 = 0.94;
/// Tightening factor applied to backing-card spread and tilt while hovering a target.
const HOVER_TIGHTEN: f32 = 0.65;

const COUNT_PILL_SIDE: f32 = 22.0;
const COUNT_OVERHANG_X: f32 = 10.0;
const COUNT_OVERHANG_Y: f32 = 8.0;
const ACTION_BADGE_SIDE: f32 = 20.0;
const ACTION_INSET: f32 = 12.0;
const LEAD_CARD_ALPHA: f32 = 0.72;
const BACKING_CARD_ALPHA: f32 = 0.58;
const BADGE_BORDER_WIDTH: f32 = 1.5;

/// Resting `(x, y, turn_deg)` offsets for backing cards beneath the lead card.
const BACKING_POSES: [(f32, f32, f32); MAX_BACKING] =
    [(-7.0, 4.0, -5.5), (7.0, -3.0, 4.5), (-3.0, -6.0, -2.5)];

const LEAD_SHADOW: BoxShadow = BoxShadow {
    offset: Point { x: 0.0, y: 4.0 },
    blur: 12.0,
    spread: 0.0,
    color: [0.0, 0.0, 0.0, 0.22],
    inset: false,
};

const BACKING_SHADOW: BoxShadow = BoxShadow {
    offset: Point { x: 0.0, y: 2.0 },
    blur: 8.0,
    spread: 0.0,
    color: [0.0, 0.0, 0.0, 0.14],
    inset: false,
};

const BADGE_SHADOW: BoxShadow = BoxShadow {
    offset: Point { x: 0.0, y: 2.0 },
    blur: 6.0,
    spread: 0.0,
    color: [0.0, 0.0, 0.0, 0.22],
    inset: false,
};

/// One selected item gathered under the lead card of a drag pile.
pub(crate) struct PileFellow {
    pub(crate) icon: View<Message>,
    pub(crate) offset: (f32, f32),
    pub(crate) key: usize,
}

/// Measured canvas origin, total surface size, and pointer/touch hotspot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PileLayout {
    pub(crate) origin: (f32, f32),
    pub(crate) size: (f32, f32),
    pub(crate) hotspot: (f32, f32),
}

/// Clamps `(dx, dy)` radially to `max_distance` while preserving direction.
pub(crate) fn clamp_gather_offset((dx, dy): (f32, f32), max_distance: f32) -> (f32, f32) {
    if !dx.is_finite() || !dy.is_finite() || max_distance <= 0.0 {
        return (0.0, 0.0);
    }
    let dist = dx.hypot(dy);
    if dist <= max_distance || dist <= f32::EPSILON {
        (dx, dy)
    } else {
        let scale = max_distance / dist;
        (dx * scale, dy * scale)
    }
}

/// Selects up to `MAX_BACKING` nearest candidate `(key, offset)` pairs by
/// Euclidean distance before constructing any icon widgets.
pub(crate) fn pick_nearest_candidates<T>(
    mut candidates: Vec<(T, (f32, f32))>,
) -> Vec<(T, (f32, f32))> {
    candidates.sort_by(|(_, a), (_, b)| a.0.hypot(a.1).total_cmp(&b.0.hypot(b.1)));
    candidates.truncate(MAX_BACKING);
    candidates
}

/// Keeps the nearest `MAX_BACKING` fellows and radially clamps their starting offsets.
pub(crate) fn prepare_fellows(mut fellows: Vec<PileFellow>) -> Vec<PileFellow> {
    fellows.sort_by(|a, b| {
        a.offset
            .0
            .hypot(a.offset.1)
            .total_cmp(&b.offset.0.hypot(b.offset.1))
    });
    fellows.truncate(MAX_BACKING);
    for fellow in &mut fellows {
        fellow.offset = clamp_gather_offset(fellow.offset, MAX_GATHER_DISTANCE);
    }
    fellows
}

/// Computes integer-aligned canvas bounds and hotspot so shrinking on settle
/// keeps the lead card anchored at the same screen pixel.
pub(crate) fn pile_layout(fellows: &[PileFellow], settled: bool, by_touch: bool) -> PileLayout {
    let mut bounds = Rect {
        x: 0.0,
        y: 0.0,
        width: CARD_SIDE,
        height: CARD_SIDE,
    };
    if !settled {
        let (mut left, mut top, mut right, mut bottom) = (0.0_f32, 0.0_f32, CARD_SIDE, CARD_SIDE);
        for fellow in fellows {
            left = left.min(fellow.offset.0);
            top = top.min(fellow.offset.1);
            right = right.max(fellow.offset.0 + CARD_SIDE);
            bottom = bottom.max(fellow.offset.1 + CARD_SIDE);
        }
        // Floor/ceil to whole logical pixels so wl_surface::offset rounding
        // cannot drift when the surface shrinks after arrival settles.
        let left = left.floor();
        let top = top.floor();
        let right = right.ceil();
        let bottom = bottom.ceil();
        bounds = Rect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        };
    }
    let origin = (PILE_ROOM - bounds.x, PILE_ROOM - bounds.y);
    let size = (
        bounds.width + 2.0 * PILE_ROOM,
        bounds.height + 2.0 * PILE_ROOM,
    );
    let hotspot = if by_touch {
        (
            origin.0 + CARD_SIDE / 2.0,
            origin.1 + CARD_SIDE + TOUCH_DRAG_CLEARANCE,
        )
    } else {
        (origin.0 + CARD_SIDE / 2.0, origin.1 + CARD_SIDE / 2.0)
    };
    PileLayout {
        origin,
        size,
        hotspot,
    }
}

/// Resting `(x, y, turn_deg)` for backing card `index`, tightened when hovering a target.
pub(crate) fn backing_pose(index: usize, taken: bool) -> (f32, f32, f32) {
    let (x, y, turn) = BACKING_POSES[index % BACKING_POSES.len()];
    if taken {
        (x * HOVER_TIGHTEN, y * HOVER_TIGHTEN, turn * HOVER_TIGHTEN)
    } else {
        (x, y, turn)
    }
}

/// Card stack scale factor, subtly tightened while hovering an accepting target.
pub(crate) fn hover_scale(taken: bool) -> f32 {
    if taken { HOVER_SCALE } else { 1.0 }
}

/// Action badge glyph and semantic fill/foreground paints for negotiated drop actions.
pub(crate) fn action_badge_spec(
    action: Option<DropAction>,
) -> Option<(&'static str, Paint, Paint)> {
    match action {
        Some(DropAction::Copy) => Some(("+", paint::SUCCESS, paint::ON_SUCCESS)),
        Some(DropAction::Ask) => Some(("?", paint::WARNING, paint::ON_WARNING)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct DragState {
    taken: bool,
    action: Option<DropAction>,
    settled: bool,
    by_touch: bool,
}

impl From<&DragPreview> for DragState {
    fn from(preview: &DragPreview) -> Self {
        Self {
            taken: preview.taken,
            action: preview.action,
            settled: preview.settled,
            by_touch: preview.by_touch,
        }
    }
}

fn placed(view: View<Message>, (x, y): (f32, f32)) -> View<Message> {
    view.margin(Insets {
        top: y,
        left: x,
        ..Insets::default()
    })
    .align(Align::Start, Align::Start)
}

/// Elevated thumbnail-only card using translucent card fills rather than live glass
/// so rotated backing cards blend with wallpapers without axis-aligned backdrop artifacts.
fn card_view(icon: View<Message>, is_lead: bool) -> View<Message> {
    let alpha = if is_lead {
        LEAD_CARD_ALPHA
    } else {
        BACKING_CARD_ALPHA
    };
    overlay![
        icon.align(Align::Center, Align::Center)
            .margin(Insets::all(CARD_PADDING))
    ]
    .min_size(CARD_SIDE, CARD_SIDE)
    .max_width(CARD_SIDE)
    .max_height(CARD_SIDE)
    .radius(CARD_RADIUS)
    .background(paint::CARD.opacity(alpha))
    .foreground(paint::ON_CARD)
    .border(1.0, paint::CARD_RIM)
    .box_shadow(if is_lead { LEAD_SHADOW } else { BACKING_SHADOW })
    .into()
}

fn count_pill(gathered: usize, origin: (f32, f32), state: DragState) -> View<Message> {
    let pill = overlay![
        label(gathered.to_string())
            .font(Font::SMALL.bold().tabular())
            .align(Align::Center, Align::Center)
            .margin(Insets::x(6.0))
    ]
    .min_size(COUNT_PILL_SIDE, COUNT_PILL_SIDE)
    .radius(meridian_style::control_radius(COUNT_PILL_SIDE))
    .background(paint::ACCENT)
    .foreground(paint::ON_ACCENT)
    .border(BADGE_BORDER_WIDTH, paint::CARD.opacity(LEAD_CARD_ALPHA))
    .box_shadow(BADGE_SHADOW)
    .align(Align::End, Align::Start);
    let corner: View<Message> = overlay![pill]
        .min_size(CARD_SIDE + COUNT_OVERHANG_X, 0.0)
        .max_width(CARD_SIDE + COUNT_OVERHANG_X)
        .into();
    let mut layer = placed(corner, (origin.0, origin.1 - COUNT_OVERHANG_Y))
        .scale(hover_scale(state.taken))
        .animate(if state.settled {
            Spring::QUICK
        } else {
            Spring::SWIFT
        });
    if !state.settled {
        layer = layer.enter_opacity(0.0, "drag-count");
    }
    layer.key("drag-count")
}

fn action_badge(origin: (f32, f32), state: DragState) -> Option<View<Message>> {
    let (glyph, bg, fg) = action_badge_spec(state.action)?;
    let badge: View<Message> = overlay![
        label(glyph.to_owned())
            .font(Font::SMALL.bold())
            .align(Align::Center, Align::Center)
    ]
    .min_size(ACTION_BADGE_SIDE, ACTION_BADGE_SIDE)
    .max_width(ACTION_BADGE_SIDE)
    .max_height(ACTION_BADGE_SIDE)
    .radius(meridian_style::control_radius(ACTION_BADGE_SIDE))
    .background(bg)
    .foreground(fg)
    .border(BADGE_BORDER_WIDTH, paint::CARD.opacity(LEAD_CARD_ALPHA))
    .box_shadow(BADGE_SHADOW)
    .into();
    Some(
        placed(
            badge,
            (
                origin.0 + CARD_SIDE - ACTION_INSET,
                origin.1 + CARD_SIDE - ACTION_INSET,
            ),
        )
        .scale(hover_scale(state.taken))
        .animate(Spring::QUICK)
        .enter_scaled(0.7, "drag-action")
        .enter_opacity(0.0, "drag-action")
        .key("drag-action"),
    )
}

fn build_pile_for(
    lead_icon: View<Message>,
    fellows: Vec<PileFellow>,
    state: DragState,
    gathered: usize,
) -> View<Message> {
    let fellows = prepare_fellows(fellows);
    let layout = pile_layout(&fellows, state.settled, state.by_touch);
    let scale = hover_scale(state.taken);
    let mut layers: Vec<View<Message>> = Vec::with_capacity(fellows.len() + 3);

    // Draw farthest backing cards first so nearest cards sit directly under the lead.
    for (i, fellow) in fellows.into_iter().enumerate().rev() {
        let (rx, ry, turn) = backing_pose(i, state.taken);
        let rests = (layout.origin.0 + rx, layout.origin.1 + ry);
        let spring = if state.settled {
            Spring::QUICK
        } else {
            Spring::SWIFT
        };
        let mut card = placed(card_view(fellow.icon, false).turn(turn), rests)
            .scale(scale)
            .animate(spring);
        if !state.settled {
            card = card
                .enter_from(fellow.offset.0 - rx, fellow.offset.1 - ry, fellow.key)
                .enter_opacity(0.0, fellow.key);
        }
        layers.push(card.key(("drag-backing", fellow.key)));
    }

    let mut lead = placed(card_view(lead_icon, true), layout.origin)
        .scale(scale)
        .animate(Spring::QUICK);
    if !state.settled {
        lead = lead
            .enter_scaled(0.94, "drag-lead")
            .enter_opacity(0.0, "drag-lead");
    }
    layers.push(lead.key("drag-lead"));

    if gathered > 1 {
        layers.push(count_pill(gathered, layout.origin, state));
    }
    if let Some(badge) = action_badge(layout.origin, state) {
        layers.push(badge);
    }

    overlay(layers)
        .min_size(layout.size.0, layout.size.1)
        .max_width(layout.size.0)
        .max_height(layout.size.1)
        .drag_hotspot(layout.hotspot.0, layout.hotspot.1)
        .into()
}

/// Builds the stacked thumbnail drag preview for one or more dragged items.
pub(crate) fn build_pile(
    lead_icon: View<Message>,
    fellows: Vec<PileFellow>,
    preview: &DragPreview,
    gathered: usize,
) -> View<Message> {
    build_pile_for(lead_icon, fellows, DragState::from(preview), gathered)
}

/// Unified single-item thumbnail card drag preview with no count badge.
pub(crate) fn single_card(lead_icon: View<Message>, preview: &DragPreview) -> View<Message> {
    build_pile_for(lead_icon, Vec::new(), DragState::from(preview), 1)
}

/// Collects up to `MAX_BACKING` nearest realized fellows before constructing
/// icon widgets, supplementing with directional fallback offsets when other
/// selected items are scrolled off-screen.
pub(crate) fn selection_fellows(
    entries: &[FileEntry],
    lead: usize,
    selection: &Selection,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    realized: &[Fellow],
    vertical_only: bool,
) -> Vec<PileFellow> {
    selection_fellows_with(entries, lead, selection, realized, vertical_only, |entry| {
        let thumb = thumbnails.thumbnail_for(entry);
        file_icon(entry, thumb.as_deref(), CARD_ICON_SIDE, CARD_ICON_RADIUS)
    })
}

fn selection_fellows_with(
    entries: &[FileEntry],
    lead: usize,
    selection: &Selection,
    realized: &[Fellow],
    vertical_only: bool,
    mut build_icon: impl FnMut(&FileEntry) -> View<Message>,
) -> Vec<PileFellow> {
    let mut seen = HashSet::with_capacity(realized.len().min(64) + 1);
    seen.insert(lead);
    let realized_candidates: Vec<(usize, (f32, f32))> = realized
        .iter()
        .filter(|fellow| {
            fellow.cell != lead && fellow.cell < entries.len() && seen.insert(fellow.cell)
        })
        .map(|fellow| (fellow.cell, (fellow.x, fellow.y)))
        .collect();
    let mut chosen = pick_nearest_candidates(realized_candidates);

    if chosen.len() < MAX_BACKING {
        let mut fallback_slot = 0_usize;
        for idx in selection.chosen() {
            if chosen.len() >= MAX_BACKING {
                break;
            }
            if idx >= entries.len() || !seen.insert(idx) {
                continue;
            }
            let dir = if idx < lead { -1.0 } else { 1.0 };
            let dy = dir * (72.0 + fallback_slot as f32 * 44.0);
            let dx = if vertical_only { 0.0 } else { dir * 48.0 };
            chosen.push((idx, (dx, dy)));
            fallback_slot += 1;
        }
    }

    chosen
        .into_iter()
        .filter_map(|(idx, offset)| {
            entries.get(idx).map(|entry| PileFellow {
                icon: build_icon(entry),
                offset,
                key: idx,
            })
        })
        .collect()
}

/// Builds a drag preview for a Grid item (single card or multi-item gathered stack).
pub(crate) fn grid_drag_preview(
    entries: &[FileEntry],
    lead: usize,
    selection: &Selection,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    preview: &DragPreview,
    gathered: usize,
) -> View<Message> {
    let Some(entry) = entries.get(lead) else {
        return empty();
    };
    let thumb = thumbnails.thumbnail_for(entry);
    let lead_icon = file_icon(entry, thumb.as_deref(), CARD_ICON_SIDE, CARD_ICON_RADIUS);
    if gathered <= 1 {
        return single_card(lead_icon, preview);
    }
    let fellows = selection_fellows(
        entries,
        lead,
        selection,
        thumbnails,
        &preview.fellows,
        false,
    );
    build_pile(lead_icon, fellows, preview, gathered)
}

/// Builds a drag preview for a List or Columns row (single card or gathered stack).
pub(crate) fn row_drag_preview(
    entries: &[FileEntry],
    lead: usize,
    selection: &Selection,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    preview: &DragPreview,
    gathered: usize,
) -> View<Message> {
    let Some(entry) = entries.get(lead) else {
        return empty();
    };
    let thumb = thumbnails.thumbnail_for(entry);
    let lead_icon = file_icon(entry, thumb.as_deref(), CARD_ICON_SIDE, CARD_ICON_RADIUS);
    if gathered <= 1 {
        return single_card(lead_icon, preview);
    }
    let fellows = selection_fellows(entries, lead, selection, thumbnails, &preview.fellows, true);
    build_pile(lead_icon, fellows, preview, gathered)
}

#[cfg(test)]
mod tests;
