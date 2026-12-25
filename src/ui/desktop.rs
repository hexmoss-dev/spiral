//! The desktop: the files of the desktop folder, with home, the trash and
//! the drives beside them, as icons on a layer under the windows of each
//! display it is shown on, drawn and handled as the grid of a window.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use meridian_desktop::exec::uri_of_path;
use meridian_style::{DIM, Tier};
use meridian_toolkit::canvas::Filter;
use meridian_toolkit::meridian::LayerEvents;
use meridian_toolkit::surface::{
    Anchor, KeyboardInteractivity, Layer, LayerOptions, Surface, WidgetMaterial, WindowOptions,
    layer, window,
};
use meridian_toolkit::{
    Align, DIALOG_RADIUS, DragData, DragPreview, DropData, DropPhase, Font, Insets, Keystroke,
    Keysym, Spring, View, Widget, WidgetAccess, WidgetInput, WidgetLayout, WidgetLook,
    WidgetMotion, accelerator, column, empty, icon, label, overlay, paint, spinner, themed_icon,
};

use crate::config::DESKTOP_APP_ID;
use crate::desktop::displays::{Displays, Layout, Monitor};
use crate::desktop::placement::{self, Point};
use crate::desktop::positions::{Place, Positions};
use crate::desktop::specials::{ENCRYPTED_HARDDISK_ICON, ENCRYPTED_REMOVABLE_ICON, SpecialItem};
use crate::entry::FileEntry;
use crate::enums::{Alignment, Arrangement};
use crate::location::Location;
use crate::prefs::DesktopPrefs;
use crate::tr;
use crate::ui::dialogs::DesktopCard;
use crate::ui::drag::{self, PileFellow};
use crate::ui::state::{DesktopOutput, Message, PaneState, WindowId, WindowState};
use crate::ui::views::grid::{
    DragPreviewFn, GridTiles, chosen_tile, grid_cell_for, grid_tile_min_width,
};
use crate::ui::views::{
    DRAGGING, FileMarks, drop_highlight, dropped_files, file_icon, grid_tile_padding, may_truncate,
    takes_files, wallpaper_ink, wallpaper_tile,
};

/// How long files dropped from elsewhere are waited for to put them where
/// they were let go.
const EXPECTED_FOR: Duration = Duration::from_secs(30);

/// How long a pause in typing starts a name to jump to over.
const TYPE_AHEAD_PAUSE: Duration = Duration::from_millis(1000);

/// Room kept free at the edges of a display.
const EDGE: f64 = 16.0;
const DIMMED_OPACITY: f32 = 0.55;
const DIMMED_FILTER: Filter = Filter {
    blur: 0.0,
    brightness: 1.0,
    saturation: 0.0,
};

/// The desktop's own state beside its window's: the displays it is on, the
/// places shown with its files, and where its icons were left.
pub(crate) struct Desktop {
    pub(crate) win: WindowId,
    pub(crate) outputs: Vec<DesktopOutput>,
    pub(crate) displays: Displays,
    /// What `displays` knows each of `outputs` as, in their order.
    keys: Vec<String>,
    pub(crate) positions: Positions,
    pub(crate) specials: Vec<SpecialItem>,
    /// The display last pressed on, where menus and dialogs open.
    pub(crate) on: Option<String>,
    /// The places chosen with the files, by their ids.
    pub(crate) chosen: HashSet<String>,
    /// The place last pressed and when, for a second press to open it.
    pub(crate) last_click: Option<(String, Instant)>,
    /// The icon the arrow keys step from: the one they or a press last came to.
    pub(crate) cursor: Option<Place>,
    /// Letters typed in a run, and when the last was, to jump to a name.
    pub(crate) typed: (String, Option<Instant>),
    /// Where the icons being dragged were taken up: the display and the
    /// point on it.
    pub(crate) grabbed: Option<(String, (f32, f32))>,
    /// Special desktop item ids dimmed while an in-flight drag carries them.
    pub(crate) dragging_specials: HashSet<String>,
    /// Files dropped from elsewhere, to stand where they were let go once
    /// they arrive.
    expected: Vec<Expected>,
    /// The band a drag over the empty desktop draws.
    pub(crate) band: Option<Band>,
    /// What the captions under each place say, by its id, while they show.
    pub(crate) facts: HashMap<String, PlaceFacts>,
    /// Current size of the desktop's standalone Space Preview window, if resized.
    pub(crate) preview_size: Option<(f32, f32)>,
    /// Whether the wallpaper behind each output is light (true => dark ink).
    shades: HashMap<String, bool>,
    /// Last static density tier observed in `surfaces()`, kept for `update()` placement math.
    density: Cell<meridian_toolkit::Density>,
}

/// What the captions under a place are made of: its folder as a file's,
/// and for its size what the trash holds or the room left on a drive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceFacts {
    entry: Option<FileEntry>,
    size: Option<String>,
}

impl PlaceFacts {
    fn caption(&self, kind: &str, clock_24h: bool) -> Option<String> {
        let of_entry = || {
            self.entry
                .as_ref()
                .and_then(|entry| entry.caption(kind, clock_24h))
        };
        match kind {
            "size" => self.size.clone().or_else(of_entry),
            _ => of_entry(),
        }
    }
}

/// Reads what the captions under `specials` say, which takes the disk.
pub(crate) fn place_facts(specials: &[SpecialItem]) -> HashMap<String, PlaceFacts> {
    let shown = |name: &std::ffi::OsStr| !name.to_string_lossy().starts_with('.');
    specials
        .iter()
        .map(|special| {
            let path = special.location.as_ref().and_then(Location::as_path);
            let mut entry = path.and_then(|path| crate::entry::inspect_path(path, false));
            let size = if special.location == Some(Location::Trash) {
                let held: usize = (crate::trash::folders().iter())
                    .filter_map(|folder| std::fs::read_dir(folder.join("files")).ok())
                    .map(std::iter::Iterator::count)
                    .sum();
                Some(crate::format::format_item_count(held))
            } else if special.device_id.is_some() {
                path.and_then(|path| rustix::fs::statvfs(path).ok())
                    .map(|room| room.f_bavail.saturating_mul(room.f_frsize))
                    .map(|free| tr!("free-room", free = crate::prefs::size(free)))
            } else {
                if let (Some(entry), Some(path)) = (&mut entry, path) {
                    entry.item_count = std::fs::read_dir(path).ok().map(|read| {
                        read.flatten()
                            .filter(|item| shown(&item.file_name()))
                            .count()
                    });
                }
                None
            };
            (special.id.clone(), PlaceFacts { entry, size })
        })
        .collect()
}

