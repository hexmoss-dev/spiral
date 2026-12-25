//! Chooser grid, list, and Computer view builders.

use super::ChooserSession;
use super::LOCATION_WIDTH;
use super::Message;
use super::Shown;
use super::chrome::chooser_files_key;
use crate::disks::DiskDevice;
use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::enums::ViewMode;
use crate::location::Location;
use crate::tr;
use meridian_style::DIM;
use meridian_toolkit::Align;
use meridian_toolkit::Axis;
use meridian_toolkit::Font;
use meridian_toolkit::Insets;
use meridian_toolkit::Selection;
use meridian_toolkit::Sorted;
use meridian_toolkit::TableColumn;
use meridian_toolkit::View;
use meridian_toolkit::Widget;
use meridian_toolkit::WidgetAccess;
use meridian_toolkit::WidgetInput;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::WidgetLook;
use meridian_toolkit::check;
use meridian_toolkit::column;
use meridian_toolkit::empty;
use meridian_toolkit::empty_state;
use meridian_toolkit::label;
use meridian_toolkit::lazy_grid;
use meridian_toolkit::memo;
use meridian_toolkit::overlay;
use meridian_toolkit::row;
use meridian_toolkit::scroll;
use meridian_toolkit::spinner;
use meridian_toolkit::table;
use std::path::PathBuf;
use std::rc::Rc;

#[derive(Clone, Copy)]
struct ChooserGridStyle {
    id: u64,
    zoom: f32,
    cell_width: f32,
    tile_pad: f32,
    is_network: bool,
    thumbnails: bool,
    multiple: bool,
    sel_mode: bool,
}

fn chooser_grid_tile(
    entry: &FileEntry,
    idx: usize,
    chosen: bool,
    style: ChooserGridStyle,
    thumbnails: &crate::thumbnails::ThumbnailStore,
) -> View<Message> {
    let thumb = style
        .thumbnails
        .then(|| thumbnails.thumbnail_for(entry))
        .flatten();
    if style.thumbnails && thumb.is_none() {
        crate::thumbnails::want(entry, idx);
    }
    let ic: View<Message> = crate::ui::views::file_icon(entry, thumb.as_deref(), style.zoom, 8.0);
    let proto = style
        .is_network
        .then_some(entry.protocol_tag.as_deref())
        .flatten()
        .map(|tag| {
            crate::ui::views::protocol_sticker(tag)
                .align(Align::End, Align::End)
                .margin(Insets::all(2.0))
        });
    let icon_box = overlay![ic.align(Align::Center, Align::Center), ..proto]
        .min_size(style.zoom, style.zoom)
        .max_width(style.zoom)
        .max_height(style.zoom);
    let check_badge = style.sel_mode.then(|| {
        check(chosen)
            .align(Align::End, Align::Start)
            .margin(Insets::all(6.0))
    });
    let id = style.id;
    let tile = crate::ui::views::washed_tile(
        overlay![
            column![
                icon_box.align(Align::Center, Align::Start),
                label(entry.display_name.clone())
                    .ellipsize_in_middle()
                    .max_lines(2)
                    .centered()
                    .max_text_width(style.cell_width - 2.0 * style.tile_pad)
                    .align(Align::Center, Align::Start),
            ]
            .spacing(6.0)
            .margin(Insets::all(style.tile_pad)),
            ..check_badge,
        ]
        .radius(10.0)
        .selected(chosen),
        chosen,
    )
    .on_press_with(move |keys| Message::ItemClick(id, idx, keys));
    let tile = if style.multiple {
        tile.on_finger_menu(move |_, _| Message::EnterSelectionMode(id, idx))
    } else {
        tile
    };
    tile.key(entry.path.clone()).into()
}

struct ChooserGridKey {
    id: u64,
    location: Location,
    search_open: bool,
    visible: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    cursor: Option<PathBuf>,
    stepped: u64,
    grid_zoom: u32,
    multiple: bool,
    sel_mode: bool,
    body_top: f32,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
}

impl PartialEq for ChooserGridKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.location == other.location
            && self.search_open == other.search_open
            && Rc::ptr_eq(&self.visible, &other.visible)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && self.grid_zoom == other.grid_zoom
            && self.multiple == other.multiple
            && self.sel_mode == other.sel_mode
            && self.body_top.to_bits() == other.body_top.to_bits()
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
    }
}

