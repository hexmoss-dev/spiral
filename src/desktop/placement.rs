//! Where the icons of the desktop go: a grid of cells over the area, filled a column at a
//! time from the top right or left, and the three ways of arranging them on it.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hash};

/// A point or a size in the desktop's logical pixels, from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// A cell of the grid: its column and its row.
pub type Cell = (usize, usize);

/// How the icons are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Arrangement {
    /// On the cells of the grid, each where it was put.
    #[default]
    Grid,
    /// On the cells of the grid in the order of the sort, none out of place.
    Auto,
    /// Anywhere, to the pixel.
    Free,
}

impl Arrangement {
    pub fn from_nick(nick: &str) -> Option<Self> {
        match nick {
            "grid" => Some(Self::Grid),
            "auto" => Some(Self::Auto),
            "free" => Some(Self::Free),
            _ => None,
        }
    }
}

/// The cells over an area: as many whole cells as fit inside its margin, at least one,
/// sharing out what is left over, so the last column and row lie at the margin as the first
/// do. The first column is at the left, or at the right when the grid is aligned there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    area: Point,
    cell: Point,
    margin: f64,
    columns: usize,
    rows: usize,
    right: bool,
}

impl Grid {
    pub fn new(area: Point, cell: Point, margin: f64) -> Self {
        let cell = Point::new(cell.x.max(1.0), cell.y.max(1.0));
        let fit =
            |length: f64, step: f64| ((length - 2.0 * margin) / step).floor().max(1.0) as usize;
        let (columns, rows) = (fit(area.x, cell.x), fit(area.y, cell.y));
        let spread = |length: f64, step: f64, count: usize| {
            ((length - 2.0 * margin) / count as f64).max(step)
        };
        Self {
            area,
            cell: Point::new(
                spread(area.x, cell.x, columns),
                spread(area.y, cell.y, rows),
            ),
            margin,
            columns,
            rows,
            right: false,
        }
    }

    /// The grid with its first column at the right edge when `right` is set.
    #[must_use]
    pub fn aligned_right(self, right: bool) -> Self {
        Self { right, ..self }
    }

    /// The left edge of a tile at `x` seen from the side the grid starts at, the same
    /// measure from either side, so going there and back gives `x` again.
    pub fn seen_from_start(&self, x: f64) -> f64 {
        if self.right {
            self.area.x - self.cell.x - x
        } else {
            x
        }
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn cell_size(&self) -> Point {
        self.cell
    }

    /// The top left corner of `cell`.
    pub fn origin(&self, (column, row): Cell) -> Point {
        Point::new(
            self.seen_from_start(self.margin + column as f64 * self.cell.x),
            self.margin + row as f64 * self.cell.y,
        )
    }

    /// Where a tile at `point` is in cells from the corner the grid starts at, as places are
    /// kept: a tile stays in its cell whatever size the cells have.
    pub fn in_cells(&self, point: Point) -> Point {
        Point::new(
            (self.seen_from_start(point.x) - self.margin) / self.cell.x,
            (point.y - self.margin) / self.cell.y,
        )
    }

    /// The top left corner of a tile `cells` from the corner the grid starts at.
    pub fn at_cells(&self, cells: Point) -> Point {
        Point::new(
            self.seen_from_start(self.margin + cells.x * self.cell.x),
            self.margin + cells.y * self.cell.y,
        )
    }

    /// The cell whose middle is nearest a tile whose top left corner is at `point`.
    pub fn cell_at(&self, point: Point) -> Cell {
        let index = |at: f64, step: f64, count: usize| {
            (((at - self.margin) / step).round().max(0.0) as usize).min(count - 1)
        };
        (
            index(self.seen_from_start(point.x), self.cell.x, self.columns),
            index(point.y, self.cell.y, self.rows),
        )
    }

    /// Every cell, a column at a time from the top of the first.
    pub fn cells(&self) -> impl Iterator<Item = Cell> + '_ {
        (0..self.columns).flat_map(move |column| (0..self.rows).map(move |row| (column, row)))
    }

    /// The free cell nearest `wanted`, the one earliest in column order among those as near.
    pub fn nearest_free(&self, wanted: Cell, taken: &HashSet<Cell>) -> Option<Cell> {
        let distance = |(column, row): Cell| {
            let dx = column as f64 - wanted.0 as f64;
            let dy = row as f64 - wanted.1 as f64;
            dx * dx + dy * dy
        };
        self.cells()
            .filter(|cell| !taken.contains(cell))
            .min_by(|a, b| distance(*a).total_cmp(&distance(*b)))
    }

    /// A tile put at `point`, moved as little as it takes to lie wholly inside the margin.
    pub fn inside(&self, point: Point) -> Point {
        let clamp = |at: f64, length: f64, step: f64| {
            at.clamp(self.margin, (length - self.margin - step).max(self.margin))
        };
        Point::new(
            clamp(point.x, self.area.x, self.cell.x),
            clamp(point.y, self.area.y, self.cell.y),
        )
    }
}

