//! Grid view layout, tiles, and lazy grid rendering.

use super::EMBLEM;
use super::FileMarks;
use super::NAME_LINE;
use super::PaneChrome;
use super::TILE_PADDING;
use super::chrome::search_filter_clearance;
use super::drop_highlight;
use super::entry_opacity;
use super::file_drag_event_lazy;
use super::file_icon;
use super::files_key;
use super::grid_spacing;
use super::grid_tile_padding;
use super::grid_tile_padding_for;
use super::may_truncate;
use super::pane_focus_key;
use super::protocol_sticker;
use super::strip::emblems;
use super::takes_files;
use super::view_thumbnail;
use super::wallpaper_ink;
use super::wallpaper_tile;
use super::washed_tile;
use crate::entry::FileEntry;
use crate::location::Location;
use crate::tags;
use crate::ui::drag;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::WindowId;
use meridian_style::DIM;
use meridian_style::Tier;
use meridian_toolkit::Align;
use meridian_toolkit::Axis;
use meridian_toolkit::DragPreview;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Selection;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::check;
use meridian_toolkit::column;
use meridian_toolkit::empty;
use meridian_toolkit::icon;
use meridian_toolkit::label;
use meridian_toolkit::lazy_grid;
use meridian_toolkit::memo;
use meridian_toolkit::overlay;
use meridian_toolkit::paint;
use meridian_toolkit::row;
use meridian_toolkit::scroll;
use meridian_toolkit::surface::WidgetMaterial;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

/// How large a grid's cell is for icons `zoom` large over a name of two
/// lines and `captions` lines under it at `density`.
pub(crate) fn grid_cell_for(
    density: meridian_toolkit::Density,
    zoom: f32,
    captions: f32,
) -> (f32, f32) {
    let pad_delta = grid_tile_padding_for(density) - TILE_PADDING;
    (
        (zoom + 44.0 + 2.0 * pad_delta).max(108.0 + 2.0 * pad_delta),
        zoom + 52.0 + 2.0 * pad_delta + NAME_LINE + captions * 16.0,
    )
}

/// How large a grid's cell is for icons `zoom` large over a name of two
/// lines and `captions` lines under it.
pub(crate) fn grid_cell(zoom: f32, captions: f32) -> (f32, f32) {
    grid_cell_for(meridian_toolkit::density(), zoom, captions)
}

/// Minimum width of a shrink-wrapped grid or desktop icon tile, keeping a
/// comfortable hit target while leaving empty canvas inside [`grid_cell`].
pub(crate) fn grid_tile_min_width(zoom: f32) -> f32 {
    (zoom + 20.0).max(76.0)
}

fn tile_icon_row(icon_box: View<Message>, entry: &FileEntry, show_tags: bool) -> View<Message> {
    let tag_dots: Vec<View<Message>> = if show_tags {
        entry
            .tags
            .iter()
            .take(4)
            .filter_map(|name| tags::color_of_tag(name))
            .map(|rgba| {
                meridian_toolkit::swatch(rgba)
                    .min_size(8.0, 8.0)
                    .max_width(8.0)
                    .max_height(8.0)
                    .radius(meridian_style::control_radius(8.0))
                    .align(Align::Center, Align::Start)
            })
            .collect()
    } else {
        Vec::new()
    };
    let emblem_views = emblems(entry);
    if tag_dots.is_empty() && emblem_views.is_empty() {
        return icon_box.align(Align::Center, Align::Start);
    }
    let start_col: View<Message> = if tag_dots.is_empty() {
        empty().min_size(EMBLEM, 0.0)
    } else {
        column(tag_dots)
            .spacing(3.0)
            .min_size(EMBLEM, 0.0)
            .margin(Insets {
                top: 2.0,
                ..Insets::default()
            })
            .into()
    };
    let end_col: View<Message> = if emblem_views.is_empty() {
        empty().min_size(EMBLEM, 0.0)
    } else {
        column(emblem_views).min_size(EMBLEM, 0.0).into()
    };
    // Symmetric emblem margins keep the icon centered when tags or emblems appear.
    row![start_col, icon_box, end_col]
        .align(Align::Center, Align::Start)
        .into()
}