fn render_chooser_grid(key: &ChooserGridKey) -> View<Message> {
    let id = key.id;
    let visible = Rc::clone(&key.visible);
    let sel = Rc::clone(&key.selection);
    let thumbs = key.thumbnails.clone();
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|c| visible.iter().position(|e| &e.path == c));
    #[expect(clippy::cast_precision_loss, reason = "an icon size")]
    let zoom = key.grid_zoom as f32;
    let cell = crate::ui::views::grid::grid_cell(zoom, 0.0);
    let spacing = crate::ui::views::grid_spacing();
    let style = ChooserGridStyle {
        id,
        zoom,
        cell_width: cell.0,
        tile_pad: crate::ui::views::grid_tile_padding(),
        is_network: key.location == Location::Network,
        thumbnails: crate::prefs::thumbnails_for(&key.location),
        multiple: key.multiple,
        sel_mode: key.sel_mode,
    };
    let grid = lazy_grid(4, visible.len(), cell, move |idx| {
        chooser_grid_tile(&visible[idx], idx, sel.is_chosen(idx), style, &thumbs)
    })
    .spacing(spacing)
    .fit_columns(1, 16)
    .on_band(move |band| Message::BandSelect(id, band.into()))
    .on_step(cursor, move |to, keys| Message::Step(id, to, keys))
    .on_key(move |keystroke| chooser_files_key(id, keystroke));
    let grid = if key.search_open {
        grid
    } else {
        grid.autofocus()
    };
    let grid = match cursor {
        Some(at) => grid.scroll_into_view(at, at, key.stepped),
        None => grid,
    };
    scroll(Axis::Down, grid.margin(Insets::all(spacing)))
        .scroll_insets(key.body_top, 0.0)
        .expand()
        .into()
}

fn chooser_grid(
    s: &ChooserSession,
    visible: Rc<Vec<FileEntry>>,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    multiple: bool,
    sel_mode: bool,
    body_top: f32,
) -> View<Message> {
    let key = ChooserGridKey {
        id: s.id,
        location: s.location.clone(),
        search_open: s.search_open,
        visible,
        selection: Rc::clone(&s.selection),
        cursor: s.cursor.clone(),
        stepped: s.stepped,
        grid_zoom: s.grid_zoom,
        multiple,
        sel_mode,
        body_top,
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: s.thumb_gen,
        thumbnails: thumbnails.clone(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_chooser_grid).expand()
}

#[derive(Clone, Copy)]
struct ChooserListStyle {
    sel_mode: bool,
    thumbnails: bool,
    icon_size: f32,
    is_network: bool,
    clock_24h: bool,
}

fn chooser_list_cell(
    e: &FileEntry,
    kind: Shown,
    row_chosen: bool,
    row_idx: usize,
    style: ChooserListStyle,
    thumbnails: &crate::thumbnails::ThumbnailStore,
) -> View<Message> {
    match kind {
        Shown::Name => row![
            ..style.sel_mode.then(|| check(row_chosen)),
            {
                let thumb = style
                    .thumbnails
                    .then(|| thumbnails.thumbnail_for(e))
                    .flatten();
                if style.thumbnails && thumb.is_none() {
                    crate::thumbnails::want(e, row_idx);
                }
                crate::ui::views::file_icon(e, thumb.as_deref(), style.icon_size, 4.0)
                    .align(Align::Center, Align::Center)
            },
            label(e.display_name.clone()).ellipsize_in_middle(),
            ..style
                .is_network
                .then_some(e.protocol_tag.as_deref())
                .flatten()
                .map(crate::ui::views::protocol_sticker::<Message>),
            empty().expand_width(),
        ]
        .spacing(8.0)
        .into(),
        Shown::Location => label(
            e.path
                .parent()
                .map(crate::format::folder_shown)
                .unwrap_or_default(),
        )
        .font(Font::SMALL)
        .opacity(DIM)
        .ellipsize_in_middle()
        .align(Align::Start, Align::Center)
        .into(),
        Shown::Size => label(if e.is_dir {
            "—".into()
        } else {
            crate::prefs::size(e.size)
        })
        .font(Font::SMALL)
        .opacity(DIM)
        .into(),
        Shown::Modified => label(
            e.modified
                .as_ref()
                .map(|ts| crate::prefs::date(ts, style.clock_24h))
                .unwrap_or_default(),
        )
        .font(Font::SMALL)
        .opacity(DIM)
        .into(),
    }
}

fn chooser_list_columns(searched: bool) -> (Vec<TableColumn<Message>>, Rc<[Shown]>) {
    let column = |title, width: Option<f32>, align| {
        let col = TableColumn::new(title).align(align);
        match width {
            Some(w) => col.width(w),
            None => col.fill(),
        }
    };
    let mut cols = vec![column(tr!("name"), None, Align::Start)];
    let mut kinds = vec![Shown::Name];
    if searched {
        cols.push(column(tr!("location"), Some(LOCATION_WIDTH), Align::Start));
        kinds.push(Shown::Location);
    }
    cols.push(column(tr!("size"), Some(96.0), Align::End));
    cols.push(column(tr!("modified"), Some(128.0), Align::Start));
    kinds.extend([Shown::Size, Shown::Modified]);
    (cols, kinds.into())
}

struct ChooserListKey {
    id: u64,
    location: Location,
    searched: bool,
    search_open: bool,
    visible: Rc<Vec<FileEntry>>,
    selection: Rc<Selection>,
    cursor: Option<PathBuf>,
    stepped: u64,
    sort_key: SortKey,
    sort_reversed: bool,
    list_zoom: u32,
    multiple: bool,
    sel_mode: bool,
    clock_24h: bool,
    body_top: f32,
    prefs_gen: u64,
    icon_gen: u64,
    thumb_gen: u64,
    thumbnails: crate::thumbnails::ThumbnailStore,
    density: meridian_toolkit::Density,
}

impl PartialEq for ChooserListKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.location == other.location
            && self.searched == other.searched
            && self.search_open == other.search_open
            && Rc::ptr_eq(&self.visible, &other.visible)
            && Rc::ptr_eq(&self.selection, &other.selection)
            && self.cursor == other.cursor
            && self.stepped == other.stepped
            && self.sort_key == other.sort_key
            && self.sort_reversed == other.sort_reversed
            && self.list_zoom == other.list_zoom
            && self.multiple == other.multiple
            && self.sel_mode == other.sel_mode
            && self.clock_24h == other.clock_24h
            && self.body_top.to_bits() == other.body_top.to_bits()
            && self.prefs_gen == other.prefs_gen
            && self.icon_gen == other.icon_gen
            && self.thumb_gen == other.thumb_gen
            && self.density == other.density
    }
}