/// A band drawn over the empty desktop of the display named `output`,
/// from where the drag came down to where it is now.
pub(crate) struct Band {
    pub(crate) output: String,
    pub(crate) from: (f32, f32),
    pub(crate) to: (f32, f32),
    /// What was chosen as it started, with Ctrl or Shift held to add to
    /// it: indices of files and ids of places.
    pub(crate) kept: (Vec<usize>, HashSet<String>),
}

/// Files dropped on a display's desktop that are on their way there.
struct Expected {
    names: Vec<String>,
    output: String,
    at: (f32, f32),
    since: Instant,
}

/// An icon of the desktop: a file of its folder, by its index among the
/// pane's, or one of the places beside them.
#[derive(Clone, Copy)]
enum Item<'a> {
    File(usize, &'a FileEntry),
    Special(&'a SpecialItem),
}

impl Item<'_> {
    fn place(&self) -> Place {
        match self {
            Self::File(_, entry) => Place::File(entry.name.clone()),
            Self::Special(special) => Place::Special(special.id.clone()),
        }
    }
}

impl Desktop {
    pub(crate) fn new(
        win: WindowId,
        outputs: Vec<DesktopOutput>,
        displays: Displays,
        positions: Positions,
    ) -> Self {
        let mut desktop = Self {
            win,
            outputs: Vec::new(),
            displays,
            keys: Vec::new(),
            positions,
            specials: Vec::new(),
            on: None,
            chosen: HashSet::new(),
            last_click: None,
            cursor: None,
            typed: (String::new(), None),
            grabbed: None,
            dragging_specials: HashSet::new(),
            expected: Vec::new(),
            band: None,
            facts: HashMap::new(),
            preview_size: None,
            shades: HashMap::new(),
            density: Cell::new(meridian_toolkit::Density::Default),
        };
        desktop.set_outputs(outputs);
        desktop
    }

    /// Updates the wallpaper brightness tracked behind `output`, using a
    /// hysteresis band (0.45..0.55) to avoid flicker. Returns whether the shade changed.
    pub(crate) fn set_behind(&mut self, output: String, light: f32) -> bool {
        let existing = self.shades.get(&output).copied();
        let current = existing.unwrap_or(false);
        let next = if light >= 0.55 {
            true
        } else if light <= 0.45 {
            false
        } else {
            current
        };
        if existing == Some(next) {
            return false;
        }
        self.shades.insert(output, next);
        true
    }

    /// Anchor point for a keyboard-invoked context menu (`Menu` / `Shift+F10`):
    /// the focused icon's center when something is selected, or the display's center.
    pub(crate) fn menu_anchor(
        &self,
        entries: &[FileEntry],
        has_selection: bool,
    ) -> Option<(f32, f32)> {
        let output = self
            .on
            .as_deref()
            .or_else(|| self.outputs.first().map(|o| o.name.as_str()))?;
        if has_selection
            && let Some(cursor) = &self.cursor
            && let Some((grid, tiles)) = self.tiles_on(entries, output)
            && let Some((_, at)) = tiles.iter().find(|(place, _)| place == cursor)
        {
            let size = grid.cell_size();
            return Some(((at.x + size.x / 2.0) as f32, (at.y + size.y / 2.0) as f32));
        }
        let shown = self.outputs.iter().find(|o| o.name == output)?;
        Some((shown.width as f32 / 2.0, shown.height as f32 / 2.0))
    }

    /// An overlay layer surface for a desktop toast so it stays visible above
    /// open windows.
    pub(crate) fn toast_surface(&self, toast: View<Message>) -> Option<Surface<Message>> {
        let output = self
            .on
            .clone()
            .filter(|name| self.outputs.iter().any(|o| o.name == *name))
            .or_else(|| self.outputs.first().map(|o| o.name.clone()))?;
        let options = LayerOptions::new()
            .layer(Layer::Overlay)
            .anchor(Anchor::Bottom)
            .margins([0, 0, 12, 0])
            .keyboard(KeyboardInteractivity::None)
            .output(output.clone())
            .namespace("spiral-desktop-toast");
        Some(layer(("desktop-toast", output), options, toast))
    }

    pub(crate) fn set_outputs(&mut self, outputs: Vec<DesktopOutput>) {
        self.outputs = outputs;
        let monitors = self.monitors();
        self.keys = self.displays.recognise(&monitors);
        self.displays.save();
    }

    fn monitors(&self) -> Vec<Monitor> {
        self.outputs
            .iter()
            .map(|output| Monitor {
                model: output.description.clone(),
                port: output.name.clone(),
            })
            .collect()
    }

    /// The icons each shown display holds, by its name.
    fn items_by_output<'a>(&'a self, entries: &'a [FileEntry]) -> HashMap<String, Vec<Item<'a>>> {
        let prefs = crate::prefs::desktop();
        let connected: Vec<(String, Point)> = self
            .keys
            .iter()
            .zip(&self.outputs)
            .map(|(key, output)| {
                (
                    key.clone(),
                    Point::new(f64::from(output.x), f64::from(output.y)),
                )
            })
            .collect();
        let chosen = (!prefs.main_display.is_empty()).then_some(prefs.main_display.as_str());
        let layout = Layout::new(&connected, chosen, prefs.every_display);
        let output_of: HashMap<&str, &str> = self
            .keys
            .iter()
            .zip(&self.outputs)
            .map(|(key, output)| (key.as_str(), output.name.as_str()))
            .collect();
        let mut by_output: HashMap<String, Vec<Item<'a>>> = layout
            .shown()
            .into_iter()
            .filter_map(|key| output_of.get(key))
            .map(|name| ((*name).to_owned(), Vec::new()))
            .collect();
        let items = self.specials.iter().map(Item::Special).chain(
            entries
                .iter()
                .enumerate()
                .map(|(at, entry)| Item::File(at, entry)),
        );
        for item in items {
            let home = self.displays.home(&item.place());
            if let Some(key) = layout.shown_on(home)
                && let Some(name) = output_of.get(key)
                && let Some(held) = by_output.get_mut(*name)
            {
                held.push(item);
            }
        }
        by_output
    }