/// How the grid draws the tiles of a pane's files: which are chosen, at
/// what size, under which captions.
pub(crate) struct GridTiles {
    pub(crate) win_id: WindowId,
    pub(crate) pane_idx: usize,
    pub(crate) entries: Rc<Vec<FileEntry>>,
    pub(crate) selection: Rc<Selection>,
    pub(crate) sel_mode: bool,
    pub(crate) show_tags: bool,
    pub(crate) zoom: f32,
    pub(crate) captions: Rc<[String]>,
    pub(crate) cell: (f32, f32),
    pub(crate) cut: Rc<HashSet<String>>,
    pub(crate) dragging: Rc<HashSet<String>>,
    /// Names over the wallpaper, as the desktop shows them.
    pub(crate) on_wallpaper: bool,
    /// Whether the wallpaper behind the desktop is light (uses dark ink).
    pub(crate) wallpaper_light: bool,
    pub(crate) clock_24h: bool,
    /// The tile chosen alone, which shows its whole name, drawn over the
    /// tiles under it.
    pub(crate) alone: Option<usize>,
    /// Whether the tiles' files are shown by their thumbnails where they
    /// have them.
    pub(crate) thumbnails: bool,
    pub(crate) thumbnail_store: crate::thumbnails::ThumbnailStore,
    /// Protocol stickers overlap the icon's bottom-right corner strictly on `network:///`.
    pub(crate) is_network_page: bool,
}

pub(crate) type DragPreviewFn = Rc<dyn Fn(&DragPreview) -> View<Message>>;

impl GridTiles {
    /// The tile of the file at `idx`.
    pub(crate) fn tile(&self, idx: usize) -> View<Message> {
        self.tile_with_drag_preview(idx, None)
    }

    fn tile_badges(&self, entry: &FileEntry, chosen: bool) -> Vec<View<Message>> {
        let mut badges: Vec<View<Message>> = Vec::new();
        if entry.is_starred {
            badges.push(
                icon("starred-symbolic", 14.0)
                    .foreground(paint::ACCENT_TEXT)
                    .align(Align::End, Align::Start)
                    .into(),
            );
        }
        if self.sel_mode {
            badges.push(
                check(chosen)
                    .align(Align::Start, Align::Start)
                    .margin(Insets::all(4.0)),
            );
        }
        if self.is_network_page
            && let Some(tag) = entry.protocol_tag.as_deref()
        {
            badges.push(
                protocol_sticker(tag)
                    .align(Align::End, Align::End)
                    .margin(Insets::all(2.0)),
            );
        }
        badges
    }

    fn tile_captions(
        &self,
        entry: &FileEntry,
        text_width: f32,
        overflowing: bool,
        wp_ink: [f32; 4],
        wp_shadow: meridian_canvas::DropShadow,
    ) -> Vec<View<Message>> {
        self.captions
            .iter()
            .filter_map(|cap| entry.caption(cap, self.clock_24h))
            .map(|text| {
                let caption = label(text)
                    .font(Font::SMALL)
                    .opacity(DIM)
                    .ellipsize()
                    .max_text_width(text_width);
                let caption = if self.on_wallpaper && !overflowing {
                    caption.color(wp_ink).drop_shadow(wp_shadow)
                } else {
                    caption
                };
                caption.align(Align::Center, Align::Start).into()
            })
            .collect()
    }

    fn tile_name_label(
        &self,
        entry: &FileEntry,
        alone: bool,
        text_width: f32,
        overflowing: bool,
        wp_ink: [f32; 4],
        wp_shadow: meridian_canvas::DropShadow,
    ) -> View<Message> {
        let name_lbl = label(entry.display_name.clone());
        let name_lbl = if alone {
            name_lbl.wrap()
        } else {
            name_lbl.ellipsize_in_middle().max_lines(2)
        }
        .centered()
        .max_text_width(text_width);
        let name_lbl = if self.on_wallpaper && !overflowing {
            name_lbl.color(wp_ink).drop_shadow(wp_shadow)
        } else {
            name_lbl
        };
        name_lbl.align(Align::Center, Align::Start).into()
    }