/// Where each of `items`, given in the order of the sort, goes: from `kept`, the places
/// they were left in, as `arrangement` has it. Items with no place take the first free
/// cells; when the grid is full the rest share its last cell.
pub fn arrange<K: Hash + Eq + Clone, S: BuildHasher>(
    grid: &Grid,
    arrangement: Arrangement,
    items: &[K],
    kept: &HashMap<K, Point, S>,
) -> HashMap<K, Point> {
    let last = (grid.columns() - 1, grid.rows() - 1);
    let mut placed = HashMap::with_capacity(items.len());
    match arrangement {
        Arrangement::Auto => {
            let mut cells = grid.cells();
            for item in items {
                let cell = cells.next().unwrap_or(last);
                placed.insert(item.clone(), grid.origin(cell));
            }
        }
        Arrangement::Grid => {
            let mut taken = HashSet::new();
            for item in items {
                if let Some(&point) = kept.get(item) {
                    let cell = grid
                        .nearest_free(grid.cell_at(point), &taken)
                        .unwrap_or(last);
                    taken.insert(cell);
                    placed.insert(item.clone(), grid.origin(cell));
                }
            }
            fill_free_cells(grid, items, &mut placed, &mut taken);
        }
        Arrangement::Free => {
            let mut taken = HashSet::new();
            for item in items {
                if let Some(&point) = kept.get(item) {
                    let point = grid.inside(point);
                    taken.extend(cells_under(grid, point));
                    placed.insert(item.clone(), point);
                }
            }
            fill_free_cells(grid, items, &mut placed, &mut taken);
        }
    }
    placed
}

/// Moves `moved` by `by` from where they are in `placed`, keeping their places relative to
/// each other, and settles them as `arrangement` has it; the rest stay. Nothing moves when
/// the icons are arranged by the sort.
pub fn move_by<K: Hash + Eq + Clone, S: BuildHasher>(
    grid: &Grid,
    arrangement: Arrangement,
    placed: &HashMap<K, Point, S>,
    moved: &[K],
    by: Point,
) -> HashMap<K, Point> {
    let mut result: HashMap<K, Point> = placed.iter().map(|(k, &v)| (k.clone(), v)).collect();
    if arrangement == Arrangement::Auto {
        return result;
    }
    let shifted = |item: &K| {
        placed
            .get(item)
            .map(|at| grid.inside(Point::new(at.x + by.x, at.y + by.y)))
    };
    if arrangement == Arrangement::Free {
        for item in moved {
            if let Some(point) = shifted(item) {
                result.insert(item.clone(), point);
            }
        }
        return result;
    }
    let moving: HashSet<&K> = moved.iter().collect();
    let mut taken: HashSet<Cell> = placed
        .iter()
        .filter(|(item, _)| !moving.contains(item))
        .map(|(_, &point)| grid.cell_at(point))
        .collect();
    for item in moved {
        let Some(point) = shifted(item) else {
            continue;
        };
        let cell = grid
            .nearest_free(grid.cell_at(point), &taken)
            .unwrap_or_else(|| grid.cell_at(point));
        taken.insert(cell);
        result.insert(item.clone(), grid.origin(cell));
    }
    result
}

/// Places kept for an area `from` large, made to fit one `to` large by scaling them.
pub fn rescale<K: Hash + Eq + Clone, S: BuildHasher>(
    kept: &HashMap<K, Point, S>,
    from: Point,
    to: Point,
) -> HashMap<K, Point> {
    let (sx, sy) = (to.x / from.x.max(1.0), to.y / from.y.max(1.0));
    kept.iter()
        .map(|(item, point)| (item.clone(), Point::new(point.x * sx, point.y * sy)))
        .collect()
}

/// The tile nearest `from`'s in the direction `(dx, dy)`, or the first of all, in the corner
/// the icons start at, when `from` is none of `tiles`.
pub fn neighbour<K: PartialEq + Clone>(
    grid: &Grid,
    tiles: &[(K, Point)],
    from: Option<&K>,
    (dx, dy): (f64, f64),
) -> Option<K> {
    let at = from.and_then(|from| tiles.iter().find(|(k, _)| k == from).map(|(_, at)| *at));
    let Some(at) = at else {
        return tiles
            .iter()
            .min_by(|(_, a), (_, b)| {
                let (a, b) = (grid.in_cells(*a), grid.in_cells(*b));
                a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y))
            })
            .map(|(k, _)| k.clone());
    };
    tiles
        .iter()
        .filter(|(k, _)| Some(k) != from)
        .filter_map(|(k, to)| {
            let (x, y) = (to.x - at.x, to.y - at.y);
            let along = x * dx + y * dy;
            if along <= 0.5 {
                return None;
            }
            let across = (x * dy - y * dx).abs();
            Some((k, along + 2.0 * across))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(k, _)| k.clone())
}

/// The cells a tile at `point` covers some of.
fn cells_under(grid: &Grid, point: Point) -> impl Iterator<Item = Cell> {
    let cell = grid.cell_size();
    let (x0, y0) = (grid.seen_from_start(point.x), point.y);
    let (x1, y1) = (x0 + cell.x - 1.0, y0 + cell.y - 1.0);
    let corners = [
        Point::new(x0, y0),
        Point::new(x1, y0),
        Point::new(x0, y1),
        Point::new(x1, y1),
    ];
    let floor = |p: Point| {
        let index = |at: f64, step: f64, count: usize| {
            (((at - grid.margin) / step).floor().max(0.0) as usize).min(count - 1)
        };
        (
            index(p.x, cell.x, grid.columns()),
            index(p.y, cell.y, grid.rows()),
        )
    };
    let set: HashSet<Cell> = corners.into_iter().map(floor).collect();
    set.into_iter()
}

fn fill_free_cells<K: Hash + Eq + Clone>(
    grid: &Grid,
    items: &[K],
    placed: &mut HashMap<K, Point>,
    taken: &mut HashSet<Cell>,
) {
    let last = (grid.columns() - 1, grid.rows() - 1);
    let mut free = grid
        .cells()
        .filter(|cell| !taken.contains(cell))
        .collect::<Vec<_>>()
        .into_iter();
    for item in items {
        if placed.contains_key(item) {
            continue;
        }
        let cell = free.next().unwrap_or(last);
        taken.insert(cell);
        placed.insert(item.clone(), grid.origin(cell));
    }
}

#[cfg(test)]
mod tests;