    fn cell_size(&self, prefs: &DesktopPrefs) -> (f32, f32) {
        grid_cell_for(
            self.density.get(),
            icon_size(prefs),
            captions(prefs).len() as f32,
        )
    }

    /// A layer surface on each display the desktop is shown on, the window's
    /// menus and dialogs on the one last pressed on.
    pub(crate) fn surfaces(
        &self,
        win: &WindowState,
        overlays: Vec<View<Message>>,
        marks: FileMarks<'_>,
    ) -> Vec<Surface<Message>> {
        let prefs = crate::prefs::desktop();
        let pane = win.pane();
        let entries = pane.visible_entries_rc();
        let by_output = self.items_by_output(&entries);
        let zoom = icon_size(&prefs);
        let captions = captions(&prefs);
        let density = meridian_toolkit::density();
        self.density.set(density);
        let cell = grid_cell_for(density, zoom, captions.len() as f32);
        let chosen_alone =
            |count: usize| count == 1 && pane.selection.len() + self.chosen.len() == 1;
        let alone_file =
            (pane.selection.chosen().next()).filter(|_| chosen_alone(pane.selection.len()));
        let alone_special = (self.chosen.iter().next()).filter(|_| chosen_alone(self.chosen.len()));
        let mut tiles = GridTiles {
            win_id: win.id,
            pane_idx: 0,
            entries: Rc::clone(&entries),
            selection: Rc::clone(&pane.selection),
            sel_mode: false,
            show_tags: crate::prefs::use_tags(),
            zoom,
            captions: Rc::clone(&captions),
            cell,
            cut: Rc::clone(marks.cut),
            dragging: Rc::clone(marks.dragging),
            on_wallpaper: true,
            wallpaper_light: false,
            clock_24h: marks.clock_24h,
            alone: alone_file,
            thumbnails: crate::prefs::thumbnails_for(&pane.location),
            thumbnail_store: marks.thumbnails.clone(),
            is_network_page: false,
        };
        let shown_on = self
            .on
            .clone()
            .filter(|name| by_output.contains_key(name))
            .or_else(|| self.outputs.first().map(|output| output.name.clone()));
        let mut overlays = Some(overlays);
        let mut surfaces = Vec::new();
        for output in &self.outputs {
            let Some(items) = by_output.get(&output.name) else {
                continue;
            };
            let wallpaper_light = self.shades.get(&output.name).copied().unwrap_or(false);
            tiles.wallpaper_light = wallpaper_light;
            let (_, _, placed) = self.arranged(output, items, cell, &prefs);
            let desktop_pile =
                self.build_desktop_pile(items, &placed, pane, &entries, marks.thumbnails);
            let mut items: Vec<_> = items.iter().collect();
            // The one chosen alone last, drawn over those under it.
            items.sort_by_key(|item| match item {
                Item::File(idx, _) => alone_file == Some(*idx),
                Item::Special(special) => alone_special == Some(&special.id),
            });
            let icons = items.into_iter().map(|item| {
                self.placed_icon_view(
                    win.id,
                    item,
                    &placed,
                    &tiles,
                    alone_special,
                    wallpaper_light,
                    zoom,
                    cell,
                    &captions,
                    marks.clock_24h,
                    desktop_pile.as_ref(),
                )
            });
            let over = if shown_on.as_deref() == Some(output.name.as_str()) {
                overlays.take().unwrap_or_default()
            } else {
                Vec::new()
            };
            surfaces.push(self.output_layer_surface(win.id, pane, output, icons, over));
        }
        surfaces
    }

    fn output_layer_surface(
        &self,
        win_id: WindowId,
        pane: &PaneState,
        output: &DesktopOutput,
        icons: impl IntoIterator<Item = View<Message>>,
        over: Vec<View<Message>>,
    ) -> Surface<Message> {
        let dir = pane.location.clone();
        let background = empty()
            .expand()
            .on_drag(move |drag| Message::DesktopBand(win_id, drag.into()))
            .on_press(Message::ClearSelection(win_id))
            .on_secondary_press(move |x, y| Message::OpenBgMenu(win_id, 0, (x, y)))
            .on_drop(move |ev| match (&ev.phase, &ev.carried) {
                (DropPhase::Over, DragData::Internal(carried)) => {
                    (carried == PLACES_CARRIED).then_some(Message::Noop)
                }
                (DropPhase::Dropped(DropData::Internal(carried)), _) => (carried == PLACES_CARRIED)
                    .then_some(Message::DesktopPlacesDropped(win_id, (ev.x, ev.y))),
                _ => dropped_files(win_id, &dir, ev),
            });
        let band = self
            .band
            .as_ref()
            .filter(|band| band.output == output.name)
            .map(|band| band_view(band.from, band.to));
        let name = output.name.clone();
        let root = overlay![background, ..icons, ..band, ..over]
            .expand()
            .on_key(move |keystroke| desktop_key(win_id, keystroke))
            .map(move |message| Message::DesktopOn(name.clone(), Box::new(message)));
        let options = LayerOptions::new()
            .layer(Layer::Bottom)
            .anchor(Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right)
            .keyboard(KeyboardInteractivity::OnDemand)
            .output(output.name.clone())
            .namespace("spiral-desktop");
        let behind_name = output.name.clone();
        layer(("desktop", output.name.clone()), options, root)
            .on_behind(move |light| Message::DesktopBehind(behind_name.clone(), light))
    }