    fn tile_drag_preview(
        &self,
        idx: usize,
        chosen: bool,
        custom_pile: Option<DragPreviewFn>,
    ) -> impl Fn(&DragPreview) -> View<Message> + 'static {
        let gathered = if chosen && !self.selection.is_empty() {
            self.selection.len()
        } else {
            1
        };
        let drag_entries = Rc::clone(&self.entries);
        let drag_selection = Rc::clone(&self.selection);
        let drag_thumbs = self.thumbnail_store.clone();
        move |preview: &DragPreview| -> View<Message> {
            if chosen && let Some(custom) = &custom_pile {
                custom(preview)
            } else {
                drag::grid_drag_preview(
                    &drag_entries,
                    idx,
                    &drag_selection,
                    &drag_thumbs,
                    preview,
                    gathered,
                )
            }
        }
    }

    /// The tile of the file at `idx`, using `custom_pile` for its multi-item
    /// drag preview when chosen.
    pub(crate) fn tile_with_drag_preview(
        &self,
        idx: usize,
        custom_pile: Option<DragPreviewFn>,
    ) -> View<Message> {
        let Some(entry) = self.entries.get(idx) else {
            return empty();
        };
        let (win_id, pane_idx, zoom) = (self.win_id, self.pane_idx, self.zoom);
        let (cell_w, cell_h) = self.cell;
        let chosen = self.selection.is_chosen(idx);
        let thumb = view_thumbnail(entry, idx, self.thumbnails, &self.thumbnail_store);
        let icon_area =
            file_icon(entry, thumb.as_deref(), zoom, 8.0).align(Align::Center, Align::Center);
        let badges = self.tile_badges(entry, chosen);

        let icon_box = overlay![icon_area, ..badges]
            .min_size(zoom, zoom)
            .max_width(zoom)
            .max_height(zoom);
        let icon_box = tile_icon_row(icon_box.into(), entry, self.show_tags);

        let tile_pad = grid_tile_padding();
        let text_width = cell_w - 2.0 * tile_pad;
        let alone = self.alone == Some(idx);
        let truncates = may_truncate(&entry.display_name, text_width);
        let overflowing = self.on_wallpaper && alone && truncates;
        let (wp_ink, wp_shadow) = wallpaper_ink(self.wallpaper_light);
        let name_lbl =
            self.tile_name_label(entry, alone, text_width, overflowing, wp_ink, wp_shadow);
        let cap_views = self.tile_captions(entry, text_width, overflowing, wp_ink, wp_shadow);

        let inner = column![icon_box, name_lbl, ..cap_views]
            .spacing(4.0)
            .margin(Insets::all(tile_pad));

        let event_entries = Rc::clone(&self.entries);
        let event_selection = Rc::clone(&self.selection);
        let carry_entries = Rc::clone(&self.entries);
        let carry_selection = Rc::clone(&self.selection);
        let drag_icon = self.tile_drag_preview(idx, chosen, custom_pile);
        let base = overlay![inner]
            .min_size(grid_tile_min_width(zoom), 0.0)
            .radius(12.0)
            .selected(chosen);
        let mut tile = if self.on_wallpaper {
            wallpaper_tile(base, chosen, self.wallpaper_light)
        } else {
            washed_tile(base, chosen)
        };
        if truncates {
            tile = tile.tooltip(entry.display_name.clone());
        }
        let tile = tile
            .on_press_with(move |mods| Message::ItemClick(win_id, pane_idx, idx, mods))
            .on_secondary_press(move |x, y| {
                Message::OpenItemMenu(win_id, pane_idx, idx, (x, y), false)
            })
            .on_finger_menu(move |x, y| Message::OpenItemMenu(win_id, pane_idx, idx, (x, y), true))
            .on_drag(move |drag| {
                file_drag_event_lazy(win_id, &drag, || {
                    drag_uris_for(&event_entries, &event_selection, idx).into()
                })
            });
        let mut tile = attach_draggable_files(
            tile,
            move || drag_uris_for(&carry_entries, &carry_selection, idx),
            drag_icon,
        )
        .accessible_name(entry.display_name.clone());

        if let Some(target) = entry.target_location() {
            if !self.on_wallpaper {
                tile = tile.on_middle_press(Message::NewTab(win_id, Some(target.clone())));
            }
            if entry.target_uri.is_none() {
                let opens = Message::Navigate(win_id, pane_idx, target.clone());
                tile = drop_highlight(takes_files(tile, win_id, target, Some(opens)));
            }
        }
        if let Some(opacity) = entry_opacity(&self.cut, &self.dragging, entry) {
            tile = tile.opacity(opacity);
        }
        let backing = if self.on_wallpaper && overflowing {
            TileBacking::WallpaperCard
        } else if self.on_wallpaper && (chosen || alone) {
            TileBacking::WallpaperLift {
                light: self.wallpaper_light,
            }
        } else if alone {
            TileBacking::Window
        } else {
            TileBacking::None
        };
        tile_frame(
            tile.key(entry.path.clone()).into(),
            alone.then_some(cell_h),
            backing,
        )
        .align(Align::Center, Align::Start)
        .key(("tile-frame", entry.path.clone()))
    }
}

