//! Column (Miller) strip view and multi-column navigation layout.

use super::FileMarks;
use super::PaneChrome;
use super::STRIP_COLUMN;
use super::chrome::search_filter_clearance;
use super::drop_highlight;
use super::entry_opacity;
use super::file_drag_event_lazy;
use super::file_icon;
use super::files_key;
use super::grid::attach_draggable_files;
use super::list::RowInteractionCtx;
use super::list::decorate_file_row;
use super::list_row_height;
use super::pane_focus_key;
use super::protocol_sticker;
use super::takes_files;
use super::view_thumbnail;
use super::washed_tile;
use crate::entry::FileEntry;
use crate::location::Location;
use crate::tags;
use crate::ui::drag;
use crate::ui::state::BandPick;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::StripColumn;
use crate::ui::state::StripMenuTarget;
use crate::ui::state::WindowId;
use meridian_style::DIM;
use meridian_toolkit::Align;
use meridian_toolkit::Axis;
use meridian_toolkit::DragPreview;
use meridian_toolkit::Insets;
use meridian_toolkit::IntoView;
use meridian_toolkit::Keystroke;
use meridian_toolkit::Keysym;
use meridian_toolkit::Modifiers;
use meridian_toolkit::Paint;
use meridian_toolkit::Selection;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::check;
use meridian_toolkit::empty;
use meridian_toolkit::icon;
use meridian_toolkit::label;
use meridian_toolkit::lazy_grid;
use meridian_toolkit::memo;
use meridian_toolkit::overlay;
use meridian_toolkit::row;
use meridian_toolkit::scroll;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

/// The key of the empty view at the end of a pane's Columns view, brought
/// into sight to keep the strip at its end.
pub(crate) fn strip_end(win_id: WindowId, pane_idx: usize) -> (&'static str, WindowId, usize) {
    ("strip-end", win_id, pane_idx)
}

fn strip_column_eq(a: &StripColumn, b: &StripColumn) -> bool {
    a.dir == b.dir
        && match (&a.entries, &b.entries) {
            (None, None) => true,
            (Some(ea), Some(eb)) => Rc::ptr_eq(ea, eb),
            _ => false,
        }
}

struct StripKey {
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
    list_zoom: u32,
    cursor: Option<PathBuf>,
    stepped: u64,
    restore_scroll_y: f32,
    restore_strip_x: f32,
    restore_strip_columns: Rc<HashMap<PathBuf, f32>>,
    restore_gen: u64,
    suppress_scroll_into_view: bool,
    strip: Vec<StripColumn>,
    strip_next: Option<StripColumn>,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
}

impl PartialEq for StripKey {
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
            && self.list_zoom == other.list_zoom
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && self.restore_scroll_y.to_bits() == other.restore_scroll_y.to_bits()
            && self.restore_strip_x.to_bits() == other.restore_strip_x.to_bits()
            && Rc::ptr_eq(&self.restore_strip_columns, &other.restore_strip_columns)
            && self.restore_gen == other.restore_gen
            && self.suppress_scroll_into_view == other.suppress_scroll_into_view
            && self.strip.len() == other.strip.len()
            && self
                .strip
                .iter()
                .zip(&other.strip)
                .all(|(a, b)| strip_column_eq(a, b))
            && match (&self.strip_next, &other.strip_next) {
                (None, None) => true,
                (Some(a), Some(b)) => strip_column_eq(a, b),
                _ => false,
            }
            && Rc::ptr_eq(&self.cut, &other.cut)
            && Rc::ptr_eq(&self.dragging, &other.dragging)
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
    }
}