    fn build_desktop_pile(
        &self,
        items: &[Item],
        placed: &HashMap<Place, Point>,
        pane: &PaneState,
        entries: &Rc<Vec<FileEntry>>,
        thumbnails: &crate::thumbnails::ThumbnailStore,
    ) -> Option<Rc<DesktopPile>> {
        let total_chosen = pane.selection.len() + self.chosen.len();
        (total_chosen > 1).then(|| {
            let pile_items = items
                .iter()
                .filter_map(|item| {
                    let chosen = match item {
                        Item::File(idx, _) => pane.selection.is_chosen(*idx),
                        Item::Special(special) => self.chosen.contains(&special.id),
                    };
                    if !chosen {
                        return None;
                    }
                    let place = item.place();
                    let at = placed
                        .get(&place)
                        .copied()
                        .unwrap_or(Point::new(EDGE, EDGE));
                    let icon = match item {
                        Item::File(idx, _) => DesktopPileIcon::File(*idx),
                        Item::Special(special) => DesktopPileIcon::Special(vec![
                            special.icon_name.clone(),
                            "folder".to_owned(),
                        ]),
                    };
                    Some((place, at, icon))
                })
                .collect();
            Rc::new(DesktopPile {
                gathered: total_chosen,
                entries: Rc::clone(entries),
                thumbnails: thumbnails.clone(),
                items: pile_items,
            })
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "desktop icon surface placement inputs"
    )]
    fn placed_icon_view(
        &self,
        win_id: WindowId,
        item: &Item,
        placed: &HashMap<Place, Point>,
        tiles: &GridTiles,
        alone_special: Option<&String>,
        wallpaper_light: bool,
        zoom: f32,
        cell: (f32, f32),
        captions: &[String],
        clock_24h: bool,
        desktop_pile: Option<&Rc<DesktopPile>>,
    ) -> View<Message> {
        let at = placed
            .get(&item.place())
            .copied()
            .unwrap_or(Point::new(EDGE, EDGE));
        let tile = match item {
            Item::File(idx, _) => {
                let custom = desktop_pile.as_ref().map(|pile| {
                    let pile = Rc::clone(pile);
                    let lead = item.place();
                    let lead_idx = *idx;
                    Rc::new(move |preview: &DragPreview| {
                        pile.view(&lead, &DesktopPileIcon::File(lead_idx), preview)
                    }) as DragPreviewFn
                });
                tiles.tile_with_drag_preview(*idx, custom)
            }
            Item::Special(special) => special_tile(
                win_id,
                special,
                (
                    self.chosen.contains(&special.id),
                    alone_special == Some(&special.id),
                    self.dragging_specials.contains(&special.id),
                ),
                wallpaper_light,
                zoom,
                cell,
                (captions, self.facts.get(&special.id)),
                clock_24h,
                desktop_pile,
            ),
        };
        // Held in a view of its own that glides to a new place, so
        // the tile's own colours change at their pace.
        overlay![tile]
            .min_size(cell.0, 0.0)
            .align(Align::Start, Align::Start)
            .margin(Insets {
                left: at.x.round() as f32,
                top: at.y.round() as f32,
                ..Insets::default()
            })
            .input_overflow()
            .animate(Spring::SMOOTH)
            .key(("icon", item.place()))
            .into()
    }
}

impl Desktop {
    /// The icons on the display named `output` and where each stands, with
    /// the grid they stand on.
    fn tiles_on(
        &self,
        entries: &[FileEntry],
        output: &str,
    ) -> Option<(placement::Grid, Vec<(Place, Point)>)> {
        let prefs = crate::prefs::desktop();
        let by_output = self.items_by_output(entries);
        let items = by_output.get(output)?;
        let shown = self.outputs.iter().find(|shown| shown.name == output)?;
        let cell = self.cell_size(&prefs);
        let (_, grid, placed) = self.arranged(shown, items, cell, &prefs);
        let tiles = items
            .iter()
            .filter_map(|item| {
                let place = item.place();
                placed.get(&place).map(|at| (place, *at))
            })
            .collect();
        Some((grid, tiles))
    }

    /// The icon on the display last pressed on that the arrow `step`
    /// comes to from the cursor, or the first there without one.
    pub(crate) fn neighbour(&self, entries: &[FileEntry], step: (f64, f64)) -> Option<Place> {
        let (grid, tiles) = self.tiles_on(entries, self.on.as_deref()?)?;
        placement::neighbour(&grid, &tiles, self.cursor.as_ref(), step)
    }

    /// The icons on the display named `output`, as `entries`' indices of
    /// its files and the ids of its places.
    pub(crate) fn shown_on(
        &self,
        entries: &[FileEntry],
        output: &str,
    ) -> (Vec<usize>, Vec<String>) {
        let by_output = self.items_by_output(entries);
        let mut files = Vec::new();
        let mut places = Vec::new();
        for item in by_output.get(output).into_iter().flatten() {
            match item {
                Item::File(idx, _) => files.push(*idx),
                Item::Special(special) => places.push(special.id.clone()),
            }
        }
        (files, places)
    }

    /// The icons on the display named `output` the band from `from` to
    /// `to` touches, as `entries`' indices of its files and the ids of its
    /// places.
    pub(crate) fn banded(
        &self,
        entries: &[FileEntry],
        output: &str,
        from: (f32, f32),
        to: (f32, f32),
    ) -> (Vec<usize>, Vec<String>) {
        let Some((grid, tiles)) = self.tiles_on(entries, output) else {
            return (Vec::new(), Vec::new());
        };
        let size = grid.cell_size();
        let (left, right) = (f64::from(from.0.min(to.0)), f64::from(from.0.max(to.0)));
        let (top, bottom) = (f64::from(from.1.min(to.1)), f64::from(from.1.max(to.1)));
        let mut files = Vec::new();
        let mut places = Vec::new();
        for (place, at) in tiles {
            let touched =
                at.x < right && at.x + size.x > left && at.y < bottom && at.y + size.y > top;
            if !touched {
                continue;
            }
            match place {
                Place::File(name) => {
                    files.extend(entries.iter().position(|entry| entry.name == name));
                }
                Place::Special(id) => places.push(id),
            }
        }
        (files, places)
    }