/// Optional backing card drawn behind a selected or expanded grid/desktop tile.
#[derive(Clone, Copy)]
pub(crate) enum TileBacking {
    None,
    Window,
    WallpaperLift { light: bool },
    WallpaperCard,
}

/// Stable frame around a grid or desktop tile so selection and single-item
/// expansion preserve the interactive tile's `NodeId` during touch drags.
pub(crate) fn tile_frame(
    tile: View<Message>,
    cell_height: Option<f32>,
    backing: TileBacking,
) -> View<Message> {
    let backing = match backing {
        TileBacking::None => None,
        TileBacking::Window => Some(
            empty()
                .background(paint::WINDOW)
                .radius(12.0)
                .key("backing"),
        ),
        TileBacking::WallpaperCard => Some(empty().radius(12.0).part(Tier::Menu).key("backing")),
        TileBacking::WallpaperLift { light } => {
            let lift = if light {
                [0.0, 0.0, 0.0, 0.06]
            } else {
                [1.0, 1.0, 1.0, 0.12]
            };
            Some(empty().background(lift).radius(12.0).key("backing"))
        }
    };
    let frame = overlay![..backing, tile.align(Align::Fill, Align::Start)];
    match cell_height {
        Some(height) => frame.visible_height(height).input_overflow().into(),
        None => frame.into(),
    }
}

pub(crate) fn drag_uris_for(
    entries: &[FileEntry],
    selection: &Selection,
    idx: usize,
) -> Vec<String> {
    if selection.is_chosen(idx) && !selection.is_empty() {
        selection
            .chosen()
            .filter_map(|i| entries.get(i))
            .map(FileEntry::uri)
            .collect()
    } else {
        entries.get(idx).map(FileEntry::uri).into_iter().collect()
    }
}

pub(super) fn attach_draggable_files<V: WidgetInput<Message = Message>>(
    view: V,
    uris: impl Fn() -> Vec<String> + 'static,
    icon: impl Fn(&DragPreview) -> View<Message> + 'static,
) -> V {
    view.draggable_files_lazy(uris, icon)
}

struct GridKey {
    win_id: WindowId,
    pane_idx: usize,
    pane_id: u64,
    is_active: bool,
    location: Location,
    listed_at: Option<Location>,
    has_search_results: bool,
    search_open: bool,
    filter_clearance: f32,
    top_clearance: f32,
    bottom_clearance: f32,
    entries: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    sel_mode: bool,
    grid_zoom: u32,
    cursor: Option<PathBuf>,
    stepped: u64,
    restore_scroll_y: f32,
    restore_gen: u64,
    suppress_scroll_into_view: bool,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
    clock_24h: bool,
}

impl PartialEq for GridKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.pane_idx == other.pane_idx
            && self.pane_id == other.pane_id
            && self.is_active == other.is_active
            && self.location == other.location
            && self.listed_at == other.listed_at
            && self.has_search_results == other.has_search_results
            && self.search_open == other.search_open
            && self.filter_clearance.to_bits() == other.filter_clearance.to_bits()
            && self.top_clearance.to_bits() == other.top_clearance.to_bits()
            && self.bottom_clearance.to_bits() == other.bottom_clearance.to_bits()
            && Rc::ptr_eq(&self.entries, &other.entries)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.sel_mode == other.sel_mode
            && self.grid_zoom == other.grid_zoom
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && self.restore_scroll_y.to_bits() == other.restore_scroll_y.to_bits()
            && self.restore_gen == other.restore_gen
            && self.suppress_scroll_into_view == other.suppress_scroll_into_view
            && Rc::ptr_eq(&self.cut, &other.cut)
            && Rc::ptr_eq(&self.dragging, &other.dragging)
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
            && self.clock_24h == other.clock_24h
    }
}

