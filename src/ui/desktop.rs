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
use crate::enums::{Alignment, Arrangement};
use crate::file_utils::FileEntry;
use crate::location::Location;
use crate::prefs::DesktopPrefs;
use crate::tr;
use crate::ui::dialogs::DesktopCard;
use crate::ui::drag::{self, PileFellow};
use crate::ui::state::{DesktopOutput, Message, PaneState, WindowId, WindowState};
use crate::ui::views::{
    DRAGGING, DragPreviewFn, FileMarks, GridTiles, chosen_tile, drop_highlight, dropped_files,
    file_icon, grid_cell_for, grid_tile_min_width, grid_tile_padding, may_truncate, takes_files,
    wallpaper_ink, wallpaper_tile,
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
            let mut entry = path.and_then(|path| crate::file_utils::inspect_path(path, false));
            let size = if special.location == Some(Location::Trash) {
                let held: usize = (crate::trash::folders().iter())
                    .filter_map(|folder| std::fs::read_dir(folder.join("files")).ok())
                    .map(std::iter::Iterator::count)
                    .sum();
                Some(crate::file_utils::format_item_count(held))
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
mod tests {
    use super::*;
    use crate::ui::views::grid_cell;

    fn test_output(name: &str, x: i32) -> DesktopOutput {
        DesktopOutput {
            name: name.to_owned(),
            description: String::new(),
            x,
            y: 0,
            width: 1280,
            height: 800,
        }
    }

    #[test]
    fn a_file_added_takes_a_free_cell_and_the_others_stay_where_they_were() {
        let state = tempfile::tempdir().unwrap();
        let files = tempfile::tempdir().unwrap();
        let output = test_output("HEADLESS-1", 0);
        let mut desktop = Desktop::new(
            WindowId(1),
            vec![output.clone()],
            Displays::open(&state.path().join("displays")),
            Positions::open(&state.path().join("positions")),
        );
        let entry = |name: &str| {
            let path = files.path().join(name);
            std::fs::write(&path, "").unwrap();
            crate::file_utils::inspect_path(&path, false).unwrap()
        };
        let (a, c) = (entry("a"), entry("c"));
        desktop.keep_places(&[a.clone(), c.clone()]);
        let b = entry("b");
        desktop.keep_places(&[a, b, c]);
        let prefs = crate::prefs::desktop();
        let cell = grid_cell(icon_size(&prefs), 0.0);
        let (area, grid) = grid_on(&output, cell, &prefs);
        let kept = Positions::open(&state.path().join("positions")).kept(
            &output.name,
            true,
            area,
            grid.cell_size(),
            EDGE,
        );
        let at = |name: &str| {
            kept.get(&Place::File(name.to_owned()))
                .map(|at| (at.x, at.y))
        };
        assert_eq!(at("a"), Some((0.0, 0.0)));
        assert_eq!(at("c"), Some((0.0, 1.0)), "where it was");
        assert_eq!(at("b"), Some((0.0, 2.0)), "the first free cell");
    }

    #[test]
    fn icons_dragged_keep_their_places_to_each_other_or_stack_on_another_display() {
        let state = tempfile::tempdir().unwrap();
        let files = tempfile::tempdir().unwrap();
        let mut desktop = Desktop::new(
            WindowId(1),
            vec![
                test_output("HEADLESS-1", 0),
                test_output("HEADLESS-2", 1280),
            ],
            Displays::open(&state.path().join("displays")),
            Positions::open(&state.path().join("positions")),
        );
        let entries: Vec<FileEntry> = ["a", "b", "c"]
            .iter()
            .map(|name| {
                let path = files.path().join(name);
                std::fs::write(&path, "").unwrap();
                crate::file_utils::inspect_path(&path, false).unwrap()
            })
            .collect();
        desktop.keep_places(&entries);
        let cell = grid_cell(icon_size(&crate::prefs::desktop()), 0.0);
        let cells = |desktop: &Desktop, name: &str| {
            let prefs = crate::prefs::desktop();
            let output = desktop
                .outputs
                .iter()
                .find(|output| output.name == name)
                .unwrap();
            let (area, grid) = grid_on(output, cell, &prefs);
            let kept = Positions::open(&state.path().join("positions")).kept(
                name,
                name == "HEADLESS-1",
                area,
                grid.cell_size(),
                EDGE,
            );
            let at = |file: &str| {
                kept.get(&Place::File(file.to_owned()))
                    .map(|at| (at.x, at.y))
            };
            (at("a"), at("b"), at("c"))
        };
        assert_eq!(
            cells(&desktop, "HEADLESS-1"),
            (Some((0.0, 0.0)), Some((0.0, 1.0)), Some((0.0, 2.0)))
        );

        // Two cells toward the middle and one down, a and b together.
        let moved = [Place::File("a".to_owned()), Place::File("b".to_owned())];
        let grab = (1200.0, 60.0);
        let drop = (grab.0 - 2.0 * cell.0, grab.1 + cell.1);
        desktop.move_places(&entries, &moved, ("HEADLESS-1", grab), ("HEADLESS-1", drop));
        assert_eq!(
            cells(&desktop, "HEADLESS-1"),
            (Some((2.0, 1.0)), Some((2.0, 2.0)), Some((0.0, 2.0)))
        );

        let moved = [Place::File("c".to_owned())];
        let grab = (1200.0, 60.0 + 2.0 * cell.1);
        desktop.move_places(
            &entries,
            &moved,
            ("HEADLESS-1", grab),
            ("HEADLESS-2", (1200.0, 60.0)),
        );
        let on_second: Vec<usize> = desktop.shown_on(&entries, "HEADLESS-2").0;
        assert_eq!(on_second, [2], "c on the second display");
        assert_eq!(
            cells(&desktop, "HEADLESS-2").2,
            Some((0.0, 0.0)),
            "where it was let go"
        );
    }

    #[test]
    fn a_file_dropped_from_elsewhere_stands_where_it_was_let_go_once_it_arrives() {
        let state = tempfile::tempdir().unwrap();
        let files = tempfile::tempdir().unwrap();
        let output = test_output("HEADLESS-1", 0);
        let mut desktop = Desktop::new(
            WindowId(1),
            vec![output.clone()],
            Displays::open(&state.path().join("displays")),
            Positions::open(&state.path().join("positions")),
        );
        let entry = |name: &str| {
            let path = files.path().join(name);
            std::fs::write(&path, "").unwrap();
            crate::file_utils::inspect_path(&path, false).unwrap()
        };
        let a = entry("a");
        desktop.keep_places(std::slice::from_ref(&a));
        let prefs = crate::prefs::desktop();
        let (area, grid) = grid_on(&output, grid_cell(icon_size(&prefs), 0.0), &prefs);
        // In the middle of the third cell from the right, second row.
        let size = grid.cell_size();
        let at = grid.at_cells(Point::new(2.0, 1.0));
        let middle = ((at.x + size.x / 2.0) as f32, (at.y + size.y / 2.0) as f32);
        desktop.expect(vec!["b".to_owned()], output.name.clone(), middle);
        desktop.keep_places(std::slice::from_ref(&a));
        let b = entry("b");
        desktop.keep_places(&[a, b]);
        let kept = Positions::open(&state.path().join("positions")).kept(
            &output.name,
            true,
            area,
            size,
            EDGE,
        );
        let cell = kept
            .get(&Place::File("b".to_owned()))
            .map(|at| (at.x, at.y));
        assert_eq!(cell, Some((2.0, 1.0)), "not the first free cell, (0, 1)");
    }

    #[test]
    fn a_band_chooses_the_icons_it_touches_and_no_others() {
        let state = tempfile::tempdir().unwrap();
        let files = tempfile::tempdir().unwrap();
        let output = test_output("HEADLESS-1", 0);
        let mut desktop = Desktop::new(
            WindowId(1),
            vec![output.clone()],
            Displays::open(&state.path().join("displays")),
            Positions::open(&state.path().join("positions")),
        );
        let entries: Vec<FileEntry> = ["a", "b", "c"]
            .iter()
            .map(|name| {
                let path = files.path().join(name);
                std::fs::write(&path, "").unwrap();
                crate::file_utils::inspect_path(&path, false).unwrap()
            })
            .collect();
        desktop.keep_places(&entries);
        let prefs = crate::prefs::desktop();
        let (_, grid) = grid_on(&output, grid_cell(icon_size(&prefs), 0.0), &prefs);
        let size = grid.cell_size();
        let first = grid.at_cells(Point::new(0.0, 0.0));
        // From left of the column to the middle of its second cell.
        let from = ((first.x - 40.0) as f32, (first.y + 4.0) as f32);
        let to = ((first.x + 10.0) as f32, (first.y + size.y * 1.5) as f32);
        assert_eq!(
            desktop.banded(&entries, &output.name, from, to),
            (vec![0, 1], Vec::new())
        );
        let short = ((first.x - 5.0) as f32, to.1);
        assert_eq!(
            desktop.banded(&entries, &output.name, from, short),
            (Vec::new(), Vec::new()),
            "short of the column"
        );
    }

    #[test]
    fn a_place_s_size_is_what_its_folder_holds_or_the_room_left_on_its_drive() {
        let folder = tempfile::tempdir().unwrap();
        for name in ["a", "b", ".hidden"] {
            std::fs::write(folder.path().join(name), "").unwrap();
        }
        let place = |id: &str, device_id: Option<String>| SpecialItem {
            id: id.to_owned(),
            label: id.to_owned(),
            icon_name: String::new(),
            location: Some(Location::Path(folder.path().to_path_buf())),
            dimmed: false,
            locked: false,
            removable: false,
            spinning: false,
            device_id,
        };
        let facts = place_facts(&[place("home", None), place("drive", Some("sdb1".to_owned()))]);
        assert_eq!(
            facts["home"].caption("size", true),
            Some(crate::file_utils::format_item_count(2)),
            "hidden files left out"
        );
        let free = facts["drive"].caption("size", true).unwrap();
        let room = rustix::fs::statvfs(folder.path()).unwrap();
        let expected = crate::prefs::size(room.f_bavail * room.f_frsize);
        assert!(free.contains(&expected), "{free} tells {expected}");
        assert!(
            facts["home"].caption("type", true).is_some(),
            "the folder's own captions"
        );
    }

    #[test]
    fn wallpaper_brightness_uses_hysteresis_band() {
        let state = tempfile::tempdir().unwrap();
        let output = test_output("HEADLESS-1", 0);
        let mut desktop = Desktop::new(
            WindowId(1),
            vec![output.clone()],
            Displays::open(&state.path().join("displays")),
            Positions::open(&state.path().join("positions")),
        );
        desktop.set_behind(output.name.clone(), 0.60);
        assert_eq!(desktop.shades.get(&output.name), Some(&true));
        desktop.set_behind(output.name.clone(), 0.50);
        assert_eq!(desktop.shades.get(&output.name), Some(&true));
        desktop.set_behind(output.name.clone(), 0.40);
        assert_eq!(desktop.shades.get(&output.name), Some(&false));
        desktop.set_behind(output.name.clone(), 0.50);
        assert_eq!(desktop.shades.get(&output.name), Some(&false));
    }

    #[test]
    fn menu_anchor_uses_focused_icon_or_display_center() {
        let state = tempfile::tempdir().unwrap();
        let files = tempfile::tempdir().unwrap();
        let output = test_output("HEADLESS-1", 0);
        let mut desktop = Desktop::new(
            WindowId(1),
            vec![output.clone()],
            Displays::open(&state.path().join("displays")),
            Positions::open(&state.path().join("positions")),
        );
        let path = files.path().join("note.txt");
        std::fs::write(&path, "hi").unwrap();
        let entry = crate::file_utils::inspect_path(&path, false).unwrap();
        desktop.keep_places(std::slice::from_ref(&entry));
        desktop.cursor = Some(Place::File("note.txt".to_owned()));

        let center = (output.width as f32 / 2.0, output.height as f32 / 2.0);
        assert_eq!(
            desktop.menu_anchor(std::slice::from_ref(&entry), false),
            Some(center)
        );
        let on_icon = desktop
            .menu_anchor(std::slice::from_ref(&entry), true)
            .unwrap();
        assert_ne!(on_icon, center);
    }

    struct DesktopProbe {
        win: WindowState,
        desktop: Desktop,
        cut: Rc<HashSet<String>>,
        dragging: Rc<HashSet<String>>,
        messages: Vec<Message>,
    }

    impl meridian_toolkit::surface::Component for DesktopProbe {
        type Message = Message;

        fn update(&mut self, message: Self::Message) {
            self.messages.push(message);
        }

        fn view(
            &self,
            _: &meridian_toolkit::Context,
        ) -> Vec<meridian_toolkit::surface::Surface<Self::Message>> {
            let thumbnails = crate::thumbnails::ThumbnailStore::default();
            let marks = FileMarks {
                cut: &self.cut,
                dragging: &self.dragging,
                thumbnails: &thumbnails,
                clock_24h: true,
            };
            self.desktop.surfaces(&self.win, Vec::new(), marks)
        }
    }

    fn desktop_test_window(path: PathBuf, entries: Vec<FileEntry>) -> WindowState {
        let mut win = WindowState {
            id: WindowId(1),
            kind: crate::ui::state::WindowKind::Desktop,
            details_visible: false,
            window_size: None,
            narrow: false,
            tabs: vec![crate::ui::state::TabState::new(Location::Path(path))],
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
        };
        win.pane_mut().entries = Rc::new(entries);
        win
    }

    #[test]
    fn desktop_wallpaper_tiles_pass_empty_canvas_clicks_to_background() {
        fn unwrapped(msg: &Message) -> &Message {
            match msg {
                Message::DesktopOn(_, inner) => inner.as_ref(),
                other => other,
            }
        }

        let state = tempfile::tempdir().unwrap();
        let files = tempfile::tempdir().unwrap();
        let output = test_output("HEADLESS-1", 0);
        let mut desktop = Desktop::new(
            WindowId(1),
            vec![output.clone()],
            Displays::open(&state.path().join("displays")),
            Positions::open(&state.path().join("positions")),
        );
        let path = files.path().join("big.bin");
        std::fs::write(&path, "hi").unwrap();
        let entry = crate::file_utils::inspect_path(&path, false).unwrap();
        desktop.specials = vec![SpecialItem {
            id: "home".to_owned(),
            label: "Home".to_owned(),
            icon_name: "user-home".to_owned(),
            location: Some(Location::Path(files.path().to_path_buf())),
            removable: false,
            dimmed: false,
            locked: false,
            spinning: false,
            device_id: None,
        }];
        desktop.keep_places(std::slice::from_ref(&entry));
        let (_, tiles) = desktop
            .tiles_on(std::slice::from_ref(&entry), &output.name)
            .unwrap();
        let prefs = crate::prefs::desktop();
        let (cell_w, cell_h) = grid_cell(icon_size(&prefs), captions(&prefs).len() as f32);
        let pos_of = |target: Place| {
            tiles
                .iter()
                .find(|(place, _)| *place == target)
                .map(|(_, at)| *at)
                .unwrap()
        };
        let file_at = pos_of(Place::File("big.bin".to_owned()));
        let home_at = pos_of(Place::Special("home".to_owned()));
        let win = desktop_test_window(files.path().to_path_buf(), vec![entry]);

        let mut driver = meridian_toolkit::testing::Driver::with_size(
            output.width as f32,
            output.height as f32,
            |_| DesktopProbe {
                win,
                desktop,
                cut: Rc::new(HashSet::new()),
                dragging: Rc::new(HashSet::new()),
                messages: Vec::new(),
            },
        );

        for at in [file_at, home_at] {
            let (x, y) = (at.x.round() as f32, at.y.round() as f32);
            driver.click_at(x + 2.0, y + 24.0);
            driver.click_at(x + cell_w / 2.0, y + cell_h - 4.0);
        }
        assert!(driver.with(|p| {
            p.messages
                .iter()
                .all(|m| matches!(unwrapped(m), Message::ClearSelection(_)))
                && p.messages.len() >= 4
        }));

        driver.click_at(
            file_at.x.round() as f32 + cell_w / 2.0,
            file_at.y.round() as f32 + 32.0,
        );
        driver.click_at(
            home_at.x.round() as f32 + cell_w / 2.0,
            home_at.y.round() as f32 + 32.0,
        );
        assert!(driver.with(|p| {
            p.messages
                .iter()
                .any(|m| matches!(unwrapped(m), Message::ItemClick(_, _, 0, _)))
        }));
        assert!(driver.with(|p| {
            p.messages.iter().any(
                |m| matches!(unwrapped(m), Message::DesktopSpecialClick(_, id, _) if id == "home"),
            )
        }));

        let (fx, fy) = (file_at.x.round() as f32, file_at.y.round() as f32);
        driver.drag_pointer(
            (fx + cell_w / 2.0, fy + cell_h - 4.0),
            (fx + 4.0, fy + 24.0),
        );
        assert!(driver.with(|p| {
            p.messages
                .iter()
                .any(|m| matches!(unwrapped(m), Message::DesktopBand(..)))
        }));
    }

    #[test]
    fn desktop_spinner_badge_uses_squircle_radii_across_corner_tiers() {
        use crate::ui::views::tests::{StyleProbe, assert_squircle_radius};

        let mut radii = Vec::new();
        for corner_scale in [1.0_f32, 1.5_f32] {
            let choices = meridian_style::Choices {
                corner_scale,
                simple_corners: false,
                ..meridian_style::Choices::default()
            };
            let driver = meridian_toolkit::testing::Driver::with_size(120.0, 120.0, |_| {
                StyleProbe::new(choices, || desktop_spinner_badge(64.0).key("spinner-badge"))
            });
            let rect = driver
                .drawn_background_of_key("spinner-badge")
                .expect("desktop spinner badge background drawn");
            radii.push(assert_squircle_radius("spinner badge", corner_scale, &rect));
        }
        assert!(radii[1] > radii[0]);
    }

    #[test]
    fn desktop_update_placement_keeps_cached_density_outside_view() {
        let state = tempfile::tempdir().unwrap();
        let output = test_output("HEADLESS-1", 0);
        let desktop = Desktop::new(
            WindowId(1),
            vec![output],
            Displays::open(&state.path().join("displays")),
            Positions::open(&state.path().join("positions")),
        );
        let prefs = crate::prefs::desktop();
        desktop.density.set(meridian_toolkit::Density::Compact);
        assert_eq!(
            desktop.cell_size(&prefs),
            grid_cell_for(
                meridian_toolkit::Density::Compact,
                icon_size(&prefs),
                captions(&prefs).len() as f32
            )
        );
        desktop.density.set(meridian_toolkit::Density::Comfortable);
        assert_eq!(
            desktop.cell_size(&prefs),
            grid_cell_for(
                meridian_toolkit::Density::Comfortable,
                icon_size(&prefs),
                captions(&prefs).len() as f32
            )
        );
    }

    #[test]
    fn desktop_settings_card_window_locks_resize_while_preview_stays_resizable() {
        let mut win = WindowState::test_window(
            crate::ui::state::TabState::new(Location::Path(PathBuf::from("/tmp"))),
            (1280.0, 800.0),
        );
        win.dialog = Some(crate::ui::state::WindowDialog::Preferences {
            page: 3,
            query: String::new(),
            terminals: Vec::new(),
            displays: Vec::new(),
        });
        let (_, _, cards) = crate::ui::dialogs::desktop_parts(&win, None, &[], false, None, true);
        assert_eq!(cards.len(), 1);
        let (resizable, options) = card_window_options(&cards[0]);
        assert!(!resizable);
        assert!(
            !options.resizable,
            "Desktop Settings card window must set WindowOptions::resizable(false)"
        );
        assert!(options.modal);

        let preview_card = DesktopCard {
            tag: "preview",
            title: "Preview".into(),
            view: empty(),
            size: (640, 480),
            min_size: (320, 240),
        };
        let (preview_resizable, preview_options) = card_window_options(&preview_card);
        assert!(preview_resizable);
        assert!(preview_options.resizable);
        assert!(!preview_options.modal);
    }
}