    /// The first file whose name starts with the letters typed in a run
    /// with `text` after them, those of a run a pause ago left out.
    pub(crate) fn typed_ahead(&mut self, entries: &[FileEntry], text: &str) -> Option<usize> {
        let (typed, at) = &mut self.typed;
        if at.is_none_or(|at| at.elapsed() > TYPE_AHEAD_PAUSE) {
            typed.clear();
        }
        typed.extend(text.chars().flat_map(char::to_lowercase));
        *at = Some(Instant::now());
        entries
            .iter()
            .position(|entry| entry.name.to_lowercase().starts_with(typed.as_str()))
    }

    /// Where the icons of `items` go on `output`, as the arrangement has
    /// them from where they were left: the room, its grid and each place.
    fn arranged(
        &self,
        output: &DesktopOutput,
        items: &[Item<'_>],
        cell: (f32, f32),
        prefs: &DesktopPrefs,
    ) -> (Point, placement::Grid, HashMap<Place, Point>) {
        let (area, grid) = grid_on(output, cell, prefs);
        let arrangement = arrangement_of(prefs);
        let keys: Vec<Place> = items.iter().map(Item::place).collect();
        let kept = self.kept_on(output, area, &grid);
        let placed = placement::arrange(&grid, arrangement, &keys, &kept);
        (area, grid, placed)
    }

    /// Moves the icons of `moved` from where a drag took them up, `from`,
    /// to where it let them go, `to`: each as the display named and the
    /// point on it. On the same display they keep their places to each
    /// other; on another they go there one under the other.
    pub(crate) fn move_places(
        &mut self,
        entries: &[FileEntry],
        moved: &[Place],
        from: (&str, (f32, f32)),
        to: (&str, (f32, f32)),
    ) {
        let prefs = crate::prefs::desktop();
        let cell = self.cell_size(&prefs);
        let point = |(x, y): (f32, f32)| Point::new(f64::from(x), f64::from(y));
        let (grab, drop) = (point(from.1), point(to.1));
        let output_named = |name: &str| {
            self.outputs
                .iter()
                .find(|output| output.name == name)
                .cloned()
        };
        let (Some(source), Some(target)) = (output_named(from.0), output_named(to.0)) else {
            return;
        };
        let mut by = Point::new(drop.x - grab.x, drop.y - grab.y);
        let mut stacked = None;
        if source.name != target.name {
            // The first moved icon goes where the pointer holds it.
            let by_output = self.items_by_output(entries);
            let held = by_output
                .get(&source.name)
                .map(|items| self.arranged(&source, items, cell, &prefs).2)
                .and_then(|placed| moved.first().and_then(|first| placed.get(first).copied()));
            let Some(held) = held else {
                return;
            };
            stacked = Some(Point::new(
                drop.x - (grab.x - held.x),
                drop.y - (grab.y - held.y),
            ));
            by = Point::new(0.0, 0.0);
            let Some(key) = self.key_of(&target.name) else {
                return;
            };
            for place in moved {
                self.displays.set_home(place.clone(), key.clone());
            }
            self.displays.save();
        }
        let by_output = self.items_by_output(entries);
        let Some(items) = by_output.get(&target.name) else {
            return;
        };
        let (area, grid, mut placed) = self.arranged(&target, items, cell, &prefs);
        if let Some(first) = stacked {
            for (at, place) in moved.iter().enumerate() {
                let down = grid.cell_size().y * at as f64;
                placed.insert(place.clone(), Point::new(first.x, first.y + down));
            }
        }
        let moved_to = placement::move_by(&grid, arrangement_of(&prefs), &placed, moved, by);
        let cells: HashMap<Place, Point> = moved_to
            .into_iter()
            .map(|(place, at)| (place, grid.in_cells(at)))
            .collect();
        self.positions.keep(&target.name, area, &cells);
        self.positions.save();
    }

    /// Has the files named `names`, dropped at `at` on the display named
    /// `output`, stand there once they arrive.
    pub(crate) fn expect(&mut self, names: Vec<String>, output: String, at: (f32, f32)) {
        self.expected.push(Expected {
            names,
            output,
            at,
            since: Instant::now(),
        });
    }

    /// Puts the files dropped here that have arrived where they were let
    /// go, one under the other.
    fn place_arrived(&mut self, entries: &[FileEntry]) {
        self.expected
            .retain(|drop| drop.since.elapsed() < EXPECTED_FOR);
        let mut expected = std::mem::take(&mut self.expected);
        for drop in &mut expected {
            let (arrived, waiting): (Vec<String>, Vec<String>) = std::mem::take(&mut drop.names)
                .into_iter()
                .partition(|name| entries.iter().any(|entry| &entry.name == name));
            drop.names = waiting;
            if !arrived.is_empty() {
                self.place_dropped(entries, &arrived, &drop.output, drop.at);
            }
        }
        expected.retain(|drop| !drop.names.is_empty());
        self.expected = expected;
    }

    fn place_dropped(
        &mut self,
        entries: &[FileEntry],
        names: &[String],
        output: &str,
        at: (f32, f32),
    ) {
        let Some(target) = self
            .outputs
            .iter()
            .find(|shown| shown.name == output)
            .cloned()
        else {
            return;
        };
        let moved: Vec<Place> = names.iter().cloned().map(Place::File).collect();
        if let Some(key) = self.key_of(output) {
            for place in &moved {
                self.displays.set_home(place.clone(), key.clone());
            }
            self.displays.save();
        }
        let prefs = crate::prefs::desktop();
        let cell = self.cell_size(&prefs);
        let by_output = self.items_by_output(entries);
        let Some(items) = by_output.get(output) else {
            return;
        };
        let (area, grid, mut placed) = self.arranged(&target, items, cell, &prefs);
        // The first under the pointer, by the middle of its cell.
        let first = Point::new(
            f64::from(at.0) - grid.cell_size().x / 2.0,
            f64::from(at.1) - grid.cell_size().y / 2.0,
        );
        for (down, place) in moved.iter().enumerate() {
            let below = grid.cell_size().y * down as f64;
            placed.insert(place.clone(), Point::new(first.x, first.y + below));
        }
        let settled = placement::move_by(
            &grid,
            arrangement_of(&prefs),
            &placed,
            &moved,
            Point::new(0.0, 0.0),
        );
        let cells: HashMap<Place, Point> = settled
            .into_iter()
            .map(|(place, at)| (place, grid.in_cells(at)))
            .collect();
        self.positions.keep(output, area, &cells);
        self.positions.save();
    }

    /// The key the display named `output` is known by.
    fn key_of(&self, output: &str) -> Option<String> {
        self.keys
            .iter()
            .zip(&self.outputs)
            .find(|(_, shown)| shown.name == output)
            .map(|(key, _)| key.clone())
    }

    fn kept_on(
        &self,
        output: &DesktopOutput,
        area: Point,
        grid: &placement::Grid,
    ) -> HashMap<Place, Point> {
        let is_main = self
            .outputs
            .first()
            .is_some_and(|first| first.name == output.name);
        self.positions
            .kept(&output.name, is_main, area, grid.cell_size(), EDGE)
            .into_iter()
            .map(|(key, cells)| (key, grid.at_cells(cells)))
            .collect()
    }

    /// Keeps each icon where it is now, so that one added takes a free cell
    /// and leaves the others where they stand.
    pub(crate) fn keep_places(&mut self, entries: &[FileEntry]) {
        self.place_arrived(entries);
        let prefs = crate::prefs::desktop();
        if prefs.arrangement == Arrangement::Auto {
            return;
        }
        let cell = self.cell_size(&prefs);
        let mut changed = Vec::new();
        for (name, items) in self.items_by_output(entries) {
            let Some(output) = self.outputs.iter().find(|output| output.name == name) else {
                continue;
            };
            let (area, grid, placed) = self.arranged(output, &items, cell, &prefs);
            let cells: HashMap<Place, Point> = placed
                .into_iter()
                .map(|(place, at)| (place, grid.in_cells(at)))
                .collect();
            let is_main = self.outputs.first().is_some_and(|first| first.name == name);
            let kept = self
                .positions
                .kept(&name, is_main, area, grid.cell_size(), EDGE);
            let same = kept.len() == cells.len()
                && cells.iter().all(|(place, at)| {
                    kept.get(place).is_some_and(|was| {
                        (was.x - at.x).abs() < 1e-6 && (was.y - at.y).abs() < 1e-6
                    })
                });
            if !same {
                changed.push((name, area, cells));
            }
        }
        if changed.is_empty() {
            return;
        }
        for (name, area, cells) in changed {
            self.positions.keep(&name, area, &cells);
        }
        self.positions.save();
    }

    /// Lines the icons up once in the sort order, where they then stay.
    pub(crate) fn sort_now(&mut self, entries: &[FileEntry]) {
        let prefs = crate::prefs::desktop();
        let cell = self.cell_size(&prefs);
        let mut kept = Vec::new();
        for (name, items) in self.items_by_output(entries) {
            let Some(output) = self.outputs.iter().find(|output| output.name == name) else {
                continue;
            };
            let (area, grid) = grid_on(output, cell, &prefs);
            let keys: Vec<Place> = items.iter().map(Item::place).collect();
            let lined =
                placement::arrange(&grid, placement::Arrangement::Auto, &keys, &HashMap::new());
            let cells = lined
                .into_iter()
                .map(|(place, at)| (place, grid.in_cells(at)))
                .collect();
            kept.push((name, area, cells));
        }
        for (name, area, cells) in kept {
            self.positions.keep(&name, area, &cells);
        }
        self.positions.save();
    }
}

fn arrangement_of(prefs: &DesktopPrefs) -> placement::Arrangement {
    match prefs.arrangement {
        Arrangement::Grid => placement::Arrangement::Grid,
        Arrangement::Auto => placement::Arrangement::Auto,
        Arrangement::Free => placement::Arrangement::Free,
    }
}

fn icon_size(prefs: &DesktopPrefs) -> f32 {
    prefs.icon_size.clamp(32, 128) as f32
}

/// The captions under the icons' names, while the desktop shows them.
fn captions(prefs: &DesktopPrefs) -> Rc<[String]> {
    if !prefs.show_captions {
        return Rc::from([]);
    }
    crate::prefs::views()
        .captions
        .into_iter()
        .filter(|caption| caption != "none" && !caption.is_empty())
        .take(3)
        .collect()
}

/// The room icons have on `output`, and the grid of cells of `cell` size
/// on it.
fn grid_on(
    output: &DesktopOutput,
    cell: (f32, f32),
    prefs: &DesktopPrefs,
) -> (Point, placement::Grid) {
    let area = Point::new(
        f64::from(output.width).max(f64::from(cell.0)),
        f64::from(output.height).max(f64::from(cell.1)),
    );
    let spacing = f64::from(prefs.icon_spacing);
    let grid = placement::Grid::new(
        area,
        Point::new(f64::from(cell.0) + spacing, f64::from(cell.1) + spacing),
        EDGE,
    )
    .aligned_right(prefs.alignment == Alignment::Right);
    (area, grid)
}

/// The icon of home, the trash or a drive, as a file's tile looks.
/// The band a drag over the empty desktop draws from `from` to `to`.
fn band_view(from: (f32, f32), to: (f32, f32)) -> View<Message> {
    let (left, top) = (from.0.min(to.0), from.1.min(to.1));
    let (width, height) = ((from.0 - to.0).abs(), (from.1 - to.1).abs());
    empty()
        .min_size(width, height)
        .max_width(width)
        .max_height(height)
        .background(paint::ACCENT.opacity(0.2))
        .border(1.0, paint::ACCENT)
        .radius(6.0)
        .align(Align::Start, Align::Start)
        .margin(Insets {
            left,
            top,
            ..Insets::default()
        })
        .key("band")
}

/// What a key struck on the desktop does: the arrows step between icons
/// by where they stand, typing jumps to a name, and the window's keys for
/// files act on those chosen here.
fn desktop_key(win_id: WindowId, keystroke: &Keystroke) -> Option<Message> {
    if !keystroke.pressed {
        return None;
    }
    let keys = keystroke.modifiers;
    let plain = !keys.control && !keys.alt && !keys.logo;
    let step = match keystroke.keysym {
        Keysym::Left | Keysym::KP_Left => Some((-1.0, 0.0)),
        Keysym::Right | Keysym::KP_Right => Some((1.0, 0.0)),
        Keysym::Up | Keysym::KP_Up => Some((0.0, -1.0)),
        Keysym::Down | Keysym::KP_Down => Some((0.0, 1.0)),
        _ => None,
    };
    if let Some(step) = step.filter(|_| plain) {
        return Some(Message::DesktopStep(win_id, step, keys.shift));
    }
    if keystroke.keysym == Keysym::space && plain && !keys.shift {
        return (!keystroke.repeat).then_some(Message::OpenPreview(win_id));
    }
    let struck = accelerator::of(keystroke)?;
    let shortcut = [
        ("Return", Message::OpenSelected(win_id)),
        ("KP_Enter", Message::OpenSelected(win_id)),
        ("Escape", Message::ClearSelection(win_id)),
        ("F2", Message::OpenRename(win_id)),
        ("<Control><Shift>n", Message::OpenNewFolder(win_id)),
        ("<Control>c", Message::CopySelected(win_id)),
        ("<Control>x", Message::CutSelected(win_id)),
        ("<Control>v", Message::Paste(win_id)),
        ("<Control>a", Message::SelectAll(win_id)),
        ("<Control>z", Message::Undo(win_id)),
        ("<Control><Shift>z", Message::Redo(win_id)),
        ("<Alt>Return", Message::OpenProperties(win_id, None)),
        ("Menu", Message::DesktopContextMenuKey(win_id)),
        ("<Shift>F10", Message::DesktopContextMenuKey(win_id)),
        ("Delete", Message::TrashSelected(win_id)),
        ("<Shift>Delete", Message::AskDeleteSelected(win_id)),
    ]
    .into_iter()
    .find(|(accel, _)| accelerator::same(&struck, accel));
    if let Some((_, message)) = shortcut {
        return Some(message);
    }
    let typed =
        plain && !keystroke.text.trim().is_empty() && !keystroke.text.chars().any(char::is_control);
    typed.then(|| Message::DesktopType(win_id, keystroke.text.clone()))
}

struct DesktopPile {
    gathered: usize,
    entries: Rc<Vec<FileEntry>>,
    thumbnails: crate::thumbnails::ThumbnailStore,
    items: Vec<(Place, Point, DesktopPileIcon)>,
}

enum DesktopPileIcon {
    File(usize),
    Special(Vec<String>),
}

impl DesktopPile {
    fn icon_view(&self, kind: &DesktopPileIcon) -> View<Message> {
        match kind {
            DesktopPileIcon::File(idx) => self.entries.get(*idx).map_or_else(empty, |entry| {
                let thumb = self.thumbnails.thumbnail_for(entry);
                file_icon(
                    entry,
                    thumb.as_deref(),
                    drag::CARD_ICON_SIDE,
                    drag::CARD_ICON_RADIUS,
                )
            }),
            DesktopPileIcon::Special(names) => {
                themed_icon(names.clone(), drag::CARD_ICON_SIDE).into()
            }
        }
    }

