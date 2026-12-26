use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use crate::desktop::placement::{self, Point};
use crate::desktop::positions::Place;
use crate::desktop::specials::SpecialItem;
use crate::entry::FileEntry;
use crate::enums::{Alignment, Arrangement};
use crate::location::Location;
use crate::prefs::DesktopPrefs;
use crate::tr;
use crate::ui::state::DesktopOutput;

use super::{Desktop, EDGE, EXPECTED_FOR, Expected, Item, TYPE_AHEAD_PAUSE};

enum PlacedItem {
    File(usize),
    Special(String),
}

/// What the captions under a place are made of: its folder as a file's,
/// and for its size what the trash holds or the room left on a drive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaceFacts {
    entry: Option<FileEntry>,
    size: Option<String>,
}

impl PlaceFacts {
    pub(super) fn caption(&self, kind: &str, clock_24h: bool) -> Option<String> {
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

fn arrangement_of(prefs: &DesktopPrefs) -> placement::Arrangement {
    match prefs.arrangement {
        Arrangement::Grid => placement::Arrangement::Grid,
        Arrangement::Auto => placement::Arrangement::Auto,
        Arrangement::Free => placement::Arrangement::Free,
    }
}

pub(super) fn icon_size(prefs: &DesktopPrefs) -> f32 {
    prefs.icon_size.clamp(32, 128) as f32
}

/// The captions under the icons' names, while the desktop shows them.
pub(super) fn captions(prefs: &DesktopPrefs) -> Rc<[String]> {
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

/// The room icons have within `size`, and the grid of cells of `cell` size
/// on it.
pub(super) fn grid_on(
    size: (f64, f64),
    cell: (f32, f32),
    prefs: &DesktopPrefs,
) -> (Point, placement::Grid) {
    let area = Point::new(size.0.max(f64::from(cell.0)), size.1.max(f64::from(cell.1)));
    let spacing = f64::from(prefs.icon_spacing);
    let grid = placement::Grid::new(
        area,
        Point::new(f64::from(cell.0) + spacing, f64::from(cell.1) + spacing),
        EDGE,
    )
    .aligned_right(prefs.alignment == Alignment::Right);
    (area, grid)
}

impl Desktop {
    /// The icons on the display named `output` and where each stands, with
    /// the grid they stand on.
    pub(super) fn tiles_on(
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

    /// The icons on the display named `output` and where each stands, keeping
    /// file indices directly to avoid name scans during rubber-band selection.
    fn placed_items_on(
        &self,
        entries: &[FileEntry],
        output: &str,
    ) -> Option<(placement::Grid, Vec<(PlacedItem, Point)>)> {
        let prefs = crate::prefs::desktop();
        let by_output = self.items_by_output(entries);
        let items = by_output.get(output)?;
        let shown = self.outputs.iter().find(|shown| shown.name == output)?;
        let cell = self.cell_size(&prefs);
        let (_, grid, placed) = self.arranged(shown, items, cell, &prefs);
        let tiles = items
            .iter()
            .filter_map(|item| {
                let at = *placed.get(&item.place())?;
                let placed_item = match item {
                    Item::File(idx, _) => PlacedItem::File(*idx),
                    Item::Special(special) => PlacedItem::Special(special.id.clone()),
                };
                Some((placed_item, at))
            })
            .collect();
        Some((grid, tiles))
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
        let Some((grid, tiles)) = self.placed_items_on(entries, output) else {
            return (Vec::new(), Vec::new());
        };
        let size = grid.cell_size();
        let (left, right) = (f64::from(from.0.min(to.0)), f64::from(from.0.max(to.0)));
        let (top, bottom) = (f64::from(from.1.min(to.1)), f64::from(from.1.max(to.1)));
        let mut files = Vec::new();
        let mut places = Vec::new();
        for (item, at) in tiles {
            let touched =
                at.x < right && at.x + size.x > left && at.y < bottom && at.y + size.y > top;
            if !touched {
                continue;
            }
            match item {
                PlacedItem::File(idx) => files.push(idx),
                PlacedItem::Special(id) => places.push(id),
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
    pub(super) fn arranged(
        &self,
        output: &DesktopOutput,
        items: &[Item<'_>],
        cell: (f32, f32),
        prefs: &DesktopPrefs,
    ) -> (Point, placement::Grid, HashMap<Place, Point>) {
        let (area, grid) = grid_on(self.surface_size(output), cell, prefs);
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
            let (area, grid) = grid_on(self.surface_size(output), cell, &prefs);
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