/// The folders on the path to the one being viewed, each a column with
/// the next folder on the path marked, that folder's own column, and what
/// the one folder chosen there holds.
pub(super) fn build_strip(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    let key = StripKey {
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
        list_zoom: pane.list_zoom,
        cursor: pane.cursor.clone(),
        stepped: pane.stepped,
        restore_scroll_y: pane.scroll.restore_y,
        restore_strip_x: pane.scroll.restore_strip_x,
        restore_strip_columns: Rc::clone(&pane.scroll.restore_strip_columns),
        restore_gen: pane.scroll.restore_gen,
        suppress_scroll_into_view: pane.scroll.suppresses_step(pane.stepped),
        strip: pane.strip.clone(),
        strip_next: pane.strip_next.clone(),
        cut: Rc::clone(marks.cut),
        dragging: Rc::clone(marks.dragging),
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: pane.thumb_gen,
        thumbnails: marks.thumbnails.clone(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_strip).expand()
}

fn render_strip(key: &StripKey) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let icon_size = key.list_zoom.clamp(16, 64) as f32;
    let chrome = PaneChrome {
        top: key.top_clearance,
        bottom: key.bottom_clearance,
    };
    let marks = FileMarks {
        cut: &key.cut,
        dragging: &key.dragging,
        thumbnails: &key.thumbnails,
        clock_24h: true,
    };
    let here = key.location.as_path().map(PathBuf::from);
    let marks_path = key
        .strip
        .iter()
        .skip(1)
        .map(|column| Some(column.dir.clone()))
        .chain([here]);
    let mut columns: Vec<View<Message>> = key
        .strip
        .iter()
        .zip(marks_path)
        .map(|(column, mark)| strip_column(key, column, mark.as_deref(), icon_size, chrome, marks))
        .collect();
    columns.push(here_column_from_key(key, chrome));
    columns.extend(
        key.strip_next
            .iter()
            .map(|column| strip_column(key, column, None, icon_size, chrome, marks)),
    );
    let mut strip: Vec<View<Message>> = Vec::new();
    for column in columns {
        if !strip.is_empty() {
            strip.push(
                empty()
                    .min_size(1.0, 0.0)
                    .background(Paint::Foreground(meridian_style::LINE))
                    .expand_height(),
            );
        }
        strip.push(column);
    }
    strip.push(empty().key(strip_end(win_id, pane_idx)));
    // A press beside the columns is on empty room, as beside a grid's or a
    // list's files: it lets go of what was chosen, and dragged it moves no
    // window.
    let mut strip_scroller = scroll(Axis::Across, row(strip).expand_height())
        .on_scrolled(move |offset| Message::StripScrolled(win_id, pane_idx, offset));
    if key.restore_gen > 0 && key.restore_strip_x > 0.0 {
        strip_scroller = strip_scroller.jump_to(key.restore_strip_x, key.restore_gen);
    }
    strip_scroller
        .expand()
        .on_press_with(move |keys| {
            Message::BandSelect(
                win_id,
                pane_idx,
                BandPick {
                    cells: Vec::new(),
                    keys,
                    ended: true,
                },
            )
        })
        .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
        .key(("strip-scroll", key.pane_id))
        .into()
}

/// How tall a row of the Columns view holding an icon `icon_size` large is.
fn strip_row_height(icon_size: f32) -> f32 {
    list_row_height(icon_size)
}

/// Horizontal row of up to `limit` tag colour dots for list and Columns rows.
pub(super) fn tag_dot_row(entry: &FileEntry, limit: usize) -> Option<View<Message>> {
    if entry.tags.is_empty() {
        return None;
    }
    let dots: Vec<View<Message>> = entry
        .tags
        .iter()
        .take(limit)
        .filter_map(|name| tags::color_of_tag(name))
        .map(|rgba| {
            meridian_toolkit::swatch(rgba)
                .min_size(7.0, 7.0)
                .max_width(7.0)
                .max_height(7.0)
                .radius(meridian_style::control_radius(7.0))
        })
        .collect();
    if dots.is_empty() {
        return None;
    }
    Some(
        row(dots)
            .spacing(3.0)
            .align(Align::Center, Align::Center)
            .into(),
    )
}

/// The lock and the link mark of `entry`, those it has.
pub(super) fn emblems(entry: &FileEntry) -> Vec<View<Message>> {
    [
        entry.is_locked.then_some("changes-prevent-symbolic"),
        entry.is_symlink.then_some("go-jump-symbolic"),
    ]
    .into_iter()
    .flatten()
    .map(|name| icon(name, 16.0).opacity(DIM).into())
    .collect()
}

/// A row of the Columns view: the icon at `icon_size`, or the thumbnail
/// asked for as row `at` where `thumbnails`, the name, the lock, the
/// link mark, and any tag dots.
#[derive(Clone, Copy)]
struct StripRowStyle {
    icon_size: f32,
    thumbnails: bool,
    show_tags: bool,
    sel_mode: bool,
    is_network_page: bool,
}

