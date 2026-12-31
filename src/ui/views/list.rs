//! List and tree-table view columns, cells, rows, and keyboard handling.

use super::FileMarks;
use super::NAME_LEAST;
use super::PaneChrome;
use super::STAR_ROOM;
use super::chrome::search_filter_clearance;
use super::drop_highlight;
use super::entry_opacity;
use super::file_drag_event_lazy;
use super::file_icon;
use super::files_key;
use super::grid::attach_draggable_files;
use super::grid::drag_uris_for;
use super::in_pane;
use super::list_row_height;
use super::list_row_spacing;
use super::protocol_sticker;
use super::strip::emblems;
use super::strip::tag_dot_row;
use super::takes_files;
use super::view_thumbnail;
use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::location::Location;
use crate::tr;
use crate::ui::drag;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::WindowId;
use meridian_style::DIM;
use meridian_toolkit::Align;
use meridian_toolkit::Keystroke;
use meridian_toolkit::Keysym;
use meridian_toolkit::Role;
use meridian_toolkit::Selection;
use meridian_toolkit::Sorted;
use meridian_toolkit::Spring;
use meridian_toolkit::TableColumn;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::WidgetMotion;
use meridian_toolkit::check;
use meridian_toolkit::empty;
use meridian_toolkit::icon;
use meridian_toolkit::icon_button;
use meridian_toolkit::label;
use meridian_toolkit::memo;
use meridian_toolkit::overlay;
use meridian_toolkit::paint;
use meridian_toolkit::row;
use meridian_toolkit::table;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