    fn view(
        &self,
        lead: &Place,
        lead_icon: &DesktopPileIcon,
        preview: &DragPreview,
    ) -> View<Message> {
        let lead_at = self
            .items
            .iter()
            .find(|(place, _, _)| place == lead)
            .map_or(Point::new(0.0, 0.0), |(_, at, _)| *at);
        let candidates: Vec<(usize, (f32, f32))> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, (place, _, _))| place != lead)
            .map(|(key, (_, at, _))| (key, ((at.x - lead_at.x) as f32, (at.y - lead_at.y) as f32)))
            .collect();
        let fellows = drag::pick_nearest_candidates(candidates)
            .into_iter()
            .map(|(key, offset)| PileFellow {
                icon: self.icon_view(&self.items[key].2),
                offset,
                key,
            })
            .collect();
        drag::build_pile(self.icon_view(lead_icon), fellows, preview, self.gathered)
    }
}

fn theme_has_encrypted_drive_icon(removable: bool) -> bool {
    let theme = meridian_icons::IconTheme::cached(&crate::custom_icon::active_theme());
    let primary = if removable {
        ENCRYPTED_REMOVABLE_ICON
    } else {
        ENCRYPTED_HARDDISK_ICON
    };
    theme.find(primary, 48, 1).is_some() || theme.find(ENCRYPTED_HARDDISK_ICON, 48, 1).is_some()
}