fn strip_row(
    entry: &FileEntry,
    at: usize,
    chosen: bool,
    style: StripRowStyle,
    thumbnail_store: &crate::thumbnails::ThumbnailStore,
) -> View<Message> {
    let thumb = view_thumbnail(entry, at, style.thumbnails, thumbnail_store);
    let check_box = style.sel_mode.then(|| check(chosen));
    let shown: View<Message> = file_icon(entry, thumb.as_deref(), style.icon_size, 4.0);
    let tag_dots = style.show_tags.then(|| tag_dot_row(entry, 3)).flatten();
    let proto_tag = style
        .is_network_page
        .then_some(entry.protocol_tag.as_deref())
        .flatten()
        .map(protocol_sticker);
    overlay![
        row![
            ..check_box,
            shown.align(Align::Center, Align::Center),
            label(entry.display_name.clone())
                .ellipsize_in_middle()
                .align(Align::Start, Align::Center),
            ..proto_tag,
            empty().expand_width(),
            ..emblems(entry)
                .into_iter()
                .map(|emblem| emblem.align(Align::Center, Align::Center)),
            ..tag_dots,
        ]
        .spacing(6.0)
        .margin(Insets::x(10.0))
    ]
    .radius(8.0)
    .into()
}

/// A column of the Columns view as wide as each, scrolling its rows.
fn strip_scroll(
    rows: impl IntoView<Message>,
    chrome: PaneChrome,
    filter_clearance: f32,
    restore: Option<(f32, u64)>,
    on_scrolled: impl Fn(f32) -> Message + 'static,
) -> View<Message> {
    let mut scroller = scroll(
        Axis::Down,
        rows.into().margin(Insets {
            top: 6.0 + filter_clearance,
            right: 6.0,
            bottom: 6.0,
            left: 6.0,
        }),
    )
    .scroll_insets(chrome.top, chrome.bottom)
    .on_scrolled(on_scrolled);
    if let Some((offset, generation)) = restore
        && generation > 0
        && offset > 0.0
    {
        scroller = scroller.jump_to(offset, generation);
    }
    scroller
        .min_size(STRIP_COLUMN, 0.0)
        .max_width(STRIP_COLUMN)
        .expand_height()
        .into()
}

/// A folder beside the one being viewed: a press on a folder in it goes
/// there, and on a file goes to the folder it is in and chooses it.
struct StripColumnRowCtx {
    win_id: WindowId,
    pane_idx: usize,
    dir: PathBuf,
    entries: Rc<Vec<FileEntry>>,
    marked: Option<usize>,
    style: StripRowStyle,
    cut: Rc<HashSet<String>>,
    dragging: Rc<HashSet<String>>,
    thumbnail_store: crate::thumbnails::ThumbnailStore,
}

