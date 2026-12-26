//! The desktop: the files of the desktop folder, with home, the trash and
//! the drives beside them, as icons on a layer under the windows of each
//! display it is shown on, drawn and handled as the grid of a window.

mod layout;
mod render;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use meridian_toolkit::meridian::LayerEvents;
use meridian_toolkit::surface::{
    Anchor, KeyboardInteractivity, Layer, LayerOptions, Surface, layer,
};
use meridian_toolkit::{
    Align, DragData, DragPreview, DropData, DropPhase, Insets, Spring, View, Widget, WidgetInput,
    WidgetLayout, WidgetMotion, empty, overlay,
};

use crate::desktop::displays::{Displays, Layout, Monitor};
use crate::desktop::placement::Point;
use crate::desktop::positions::{Place, Positions};
use crate::desktop::specials::SpecialItem;
use crate::entry::FileEntry;
#[cfg(test)]
use crate::location::Location;
use crate::prefs::DesktopPrefs;
#[cfg(test)]
use crate::ui::dialogs::DesktopCard;
use crate::ui::state::{DesktopOutput, Message, PaneState, WindowId, WindowState};
use crate::ui::views::grid::{DragPreviewFn, GridTiles, grid_cell_for};
use crate::ui::views::{FileMarks, dropped_files};

#[cfg(test)]
use layout::grid_on;
use layout::{captions, icon_size};
use render::{DesktopPile, DesktopPileIcon, PLACES_CARRIED, band_view, desktop_key, special_tile};
#[cfg(test)]
use render::{card_window_options, desktop_spinner_badge};

pub use layout::PlaceFacts;
pub(crate) use layout::place_facts;
pub(crate) use render::{card_window, open_in_files};

/// How long files dropped from elsewhere are waited for to put them where
/// they were let go.
const EXPECTED_FOR: Duration = Duration::from_secs(30);

/// How long a pause in typing starts a name to jump to over.
const TYPE_AHEAD_PAUSE: Duration = Duration::from_millis(1000);

/// Room kept free at the edges of a display.
const EDGE: f64 = 16.0;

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
    /// Configured logical layer surface size per output, excluding compositor panels/docks.
    surface_sizes: HashMap<String, (f64, f64)>,
    /// Last static density tier observed in `surfaces()`, kept for `update()` placement math.
    density: Cell<meridian_toolkit::Density>,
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
            surface_sizes: HashMap::new(),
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

    /// Records the configured logical layer surface size for `output`, returning
    /// whether the tracked usable area changed.
    pub(crate) fn set_surface_size(&mut self, output: String, width: f32, height: f32) -> bool {
        if !width.is_finite() || !height.is_finite() || width < 1.0 || height < 1.0 {
            return false;
        }
        let next = (f64::from(width), f64::from(height));
        if self
            .surface_sizes
            .get(&output)
            .is_some_and(|prev| (prev.0 - next.0).abs() < 0.5 && (prev.1 - next.1).abs() < 0.5)
        {
            return false;
        }
        self.surface_sizes.insert(output, next);
        true
    }

    /// Usable logical dimensions of `output`: its configured layer surface size when
    /// known, falling back to the full output mode size before the first configure.
    pub(super) fn surface_size(&self, output: &DesktopOutput) -> (f64, f64) {
        self.surface_sizes
            .get(&output.name)
            .copied()
            .unwrap_or((f64::from(output.width), f64::from(output.height)))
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
        let (width, height) = self.surface_size(shown);
        Some((width as f32 / 2.0, height as f32 / 2.0))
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
        self.surface_sizes
            .retain(|name, _| self.outputs.iter().any(|o| o.name == *name));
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
        let sized_name = output.name.clone();
        let root = overlay![background, ..icons, ..band, ..over]
            .expand()
            .on_key(move |keystroke| desktop_key(win_id, keystroke))
            .map(move |message| Message::DesktopOn(name.clone(), Box::new(message)))
            .on_sized(move |width, height| {
                Message::DesktopSurfaceSized(sized_name.clone(), width, height)
            });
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

#[cfg(test)]
mod tests;