pub(super) fn build_grid(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    let key = GridKey {
        win_id,
        pane_idx,
        pane_id: pane.id,
        is_active,
        location: pane.location.clone(),
        listed_at: pane.listed_at.clone(),
        has_search_results: pane.search_results.is_some(),
        search_open: pane.search_open,
        filter_clearance: search_filter_clearance(pane),
        top_clearance: chrome.top,
        bottom_clearance: chrome.bottom,
        entries: pane.visible_entries_rc(),
        selection: Rc::clone(&pane.selection),
        sel_mode: pane.selection_mode,
        grid_zoom: pane.grid_zoom,
        cursor: pane.cursor.clone(),
        stepped: pane.stepped,
        restore_scroll_y: pane.scroll.restore_y,
        restore_gen: pane.scroll.restore_gen,
        suppress_scroll_into_view: pane.scroll.suppresses_step(pane.stepped),
        cut: Rc::clone(marks.cut),
        dragging: Rc::clone(marks.dragging),
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: pane.thumb_gen,
        thumbnails: marks.thumbnails.clone(),
        density: meridian_toolkit::density(),
        clock_24h: marks.clock_24h,
    };
    memo(key, render_grid).expand()
}

fn render_grid(key: &GridKey) -> View<Message> {
    let win_id = key.win_id;
    let pane_idx = key.pane_idx;
    let entries = Rc::clone(&key.entries);
    let count = entries.len();
    let zoom = key.grid_zoom.clamp(48, 256) as f32;
    let (captions, show_tags): (Rc<[String]>, bool) = crate::prefs::with_views(|v| {
        let caps = v
            .captions
            .iter()
            .filter(|c| c.as_str() != "none" && !c.is_empty())
            .take(3)
            .cloned()
            .collect();
        (caps, v.use_tags)
    });
    let (cell_w, cell_h) = grid_cell(zoom, captions.len() as f32);
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|cursor| entries.iter().position(|entry| &entry.path == cursor));

    let tiles = GridTiles {
        win_id,
        pane_idx,
        entries,
        selection: Rc::clone(&key.selection),
        sel_mode: key.sel_mode,
        show_tags,
        zoom,
        captions,
        cell: (cell_w, cell_h),
        cut: Rc::clone(&key.cut),
        dragging: Rc::clone(&key.dragging),
        on_wallpaper: false,
        wallpaper_light: false,
        clock_24h: key.clock_24h,
        alone: (key.selection.chosen().next()).filter(|_| key.selection.len() == 1),
        thumbnails: crate::prefs::thumbnails_for(&key.location),
        thumbnail_store: key.thumbnails.clone(),
        is_network_page: key.location == Location::Network,
    };
    let alone = tiles.alone;
    let spacing = grid_spacing();
    let grid_view = lazy_grid(4, count, (cell_w, cell_h), move |idx| tiles.tile(idx))
        .raise(alone)
        .spacing(spacing)
        .fit_columns(1, 16)
        .on_band(move |band| Message::BandSelect(win_id, pane_idx, band.into()))
        .on_step(cursor, move |to, keys| {
            Message::Step(win_id, pane_idx, to, keys)
        })
        .on_key(move |keystroke| files_key(win_id, keystroke));
    let grid_view = if key.is_active && !key.search_open {
        grid_view.autofocus()
    } else {
        grid_view
    };
    let grid_view = match cursor {
        Some(at) if !key.suppress_scroll_into_view => {
            grid_view.scroll_into_view(at, at, key.stepped)
        }
        _ => grid_view,
    };

    let mut scroller = scroll(
        Axis::Down,
        grid_view
            .key(pane_focus_key(win_id, pane_idx))
            .margin(Insets {
                top: spacing + key.filter_clearance,
                right: spacing,
                bottom: spacing,
                left: spacing,
            }),
    )
    .scroll_insets(key.top_clearance, key.bottom_clearance)
    .on_scrolled(move |offset| Message::PaneScrolled(win_id, pane_idx, offset));
    if key.restore_gen > 0 && key.restore_scroll_y > 0.0 {
        scroller = scroller.jump_to(key.restore_scroll_y, key.restore_gen);
    }
    scroller
        .expand()
        .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
        .key((
            "grid-scroll",
            key.pane_id,
            key.listed_at.clone(),
            key.has_search_results,
        ))
        .into()
}