impl StripColumnRowCtx {
    fn drag_preview(&self, at: usize) -> impl Fn(&DragPreview) -> View<Message> + 'static {
        let drag_entries = Rc::clone(&self.entries);
        let drag_thumbs = self.thumbnail_store.clone();
        let show_thumbnails = self.style.thumbnails;
        move |preview| {
            drag_entries.get(at).map_or_else(empty, |e| {
                let thumb = show_thumbnails
                    .then(|| drag_thumbs.thumbnail_for(e))
                    .flatten();
                drag::single_card(
                    file_icon(
                        e,
                        thumb.as_deref(),
                        drag::CARD_ICON_SIDE,
                        drag::CARD_ICON_RADIUS,
                    ),
                    preview,
                )
            })
        }
    }

    fn row(&self, at: usize) -> View<Message> {
        let Some(entry) = self.entries.get(at) else {
            return empty();
        };
        let win_id = self.win_id;
        let pane_idx = self.pane_idx;
        let chosen = self.marked == Some(at);
        let pressed = if entry.is_dir {
            Message::Navigate(win_id, pane_idx, Location::Path(entry.path.clone()))
        } else {
            Message::NavigateChoosing(
                win_id,
                pane_idx,
                Location::Path(self.dir.clone()),
                entry.path.clone(),
            )
        };
        let event_entries = Rc::clone(&self.entries);
        let carry_entries = Rc::clone(&self.entries);
        let menu_dir = self.dir.clone();
        let menu_path = entry.path.clone();
        let finger_dir = self.dir.clone();
        let finger_path = entry.path.clone();
        let row = washed_tile(
            strip_row(entry, at, chosen, self.style, &self.thumbnail_store).selected(chosen),
            chosen,
        )
        .on_press(pressed)
        .on_secondary_press(move |x, y| {
            Message::OpenStripMenu(Box::new(StripMenuTarget {
                win: win_id,
                pane: pane_idx,
                dir: menu_dir.clone(),
                item: Some(menu_path.clone()),
                at: (x, y),
                by_finger: false,
            }))
        })
        .on_finger_menu(move |x, y| {
            Message::OpenStripMenu(Box::new(StripMenuTarget {
                win: win_id,
                pane: pane_idx,
                dir: finger_dir.clone(),
                item: Some(finger_path.clone()),
                at: (x, y),
                by_finger: true,
            }))
        })
        .on_drag(move |drag| {
            file_drag_event_lazy(win_id, &drag, || {
                event_entries
                    .get(at)
                    .map(FileEntry::uri)
                    .into_iter()
                    .collect()
            })
        });
        let mut row = attach_draggable_files(
            row,
            move || {
                carry_entries
                    .get(at)
                    .map(FileEntry::uri)
                    .into_iter()
                    .collect()
            },
            self.drag_preview(at),
        )
        .accessible_name(entry.display_name.clone());
        if entry.is_dir {
            let opens = Message::Navigate(win_id, pane_idx, Location::Path(entry.path.clone()));
            row = row.on_middle_press(Message::NewTab(
                win_id,
                Some(Location::Path(entry.path.clone())),
            ));
            row = drop_highlight(takes_files(
                row,
                win_id,
                Location::Path(entry.path.clone()),
                Some(opens),
            ));
        }
        if let Some(opacity) = entry_opacity(&self.cut, &self.dragging, entry) {
            row = row.opacity(opacity);
        }
        row.key(entry.path.clone())
    }
}

fn strip_column(
    key: &StripKey,
    column: &StripColumn,
    mark: Option<&Path>,
    icon_size: f32,
    chrome: PaneChrome,
    marks: FileMarks<'_>,
) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let entries: Rc<Vec<FileEntry>> = column
        .entries
        .as_ref()
        .map_or_else(|| Rc::new(Vec::new()), Rc::clone);
    let marked = mark.and_then(|mark| entries.iter().position(|entry| entry.path == mark));
    let dir = column.dir.clone();
    let count = entries.len();
    let saved_offset = key
        .restore_strip_columns
        .get(&column.dir)
        .copied()
        .unwrap_or(0.0);
    let restores_saved = key.restore_gen > 0 && saved_offset > 0.0;
    let row_ctx = StripColumnRowCtx {
        win_id,
        pane_idx,
        dir: dir.clone(),
        entries,
        marked,
        style: StripRowStyle {
            icon_size,
            thumbnails: crate::prefs::thumbnails_for(&Location::Path(dir)),
            show_tags: crate::prefs::use_tags(),
            sel_mode: false,
            is_network_page: false,
        },
        cut: Rc::clone(marks.cut),
        dragging: Rc::clone(marks.dragging),
        thumbnail_store: marks.thumbnails.clone(),
    };
    let rows = lazy_grid(1, count, (0.0, strip_row_height(icon_size)), move |at| {
        row_ctx.row(at)
    })
    .spacing(2.0)
    .fit_columns(1, 1);
    let rows = match marked {
        Some(at) if !restores_saved => rows.scroll_into_view(at, at, mark.map(Path::to_path_buf)),
        _ => rows,
    };
    let bg_dir = column.dir.clone();
    let scroll_dir = column.dir.clone();
    takes_files(
        strip_scroll(
            rows,
            chrome,
            key.filter_clearance,
            restores_saved.then_some((saved_offset, key.restore_gen)),
            move |offset| {
                Message::StripColumnScrolled(win_id, pane_idx, scroll_dir.clone(), offset)
            },
        )
        .on_secondary_press(move |x, y| {
            Message::OpenStripMenu(Box::new(StripMenuTarget {
                win: win_id,
                pane: pane_idx,
                dir: bg_dir.clone(),
                item: None,
                at: (x, y),
                by_finger: false,
            }))
        }),
        win_id,
        Location::Path(column.dir.clone()),
        None,
    )
    .key(("strip", key.pane_id, column.dir.clone()))
}