fn render_chooser_list(key: &ChooserListKey) -> View<Message> {
    let id = key.id;
    let visible = Rc::clone(&key.visible);
    let cursor = key
        .cursor
        .as_ref()
        .and_then(|c| visible.iter().position(|e| &e.path == c));
    #[expect(clippy::cast_precision_loss, reason = "an icon size")]
    let icon_size = key.list_zoom.clamp(16, 64) as f32;
    let (cols, kinds) = chooser_list_columns(key.searched);
    let sel = Rc::clone(&key.selection);
    let row_sel = Rc::clone(&sel);
    let vis_cell = Rc::clone(&visible);
    let thumbs = key.thumbnails.clone();
    let sorted_by = |kind| kinds.iter().position(|&k| k == kind).unwrap_or(0);
    let sorted = Some(Sorted {
        column: match key.sort_key {
            SortKey::Size => sorted_by(Shown::Size),
            SortKey::Modified => sorted_by(Shown::Modified),
            _ => 0,
        },
        ascending: !key.sort_reversed,
    });
    let sorting = Rc::clone(&kinds);
    let style = ChooserListStyle {
        sel_mode: key.sel_mode,
        thumbnails: crate::prefs::thumbnails_for(&key.location),
        icon_size,
        is_network: key.location == Location::Network,
        clock_24h: key.clock_24h,
    };
    let multiple = key.multiple;
    let tbl = table(cols, visible.len(), move |row_idx, col_idx| {
        let e = &vis_cell[row_idx];
        let kind = kinds.get(col_idx).copied().unwrap_or(Shown::Name);
        chooser_list_cell(e, kind, row_sel.is_chosen(row_idx), row_idx, style, &thumbs)
    })
    .sorted(sorted, move |st| {
        let key = match sorting.get(st.column) {
            Some(Shown::Size) => SortKey::Size,
            Some(Shown::Modified) => SortKey::Modified,
            _ => SortKey::Name,
        };
        Message::SetSort(id, key, !st.ascending)
    })
    .on_press(move |idx, keys| Message::ItemClick(id, idx, keys))
    .row_selected(move |idx| sel.is_chosen(idx))
    .each_row(move |idx, row| {
        if multiple {
            row.on_finger_menu(move |_, _| Message::EnterSelectionMode(id, idx))
        } else {
            row
        }
    })
    .row_height(crate::ui::views::list_row_height(icon_size))
    .row_spacing(crate::ui::views::list_row_spacing())
    .washed()
    .top_clearance(key.body_top)
    .scroll_insets(0.0, 8.0)
    .on_band(move |band| Message::BandSelect(id, band.into()))
    .on_step(cursor, move |to, keys| Message::Step(id, to, keys));
    let tbl = if key.search_open {
        tbl
    } else {
        tbl.autofocus()
    };
    let tbl = match cursor {
        Some(at) => tbl.scroll_into_view(at, at, key.stepped),
        None => tbl,
    };
    View::from(tbl).on_key(move |keystroke| chooser_files_key(id, keystroke))
}