fn special_glyph(special: &SpecialItem, names: Vec<String>, zoom: f32) -> View<Message> {
    let base: View<Message> = if !special.spinning
        && special.locked
        && !theme_has_encrypted_drive_icon(special.removable)
    {
        let badge =
            icon("changes-prevent-symbolic", (zoom * 0.4).round()).align(Align::End, Align::End);
        overlay![themed_icon(names, zoom), badge]
            .min_size(zoom, zoom)
            .into()
    } else {
        themed_icon(names, zoom).into()
    };
    let base = if special.dimmed {
        base.filter(DIMMED_FILTER).opacity(DIMMED_OPACITY)
    } else {
        base
    };
    if special.spinning {
        overlay![base, desktop_spinner_badge(zoom)]
            .min_size(zoom, zoom)
            .into()
    } else {
        base
    }
}

fn desktop_spinner_badge(zoom: f32) -> View<Message> {
    let badge_size = (zoom * 0.42).round().max(18.0);
    let ring = (badge_size * 0.65).round().max(12.0);
    overlay![
        spinner()
            .min_size(ring, ring)
            .align(Align::Center, Align::Center)
    ]
    .min_size(badge_size, badge_size)
    .radius(meridian_style::control_radius(badge_size))
    .part(Tier::Bar)
    .align(Align::End, Align::End)
    .into()
}