fn here_column_key(
    win_id: WindowId,
    pane_idx: usize,
    out: Option<&(Location, PathBuf)>,
    into: Option<&PathBuf>,
    keystroke: &Keystroke,
) -> Option<Message> {
    let plain = keystroke.pressed && keystroke.modifiers == Modifiers::default();
    match keystroke.keysym {
        Keysym::Left if plain => out.map(|(parent, here)| {
            Message::NavigateChoosing(win_id, pane_idx, parent.clone(), here.clone())
        }),
        Keysym::Right if plain => {
            into.map(|dir| Message::Navigate(win_id, pane_idx, Location::Path(dir.clone())))
        }
        _ => files_key(win_id, keystroke),
    }
}

fn here_column_rows(
    row_ctx: RowInteractionCtx,
    style: StripRowStyle,
) -> meridian_toolkit::LazyGrid<Message> {
    let win_id = row_ctx.win_id;
    let pane_idx = row_ctx.pane_idx;
    let count = row_ctx.entries.len();
    lazy_grid(
        1,
        count,
        (0.0, strip_row_height(style.icon_size)),
        move |at| {
            let Some(entry) = row_ctx.entries.get(at) else {
                return empty();
            };
            let chosen = row_ctx.selection.is_chosen(at);
            let row: View<Message> = washed_tile(
                strip_row(entry, at, chosen, style, &row_ctx.thumbnails).selected(chosen),
                chosen,
            )
            .on_press_with(move |keys| Message::ItemClick(win_id, pane_idx, at, keys));
            decorate_file_row(row, &row_ctx, at, entry)
        },
    )
    .spacing(2.0)
    .fit_columns(1, 1)
}

fn here_column_from_key(key: &StripKey, chrome: PaneChrome) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let entries = Rc::clone(&key.entries);
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|cursor| entries.iter().position(|entry| &entry.path == cursor));
    let out = key.location.as_path().and_then(|here| {
        let parent = here.parent()?;
        Some((Location::Path(parent.to_path_buf()), here.to_path_buf()))
    });
    let into = key.strip_next.as_ref().map(|column| column.dir.clone());
    let row_ctx = RowInteractionCtx {
        win_id,
        pane_idx,
        entries: Rc::clone(&entries),
        selection: Rc::clone(&key.selection),
        cut: Rc::clone(&key.cut),
        dragging: Rc::clone(&key.dragging),
        thumbnails: key.thumbnails.clone(),
    };
    let rows = here_column_rows(
        row_ctx,
        StripRowStyle {
            icon_size: key.list_zoom.clamp(16, 64) as f32,
            thumbnails: crate::prefs::thumbnails_for(&key.location),
            show_tags: crate::prefs::use_tags(),
            sel_mode: key.sel_mode,
            is_network_page: key.location == Location::Network,
        },
    )
    .on_band(move |band| Message::BandSelect(win_id, pane_idx, band.into()))
    .on_step(cursor, move |to, keys| {
        Message::Step(win_id, pane_idx, to, keys)
    })
    .on_key(move |keystroke| {
        here_column_key(win_id, pane_idx, out.as_ref(), into.as_ref(), keystroke)
    });
    let rows = if key.is_active && !key.search_open {
        rows.autofocus()
    } else {
        rows
    };
    let rows = match cursor {
        Some(at) if !key.suppress_scroll_into_view => rows.scroll_into_view(at, at, key.stepped),
        _ => rows,
    };
    strip_scroll(
        rows.key(pane_focus_key(win_id, pane_idx)),
        chrome,
        key.filter_clearance,
        Some((key.restore_scroll_y, key.restore_gen)),
        move |offset| Message::PaneScrolled(win_id, pane_idx, offset),
    )
    .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
    .key((
        "strip-here",
        key.pane_id,
        key.listed_at.clone(),
        key.has_search_results,
    ))
}