fn chooser_list(
    s: &ChooserSession,
    visible: Rc<Vec<FileEntry>>,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    multiple: bool,
    sel_mode: bool,
    clock_24h: bool,
    body_top: f32,
) -> View<Message> {
    let key = ChooserListKey {
        id: s.id,
        location: s.location.clone(),
        searched: s.search_results.is_some(),
        search_open: s.search_open,
        visible,
        selection: Rc::clone(&s.selection),
        cursor: s.cursor.clone(),
        stepped: s.stepped,
        sort_key: s.sort_key,
        sort_reversed: s.sort_reversed,
        list_zoom: s.list_zoom,
        multiple,
        sel_mode,
        clock_24h,
        body_top,
        prefs_gen: crate::prefs::generation(),
        icon_gen: crate::custom_icon::generation(),
        thumb_gen: s.thumb_gen,
        thumbnails: thumbnails.clone(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_chooser_list).expand()
}

struct ChooserComputerKey {
    id: u64,
    list_mode: bool,
    compact_pane: bool,
    body_top: f32,
    devices: Rc<Vec<DiskDevice>>,
    prefs_gen: u64,
    density: meridian_toolkit::Density,
}

impl PartialEq for ChooserComputerKey {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.list_mode == other.list_mode
            && self.compact_pane == other.compact_pane
            && self.body_top.to_bits() == other.body_top.to_bits()
            && Rc::ptr_eq(&self.devices, &other.devices)
            && self.prefs_gen == other.prefs_gen
            && self.density == other.density
    }
}

fn render_chooser_computer(key: &ChooserComputerKey) -> View<Message> {
    let id = key.id;
    let actions = crate::ui::views::computer::ComputerActions {
        activate: Rc::new(move |dev: &DiskDevice| {
            Message::ActivateDevice(id, Box::new(dev.clone()))
        }),
        open_new_tab: None,
        eject: Some(Rc::new(move |dev: &DiskDevice| {
            Message::EjectDevice(id, Box::new(dev.clone()))
        })),
        menu: None,
        show_hidden: None,
        on_drop: None,
        ask_drop: false,
        connect_server: Some(Message::OpenConnectServer(id)),
        busy_devices: Rc::default(),
    };
    let pane_width = key
        .compact_pane
        .then_some(crate::ui::views::computer::COMPUTER_GRID_MIN_WIDTH - 1.0);
    crate::ui::views::computer::computer_page(
        key.devices.as_slice(),
        key.list_mode,
        pane_width,
        crate::ui::views::PaneChrome {
            top: key.body_top,
            bottom: 0.0,
        },
        &actions,
    )
}

fn chooser_computer_area(
    s: &ChooserSession,
    devices: &Rc<Vec<DiskDevice>>,
    body_top: f32,
) -> View<Message> {
    let key = ChooserComputerKey {
        id: s.id,
        list_mode: s.view_mode == ViewMode::List,
        compact_pane: s.computer_compact(),
        body_top,
        devices: Rc::clone(devices),
        prefs_gen: crate::prefs::generation(),
        density: meridian_toolkit::density(),
    };
    memo(key, render_chooser_computer).expand()
}

pub(super) fn chooser_list_area(
    s: &ChooserSession,
    devices: &Rc<Vec<DiskDevice>>,
    thumbnails: &crate::thumbnails::ThumbnailStore,
    clock_24h: bool,
    multiple: bool,
    sel_mode: bool,
    body_top: f32,
) -> View<Message> {
    if s.location == Location::Computer {
        return chooser_computer_area(s, devices, body_top);
    }
    let id = s.id;
    let visible = s.visible_entries_rc();
    let placeholder_insets = Insets {
        top: body_top,
        ..Insets::default()
    };
    let area: View<Message> = if visible.is_empty() && s.searched() && s.searching {
        overlay![
            spinner()
                .align(Align::Center, Align::Center)
                .margin(placeholder_insets)
        ]
        .expand()
        .into()
    } else if visible.is_empty() && s.searched() {
        empty_state("system-search-symbolic", tr!("no-results-found"))
            .description(tr!("try-a-different-search-term-or"))
            .margin(placeholder_insets)
            .into()
    } else if visible.is_empty() {
        empty_state("folder-open-symbolic", tr!("folder-is-empty"))
            .margin(placeholder_insets)
            .into()
    } else if s.view_mode == ViewMode::Grid {
        chooser_grid(s, visible, thumbnails, multiple, sel_mode, body_top)
    } else {
        chooser_list(
            s, visible, thumbnails, multiple, sel_mode, clock_24h, body_top,
        )
    };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "notches of a wheel, a few at a time"
    )]
    area.on_zoom(move |steps: f32| Message::ZoomSteps(id, steps as i32))
}