fn special_caption_views(
    captions: &[String],
    facts: Option<&PlaceFacts>,
    clock_24h: bool,
    text_width: f32,
    overflowing: bool,
    wp_ink: [f32; 4],
    wp_shadow: meridian_canvas::DropShadow,
) -> Vec<View<Message>> {
    facts
        .map(|facts| {
            (captions.iter())
                .filter_map(|kind| facts.caption(kind, clock_24h))
                .map(|text| {
                    let caption = label(text)
                        .font(Font::SMALL)
                        .opacity(DIM)
                        .ellipsize()
                        .max_text_width(text_width);
                    let caption = if overflowing {
                        caption
                    } else {
                        caption.color(wp_ink).drop_shadow(wp_shadow)
                    };
                    caption.align(Align::Center, Align::Start).into()
                })
                .collect()
        })
        .unwrap_or_default()
}

#[expect(
    clippy::too_many_arguments,
    reason = "desktop special tile presentation inputs"
)]
fn special_tile(
    win_id: WindowId,
    special: &SpecialItem,
    (chosen, alone, dragged): (bool, bool, bool),
    wallpaper_light: bool,
    zoom: f32,
    (width, height): (f32, f32),
    (captions, facts): (&[String], Option<&PlaceFacts>),
    clock_24h: bool,
    pile: Option<&Rc<DesktopPile>>,
) -> View<Message> {
    let (wp_ink, wp_shadow) = wallpaper_ink(wallpaper_light);
    let tile_pad = grid_tile_padding();
    let text_width = width - 2.0 * tile_pad;
    let truncates = may_truncate(&special.label, text_width);
    let overflowing = alone && truncates;
    let caption_views = special_caption_views(
        captions,
        facts,
        clock_24h,
        text_width,
        overflowing,
        wp_ink,
        wp_shadow,
    );
    let id = special.id.clone();
    let menu_id = special.id.clone();
    let finger_menu_id = special.id.clone();
    let drag_id = special.id.clone();
    let names = special.icon_names();
    let drag_names = names.clone();
    let drag_pile = (chosen).then(|| pile.cloned()).flatten();
    let lead_place = Place::Special(special.id.clone());
    let icon = special_glyph(special, names, zoom).align(Align::Center, Align::Start);
    let name = label(special.label.clone());
    let name = if alone {
        name.wrap()
    } else {
        name.ellipsize_in_middle().max_lines(2)
    }
    .centered()
    .max_text_width(text_width);
    let name = if overflowing {
        name
    } else {
        name.color(wp_ink).drop_shadow(wp_shadow)
    }
    .align(Align::Center, Align::Start);
    let base = overlay![
        column![icon, name, ..caption_views]
            .spacing(4.0)
            .margin(Insets::all(tile_pad))
    ]
    .min_size(grid_tile_min_width(zoom), 0.0)
    .radius(12.0)
    .selected(chosen);
    let mut tile = wallpaper_tile(base, chosen, wallpaper_light);
    if truncates {
        tile = tile.tooltip(special.label.clone());
    }
    let tile = tile
        .on_press_with(move |keys| Message::DesktopSpecialClick(win_id, id.clone(), keys))
        .on_secondary_press(move |x, y| {
            Message::DesktopSpecialMenu(win_id, menu_id.clone(), (x, y))
        })
        .on_finger_menu(move |x, y| {
            Message::DesktopSpecialMenu(win_id, finger_menu_id.clone(), (x, y))
        })
        .on_drag(move |drag| Message::DesktopPlaceDrag(win_id, drag_id.clone(), drag.into()))
        .draggable_internal(PLACES_CARRIED, move |preview| {
            if let Some(pile) = &drag_pile {
                pile.view(
                    &lead_place,
                    &DesktopPileIcon::Special(drag_names.clone()),
                    preview,
                )
            } else {
                drag::single_card(
                    themed_icon(drag_names.clone(), drag::CARD_ICON_SIDE).into(),
                    preview,
                )
            }
        })
        .accessible_name(special.label.clone());
    let tile = if let Some(dest) = special.location.clone() {
        drop_highlight(takes_files(tile, win_id, dest, None)).into()
    } else {
        tile.into()
    };
    let tile = if chosen {
        chosen_tile(
            tile,
            alone.then_some(height),
            true,
            wallpaper_light,
            overflowing,
        )
    } else {
        tile
    };
    let tile = if dragged {
        tile.opacity(DRAGGING)
    } else {
        tile
    };
    tile.align(Align::Center, Align::Start)
        .key(("special", special.id.clone()))
}

/// What a drag of the desktop's places carries, to the desktop alone: the
/// places chosen go where it is let go, on whichever display.
const PLACES_CARRIED: &str = "spiral-desktop-places";

pub(crate) fn card_window_options(card: &DesktopCard) -> (bool, WindowOptions) {
    let resizable = card.min_size != (0, 0);
    let options = WindowOptions::new()
        .title(card.title.clone())
        .app_id(DESKTOP_APP_ID)
        .tag(card.tag)
        .size(card.size.0, card.size.1)
        .min_size(card.min_size.0, card.min_size.1)
        .resizable(resizable)
        .modal(!resizable)
        .corners(DIALOG_RADIUS as u32);
    (resizable, options)
}

/// A dialog or question of the desktop's, the card as a window of its own.
pub(crate) fn card_window(win: WindowId, at: usize, card: DesktopCard) -> Surface<Message> {
    let (resizable, options) = card_window_options(&card);
    window(
        ("desktop-card", resizable, at),
        options,
        card.view
            .margin(Insets::default())
            .window_handle()
            .whole_window(),
    )
    .on_close(Message::DismissDialog(win))
}

/// Opens `location` in a window of the file manager, which a running one
/// takes.
pub(crate) fn open_in_files(location: &Location) {
    let arg = match location {
        Location::Path(path) => uri_of_path(path),
        other => other.to_uri(),
    };
    let program = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("spiral")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("spiral"));
    if let Err(e) = std::process::Command::new(&program)
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        tracing::warn!("cannot start {}: {e}", program.display());
    }
}

#[cfg(test)]
mod tests;