struct ListKey {
    win_id: WindowId,
    pane_idx: usize,
    pane_id: u64,
    is_active: bool,
    location: Location,
    listed_at: Option<Location>,
    entries: Rc<Vec<FileEntry>>,
    depths: Option<Rc<Vec<usize>>>,
    has_search_results: bool,
    search_open: bool,
    filter_clearance: f32,
    top_clearance: f32,
    bottom_clearance: f32,
    unfolds: bool,
    selection: Rc<Selection>,
    sel_mode: bool,
    sort_key: SortKey,
    sort_reversed: bool,
    list_zoom: u32,
    expanded_dirs: Rc<HashSet<PathBuf>>,
    column_widths: Rc<HashMap<&'static str, f32>>,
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

impl PartialEq for ListKey {
    fn eq(&self, other: &Self) -> bool {
        self.win_id == other.win_id
            && self.pane_idx == other.pane_idx
            && self.pane_id == other.pane_id
            && self.is_active == other.is_active
            && self.location == other.location
            && self.listed_at == other.listed_at
            && Rc::ptr_eq(&self.entries, &other.entries)
            && match (&self.depths, &other.depths) {
                (None, None) => true,
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                _ => false,
            }
            && self.has_search_results == other.has_search_results
            && self.search_open == other.search_open
            && self.filter_clearance.to_bits() == other.filter_clearance.to_bits()
            && self.top_clearance.to_bits() == other.top_clearance.to_bits()
            && self.bottom_clearance.to_bits() == other.bottom_clearance.to_bits()
            && self.unfolds == other.unfolds
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.sel_mode == other.sel_mode
            && self.sort_key == other.sort_key
            && self.sort_reversed == other.sort_reversed
            && self.list_zoom == other.list_zoom
            && Rc::ptr_eq(&self.expanded_dirs, &other.expanded_dirs)
            && Rc::ptr_eq(&self.column_widths, &other.column_widths)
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

pub(super) fn build_list(
    win_id: WindowId,
    pane_idx: usize,
    is_active: bool,
    pane: &PaneState,
    marks: FileMarks<'_>,
    chrome: PaneChrome,
) -> View<Message> {
    let key = ListKey {
        win_id,
        pane_idx,
        pane_id: pane.id,
        is_active,
        location: pane.location.clone(),
        listed_at: pane.listed_at.clone(),
        entries: pane.visible_entries_rc(),
        depths: if pane.search_results.is_some() {
            None
        } else {
            Some(Rc::clone(&pane.tree_depths))
        },
        has_search_results: pane.search_results.is_some(),
        search_open: pane.search_open,
        filter_clearance: search_filter_clearance(pane),
        top_clearance: chrome.top,
        bottom_clearance: chrome.bottom,
        unfolds: pane.unfolds(),
        selection: Rc::clone(&pane.selection),
        sel_mode: pane.selection_mode,
        sort_key: pane.sort_key,
        sort_reversed: pane.sort_reversed,
        list_zoom: pane.list_zoom,
        expanded_dirs: Rc::clone(&pane.expanded_dirs),
        column_widths: Rc::clone(&pane.column_widths),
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
    memo(key, render_list).expand()
}

struct ListColumns {
    columns: Vec<TableColumn<Message>>,
    widths: Rc<[f32]>,
    sort_keys: Vec<Option<SortKey>>,
    ids: Rc<[&'static str]>,
}

fn optional_column_spec(id: &str) -> (f32, Option<SortKey>) {
    match id {
        "size" => (88.0, Some(SortKey::Size)),
        "type" => (92.0, Some(SortKey::Type)),
        "modified" => (148.0, Some(SortKey::Modified)),
        "owner" | "group" => (104.0, None),
        "permissions" => (112.0, None),
        _ => (148.0, None),
    }
}

fn build_table_column(
    id: &str,
    title: String,
    width: Option<f32>,
    saved_widths: &HashMap<&'static str, f32>,
) -> (TableColumn<Message>, f32) {
    let width = width.map(|w| saved_widths.get(id).copied().unwrap_or(w));
    let align = if id == "size" {
        Align::End
    } else {
        Align::Start
    };
    let mut col = TableColumn::new(title).align(align);
    if matches!(
        id,
        "size" | "modified" | "accessed" | "created" | "trashed-on"
    ) {
        col = col.sort_desc_first();
    }
    col = match width {
        Some(w) => col.width(w),
        None => col.fill(),
    };
    if id != "star" {
        col = col.resizable();
    }
    (col, width.unwrap_or_default())
}

struct ListColumnSpec {
    id: &'static str,
    title: String,
    width: Option<f32>,
    sort: Option<SortKey>,
    shows: bool,
}

fn fixed_list_columns(has_search_results: bool, is_trash: bool) -> [ListColumnSpec; 3] {
    [
        ListColumnSpec {
            id: "location",
            title: tr!("location"),
            width: None,
            sort: None,
            shows: has_search_results,
        },
        ListColumnSpec {
            id: "trashed-from",
            title: tr!("original-location"),
            width: Some(200.0),
            sort: None,
            shows: is_trash,
        },
        ListColumnSpec {
            id: "trashed-on",
            title: tr!("trashed-on"),
            width: Some(148.0),
            sort: Some(SortKey::Trashed),
            shows: is_trash,
        },
    ]
}

fn list_columns(key: &ListKey, visible_cols: &[String]) -> ListColumns {
    let shown = |id: &str| visible_cols.iter().any(|c| c == id);
    let fixed = fixed_list_columns(key.has_search_results, key.location == Location::Trash);
    let optional = crate::format::optional_columns()
        .into_iter()
        .map(|(id, title)| {
            let (width, sort) = optional_column_spec(id);
            ListColumnSpec {
                id,
                title,
                width: Some(width),
                sort,
                shows: shown(id),
            }
        });
    let star = ListColumnSpec {
        id: "star",
        title: String::new(),
        width: Some(key.density.metrics().small_button + STAR_ROOM),
        sort: None,
        shows: shown("star"),
    };
    let mut columns = vec![TableColumn::new(tr!("name")).fill()];
    let mut widths_vec = vec![0.0f32];
    let mut sort_keys: Vec<Option<SortKey>> = vec![Some(SortKey::Name)];
    let mut col_ids: Vec<&'static str> = vec!["name"];
    for spec in fixed.into_iter().chain(optional).chain([star]) {
        if spec.shows {
            let (col, resolved_w) =
                build_table_column(spec.id, spec.title, spec.width, &key.column_widths);
            columns.push(col);
            widths_vec.push(resolved_w);
            sort_keys.push(spec.sort);
            col_ids.push(spec.id);
        }
    }
    ListColumns {
        columns,
        widths: widths_vec.into(),
        sort_keys,
        ids: col_ids.into(),
    }
}

struct ListCellCtx {
    win_id: WindowId,
    pane_idx: usize,
    entries: Rc<Vec<FileEntry>>,
    depths: Option<Rc<Vec<usize>>>,
    unfolds: bool,
    expanded: Rc<HashSet<PathBuf>>,
    selection: Rc<Selection>,
    sel_mode: bool,
    thumbnails: bool,
    thumbnail_store: crate::thumbnails::ThumbnailStore,
    show_tags: bool,
    icon_size: f32,
    expander_w: f32,
    col_ids: Rc<[&'static str]>,
    is_network_page: bool,
    clock_24h: bool,
}

impl ListCellCtx {
    fn tree_expander(&self, entry: &FileEntry) -> View<Message> {
        if !entry.is_dir {
            return empty().min_size(self.expander_w, 1.0);
        }
        let open = self.expanded.contains(&entry.path);
        let tip = if open { tr!("collapse") } else { tr!("expand") };
        overlay![
            icon("go-next-symbolic", 12.0)
                .align(Align::Center, Align::Center)
                .turn(if open { 90.0 } else { 0.0 })
                .animate(Spring::QUICK)
                .key("chevron")
        ]
        .min_size(self.expander_w, self.expander_w)
        .radius(meridian_style::control_radius(self.expander_w))
        .hover_background(paint::LIST_ROW_HOVER)
        .pressed_background(paint::LIST_ROW_PRESSED)
        .color_transition(Spring::QUICK)
        .press_scale()
        .align(Align::Center, Align::Center)
        .tooltip(tip.clone())
        .accessible_name(tip)
        .role(Role::Button)
        .on_press(Message::ToggleTreeDir(
            self.win_id,
            self.pane_idx,
            entry.path.clone(),
        ))
        .into()
    }

    fn name_cell(&self, entry: &FileEntry, at: usize) -> View<Message> {
        let depth = self
            .depths
            .as_deref()
            .and_then(|d| d.get(at).copied())
            .unwrap_or(0);
        let indent = (depth > 0).then(|| empty().min_size(depth as f32 * self.expander_w, 1.0));
        let expander = self.unfolds.then(|| self.tree_expander(entry));
        let check_box = self.sel_mode.then(|| check(self.selection.is_chosen(at)));
        let thumb = view_thumbnail(entry, at, self.thumbnails, &self.thumbnail_store);
        let thumb_or_icon = file_icon(entry, thumb.as_deref(), self.icon_size, 4.0)
            .align(Align::Center, Align::Center);
        let tag_dots = self.show_tags.then(|| tag_dot_row(entry, 3)).flatten();
        let proto_tag = self
            .is_network_page
            .then_some(entry.protocol_tag.as_deref())
            .flatten()
            .map(protocol_sticker);
        row![
            ..indent,
            ..expander,
            ..check_box,
            thumb_or_icon,
            label(entry.display_name.clone())
                .ellipsize_in_middle()
                .align(Align::Start, Align::Center),
            ..proto_tag,
            ..emblems(entry)
                .into_iter()
                .map(|emblem| emblem.align(Align::Center, Align::Center)),
            empty().expand_width(),
            ..tag_dots,
        ]
        .spacing(8.0)
        .align(Align::Fill, Align::Center)
        .into()
    }

    fn star_cell(&self, entry: &FileEntry) -> View<Message> {
        let name = if entry.is_starred {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        };
        icon_button(name, tr!("favorite"))
            .flat()
            .small()
            .opacity(if entry.is_starred { 1.0 } else { 0.35 })
            .on_press(Message::ToggleStar(self.win_id, entry.path.clone()))
            .into()
    }

    fn cell(&self, at: usize, col_idx: usize) -> View<Message> {
        let entry = &self.entries[at];
        let col_id = self.col_ids.get(col_idx).copied().unwrap_or("name");
        match col_id {
            "name" => self.name_cell(entry, at),
            "location" => dim(entry
                .path
                .parent()
                .map(crate::format::folder_shown)
                .unwrap_or_default())
            .ellipsize_in_middle()
            .into(),
            "trashed-from" => dim(entry
                .trash_original
                .as_deref()
                .and_then(std::path::Path::parent)
                .map(crate::format::folder_shown)
                .unwrap_or_default())
            .ellipsize_in_middle()
            .into(),
            "trashed-on" => dim(date(entry.trash_deleted.as_ref(), self.clock_24h)).into(),
            "size" if entry.is_dir => match entry.item_count {
                Some(n) => dim(crate::format::format_item_count(n)).into(),
                None => dim("—".into()).into(),
            },
            "size" => dim(crate::prefs::size(entry.size)).into(),
            "type" => dim(entry.short_type())
                .tooltip(entry.type_description())
                .into(),
            "modified" => dim(date(entry.modified.as_ref(), self.clock_24h)).into(),
            "accessed" => dim(date(entry.accessed.as_ref(), self.clock_24h)).into(),
            "created" => dim(date(entry.created.as_ref(), self.clock_24h)).into(),
            "owner" => dim(entry.owner_name()).into(),
            "group" => dim(entry.group_name()).into(),
            "permissions" => dim(entry.permissions_string()).into(),
            "star" => self.star_cell(entry),
            _ => empty(),
        }
    }
}

pub(super) struct RowInteractionCtx {
    pub(super) win_id: WindowId,
    pub(super) pane_idx: usize,
    pub(super) entries: Rc<Vec<FileEntry>>,
    pub(super) selection: Rc<Selection>,
    pub(super) cut: Rc<HashSet<String>>,
    pub(super) dragging: Rc<HashSet<String>>,
    pub(super) thumbnails: crate::thumbnails::ThumbnailStore,
}

pub(super) fn decorate_file_row(
    row: View<Message>,
    ctx: &RowInteractionCtx,
    at: usize,
    entry: &FileEntry,
) -> View<Message> {
    let win_id = ctx.win_id;
    let pane_idx = ctx.pane_idx;
    let gathered = if ctx.selection.is_chosen(at) && !ctx.selection.is_empty() {
        ctx.selection.len()
    } else {
        1
    };
    let event_entries = Rc::clone(&ctx.entries);
    let event_selection = Rc::clone(&ctx.selection);
    let carry_entries = Rc::clone(&ctx.entries);
    let carry_selection = Rc::clone(&ctx.selection);
    let drag_entries = Rc::clone(&ctx.entries);
    let drag_selection = Rc::clone(&ctx.selection);
    let drag_thumbs = ctx.thumbnails.clone();
    let row = row
        .on_key(move |keystroke| row_open_key(win_id, keystroke))
        .on_secondary_press(move |x, y| Message::OpenItemMenu(win_id, pane_idx, at, (x, y), false))
        .on_finger_menu(move |x, y| Message::OpenItemMenu(win_id, pane_idx, at, (x, y), true))
        .on_drag(move |drag| {
            file_drag_event_lazy(win_id, &drag, || {
                drag_uris_for(&event_entries, &event_selection, at).into()
            })
        });
    let mut row = attach_draggable_files(
        row,
        move || drag_uris_for(&carry_entries, &carry_selection, at),
        move |preview| {
            drag::row_drag_preview(
                &drag_entries,
                at,
                &drag_selection,
                &drag_thumbs,
                preview,
                gathered,
            )
        },
    )
    .accessible_name(entry.display_name.clone());
    if let Some(target) = entry.target_location() {
        row = row.on_middle_press(Message::NewTab(win_id, Some(target.clone())));
        if entry.target_uri.is_none() {
            let opens = Message::Navigate(win_id, pane_idx, target.clone());
            row = drop_highlight(takes_files(row, win_id, target, Some(opens)));
        }
    }
    if let Some(opacity) = entry_opacity(&ctx.cut, &ctx.dragging, entry) {
        row = row.opacity(opacity);
    }
    row.key(list_row_key(win_id, pane_idx, &entry.path))
}

fn row_open_key(win_id: WindowId, keystroke: &Keystroke) -> Option<Message> {
    let keys = keystroke.modifiers;
    let plain = keystroke.pressed
        && !keystroke.repeat
        && !keys.control
        && !keys.alt
        && !keys.logo
        && !keys.shift;
    (plain
        && matches!(
            keystroke.keysym,
            Keysym::Return | Keysym::KP_Enter | Keysym::ISO_Enter
        ))
    .then_some(Message::OpenSelected(win_id))
}

fn list_key_message(
    win_id: WindowId,
    pane_idx: usize,
    unfolds: bool,
    keystroke: &Keystroke,
) -> Option<Message> {
    let keys = keystroke.modifiers;
    let bare = keystroke.pressed && !keys.control && !keys.alt && !keys.logo;
    match keystroke.keysym {
        Keysym::Right | Keysym::plus | Keysym::KP_Add if bare && unfolds => {
            Some(Message::UnfoldAtCursor(win_id, pane_idx, true))
        }
        Keysym::Left | Keysym::minus | Keysym::KP_Subtract if bare && unfolds => {
            Some(Message::UnfoldAtCursor(win_id, pane_idx, false))
        }
        _ => files_key(win_id, keystroke),
    }
}

fn active_sort(sort_keys: &[Option<SortKey>], key: &ListKey) -> Option<Sorted> {
    sort_keys
        .iter()
        .position(|k| *k == Some(key.sort_key))
        .map(|column| Sorted {
            column,
            ascending: !key.sort_reversed,
        })
}

fn build_list_table(
    key: &ListKey,
    cols: ListColumns,
    cell_ctx: ListCellCtx,
    row_ctx: RowInteractionCtx,
    cursor: Option<usize>,
) -> View<Message> {
    let (win_id, pane_idx) = (key.win_id, key.pane_idx);
    let sorted = active_sort(&cols.sort_keys, key);
    let (sort_keys, resized_ids, widths) = (cols.sort_keys, cols.ids, cols.widths);
    let icon_size = key.list_zoom.clamp(16, 64) as f32;
    let chosen = Rc::clone(&key.selection);
    let tbl = table(cols.columns, key.entries.len(), move |at, col_idx| {
        cell_ctx.cell(at, col_idx)
    })
    .sorted(sorted, move |s| {
        sort_keys
            .get(s.column)
            .and_then(|k| *k)
            .map_or(Message::Noop, |sort| {
                in_pane(
                    win_id,
                    pane_idx,
                    Message::SetSort(win_id, sort, !s.ascending),
                )
            })
    })
    .on_press(move |at, keys| Message::ItemClick(win_id, pane_idx, at, keys))
    .row_selected(move |at| chosen.is_chosen(at))
    .each_row(move |at, row| match row_ctx.entries.get(at) {
        Some(entry) => decorate_file_row(row, &row_ctx, at, entry),
        None => row,
    })
    .row_height(list_row_height(icon_size))
    .row_spacing(list_row_spacing())
    .washed()
    .fill_min_width(NAME_LEAST)
    .top_clearance(key.top_clearance + key.filter_clearance)
    .scroll_insets(0.0, 8.0 + key.bottom_clearance)
    .on_resize(move |resize| {
        let at = resize.column;
        Message::ColumnResize(
            win_id,
            pane_idx,
            resized_ids[at],
            widths[at],
            resize.wider,
            resize.ended,
        )
    })
    .on_band(move |band| Message::BandSelect(win_id, pane_idx, band.into()))
    .on_scrolled_bounds(move |bounds| Message::PaneScrolled(win_id, pane_idx, bounds.offset))
    .on_step(cursor, move |to, keys| {
        Message::Step(win_id, pane_idx, to, keys)
    });
    let tbl = if key.restore_gen > 0 && key.restore_scroll_y > 0.0 {
        tbl.scroll_to(key.restore_scroll_y, key.restore_gen)
    } else {
        tbl
    };
    let tbl = if key.is_active && !key.search_open {
        tbl.autofocus()
    } else {
        tbl
    };
    let tbl: View<Message> = match cursor {
        Some(at) if !key.suppress_scroll_into_view => {
            tbl.scroll_into_view(at, at, key.stepped).into()
        }
        _ => tbl.into(),
    };
    tbl.key(list_table_key(
        key.pane_id,
        key.listed_at.clone(),
        key.has_search_results,
    ))
}

fn render_list(key: &ListKey) -> View<Message> {
    let win_id = key.win_id;
    let pane_idx = key.pane_idx;
    let entries = Rc::clone(&key.entries);
    let (visible_cols, show_tags) =
        crate::prefs::with_views(|v| (v.visible_columns.clone(), v.use_tags));
    let cols = list_columns(key, &visible_cols);
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|cursor| entries.iter().position(|entry| &entry.path == cursor));
    let cell_ctx = ListCellCtx {
        win_id,
        pane_idx,
        entries: Rc::clone(&entries),
        depths: key.depths.as_ref().map(Rc::clone),
        unfolds: key.unfolds && !key.search_open,
        expanded: Rc::clone(&key.expanded_dirs),
        selection: Rc::clone(&key.selection),
        sel_mode: key.sel_mode,
        thumbnails: crate::prefs::thumbnails_for(&key.location),
        thumbnail_store: key.thumbnails.clone(),
        show_tags,
        icon_size: key.list_zoom.clamp(16, 64) as f32,
        expander_w: key.density.metrics().small_button,
        col_ids: Rc::clone(&cols.ids),
        is_network_page: key.location == Location::Network,
        clock_24h: key.clock_24h,
    };
    let row_ctx = RowInteractionCtx {
        win_id,
        pane_idx,
        entries: Rc::clone(&entries),
        selection: Rc::clone(&key.selection),
        cut: Rc::clone(&key.cut),
        dragging: Rc::clone(&key.dragging),
        thumbnails: key.thumbnails.clone(),
    };
    let unfolds = key.unfolds;
    let tbl = build_list_table(key, cols, cell_ctx, row_ctx, cursor)
        .on_key(move |keystroke| list_key_message(win_id, pane_idx, unfolds, keystroke));
    overlay![tbl]
        .expand()
        .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, pane_idx, (x, y)))
        .into()
}

/// Text in a list's column beside the name, dimmed.
fn dim(text: String) -> meridian_toolkit::Label<Message> {
    label(text).opacity(DIM).ellipsize()
}

pub(super) fn date(at: Option<&jiff::Timestamp>, clock_24h: bool) -> String {
    at.map(|ts| crate::prefs::date(ts, clock_24h))
        .unwrap_or_default()
}

pub(crate) fn list_table_key(
    pane_id: u64,
    listed_at: Option<Location>,
    has_search_results: bool,
) -> (&'static str, u64, Option<Location>, bool) {
    ("list-table", pane_id, listed_at, has_search_results)
}

/// The key of a list view row, scoped to its window and pane so focus requests hit the right pane.
pub(crate) fn list_row_key(
    win_id: WindowId,
    pane_idx: usize,
    path: &Path,
) -> (&'static str, WindowId, usize, PathBuf) {
    ("list-row", win_id, pane_idx, path.to_path_buf())
}
