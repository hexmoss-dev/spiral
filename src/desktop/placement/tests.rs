use super::*;

/// Three columns and two rows of 100 by 100, inside a margin of 10.
fn grid() -> Grid {
    Grid::new(Point::new(320.0, 220.0), Point::new(100.0, 100.0), 10.0)
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(std::string::ToString::to_string).collect()
}

fn kept(places: &[(&str, f64, f64)]) -> HashMap<String, Point> {
    places
        .iter()
        .map(|&(n, x, y)| (n.to_string(), Point::new(x, y)))
        .collect()
}

fn cell_of(grid: &Grid, placed: &HashMap<String, Point>, name: &str) -> Cell {
    grid.cell_at(placed[name])
}

#[test]
fn the_grid_holds_the_whole_cells_that_fit_inside_the_margin() {
    let grid = grid();
    assert_eq!((grid.columns(), grid.rows()), (3, 2));
    assert_eq!(grid.origin((2, 1)), Point::new(210.0, 110.0));
    // Too small for one cell, it still has one.
    let tiny = Grid::new(Point::new(50.0, 50.0), Point::new(100.0, 100.0), 10.0);
    assert_eq!((tiny.columns(), tiny.rows()), (1, 1));
}

#[test]
fn the_cells_share_out_what_is_left_so_the_last_lies_at_the_margin() {
    let grid = Grid::new(Point::new(350.0, 250.0), Point::new(100.0, 100.0), 10.0);
    assert_eq!((grid.columns(), grid.rows()), (3, 2));
    assert_eq!(grid.cell_size(), Point::new(110.0, 115.0));
    assert_eq!(grid.origin((2, 1)), Point::new(230.0, 125.0));
    let right = grid.aligned_right(true);
    assert_eq!(right.origin((0, 0)), Point::new(230.0, 10.0));
    assert_eq!(right.origin((2, 0)), Point::new(10.0, 10.0));
}

#[test]
fn aligned_right_the_first_column_is_at_the_right_edge() {
    let grid = grid().aligned_right(true);
    assert_eq!(grid.origin((0, 0)), Point::new(210.0, 10.0));
    assert_eq!(grid.origin((2, 1)), Point::new(10.0, 110.0));
    assert_eq!(grid.cell_at(Point::new(205.0, 14.0)), (0, 0));
    let items = names(&["a", "b", "c"]);
    let placed = arrange(&grid, Arrangement::Grid, &items, &HashMap::new());
    assert_eq!(placed["a"], Point::new(210.0, 10.0));
    assert_eq!(placed["c"], Point::new(110.0, 10.0));
}

#[test]
fn a_tile_kept_in_cells_stays_in_its_cell_as_the_cells_grow() {
    for right in [false, true] {
        let small = grid().aligned_right(right);
        let large = Grid::new(Point::new(320.0, 220.0), Point::new(150.0, 100.0), 10.0)
            .aligned_right(right);
        let kept = small.in_cells(small.origin((1, 1)));
        assert_eq!(kept, Point::new(1.0, 1.0));
        assert_eq!(large.cell_at(large.at_cells(kept)), (1, 1));
        assert_eq!(large.at_cells(kept), large.origin((1, 1)));
    }
}

#[test]
fn aligned_right_freely_placed_icons_cover_the_cells_under_them() {
    let grid = grid().aligned_right(true);
    let items = names(&["a", "b", "c"]);
    let placed = arrange(
        &grid,
        Arrangement::Free,
        &items,
        &kept(&[("a", 160.0, 10.0)]),
    );
    // "a" lies over the first two columns of the top row, so the others go under it.
    assert_eq!(cell_of(&grid, &placed, "b"), (0, 1));
    assert_eq!(cell_of(&grid, &placed, "c"), (1, 1));
}

#[test]
fn new_icons_fill_a_column_before_the_next() {
    let grid = grid();
    let items = names(&["a", "b", "c", "d"]);
    let placed = arrange(&grid, Arrangement::Grid, &items, &HashMap::new());
    let cells: Vec<Cell> = items.iter().map(|n| cell_of(&grid, &placed, n)).collect();
    assert_eq!(cells, [(0, 0), (0, 1), (1, 0), (1, 1)]);
}

#[test]
fn a_kept_place_holds_and_new_icons_go_around_it() {
    let grid = grid();
    let items = names(&["new", "moved"]);
    let placed = arrange(
        &grid,
        Arrangement::Grid,
        &items,
        &kept(&[("moved", 12.0, 8.0)]),
    );
    assert_eq!(cell_of(&grid, &placed, "moved"), (0, 0));
    assert_eq!(cell_of(&grid, &placed, "new"), (0, 1));
}

#[test]
fn two_kept_in_one_cell_part_to_the_nearest_free_one() {
    let grid = grid();
    let items = names(&["a", "b"]);
    let placed = arrange(
        &grid,
        Arrangement::Grid,
        &items,
        &kept(&[("a", 110.0, 10.0), ("b", 115.0, 12.0)]),
    );
    assert_eq!(cell_of(&grid, &placed, "a"), (1, 0));
    assert_eq!(cell_of(&grid, &placed, "b"), (0, 0));
}

#[test]
fn arranged_by_the_sort_the_kept_places_do_not_count() {
    let grid = grid();
    let items = names(&["b", "a"]);
    let placed = arrange(
        &grid,
        Arrangement::Auto,
        &items,
        &kept(&[("a", 210.0, 110.0)]),
    );
    assert_eq!(cell_of(&grid, &placed, "b"), (0, 0));
    assert_eq!(cell_of(&grid, &placed, "a"), (0, 1));
}

#[test]
fn a_full_grid_piles_the_rest_in_its_last_cell() {
    let grid = grid();
    let items: Vec<String> = (0..8).map(|n| n.to_string()).collect();
    let placed = arrange(&grid, Arrangement::Grid, &items, &HashMap::new());
    assert_eq!(cell_of(&grid, &placed, "6"), (2, 1));
    assert_eq!(cell_of(&grid, &placed, "7"), (2, 1));
}

#[test]
fn freely_placed_icons_stay_to_the_pixel_inside_the_area() {
    let grid = grid();
    let items = names(&["a", "b", "c"]);
    let placed = arrange(
        &grid,
        Arrangement::Free,
        &items,
        &kept(&[("a", 47.0, 13.0), ("b", 900.0, -40.0)]),
    );
    assert_eq!(placed["a"], Point::new(47.0, 13.0));
    assert_eq!(placed["b"], Point::new(210.0, 10.0));
    // The new one takes a cell neither of them covers any of.
    assert_eq!(cell_of(&grid, &placed, "c"), (2, 1));
}

#[test]
fn icons_moved_together_keep_their_places_to_each_other() {
    let grid = grid();
    let items = names(&["a", "b", "c"]);
    let placed = arrange(&grid, Arrangement::Grid, &items, &HashMap::new());
    let moved = move_by(
        &grid,
        Arrangement::Grid,
        &placed,
        &names(&["a", "b"]),
        Point::new(200.0, 0.0),
    );
    assert_eq!(cell_of(&grid, &moved, "a"), (2, 0));
    assert_eq!(cell_of(&grid, &moved, "b"), (2, 1));
    assert_eq!(cell_of(&grid, &moved, "c"), (1, 0));
}

#[test]
fn an_icon_moved_onto_another_takes_the_nearest_free_cell() {
    let grid = grid();
    let items = names(&["a", "b", "c", "d"]);
    let placed = arrange(&grid, Arrangement::Grid, &items, &HashMap::new());
    let moved = move_by(
        &grid,
        Arrangement::Grid,
        &placed,
        &names(&["a"]),
        Point::new(100.0, 100.0),
    );
    assert_eq!(cell_of(&grid, &moved, "d"), (1, 1));
    assert_eq!(cell_of(&grid, &moved, "a"), (2, 1));
}

#[test]
fn nothing_moves_while_the_sort_arranges_the_icons() {
    let grid = grid();
    let items = names(&["a"]);
    let placed = arrange(&grid, Arrangement::Auto, &items, &HashMap::new());
    let moved = move_by(
        &grid,
        Arrangement::Auto,
        &placed,
        &items,
        Point::new(100.0, 100.0),
    );
    assert_eq!(moved, placed);
}

#[test]
fn a_free_move_goes_to_the_pixel_and_stops_at_the_edge() {
    let grid = grid();
    let items = names(&["a"]);
    let placed = arrange(
        &grid,
        Arrangement::Free,
        &items,
        &kept(&[("a", 20.0, 20.0)]),
    );
    let moved = move_by(
        &grid,
        Arrangement::Free,
        &placed,
        &items,
        Point::new(33.0, 500.0),
    );
    assert_eq!(moved["a"], Point::new(53.0, 110.0));
}

#[test]
fn places_kept_for_another_size_are_scaled_to_this_one() {
    let from = Point::new(1000.0, 500.0);
    let to = Point::new(2000.0, 1000.0);
    let scaled = rescale(&kept(&[("a", 100.0, 50.0)]), from, to);
    assert_eq!(scaled["a"], Point::new(200.0, 100.0));
}

#[test]
fn arrangements_are_kept_by_their_nicks() {
    for (nick, arrangement) in [
        ("grid", Arrangement::Grid),
        ("auto", Arrangement::Auto),
        ("free", Arrangement::Free),
    ] {
        assert_eq!(Arrangement::from_nick(nick), Some(arrangement));
    }
    assert_eq!(Arrangement::from_nick("spiral"), None);
}

fn tiles(at: &[(&'static str, f64, f64)]) -> Vec<(&'static str, Point)> {
    at.iter()
        .map(|&(name, x, y)| (name, Point::new(x, y)))
        .collect()
}

const RIGHT: (f64, f64) = (1.0, 0.0);
const DOWN: (f64, f64) = (0.0, 1.0);

#[test]
fn the_first_arrow_picks_the_icon_in_the_corner_the_icons_start_at() {
    let left = grid();
    let shown = tiles(&[("c", 210.0, 10.0), ("b", 10.0, 110.0), ("a", 10.0, 10.0)]);
    assert_eq!(neighbour(&left, &shown, None, DOWN), Some("a"));
    let right = grid().aligned_right(true);
    assert_eq!(neighbour(&right, &shown, None, DOWN), Some("c"));
    // A column is filled before the next, so down the first column comes first.
    let shown = tiles(&[("top", 110.0, 10.0), ("under", 10.0, 110.0)]);
    assert_eq!(neighbour(&left, &shown, None, RIGHT), Some("under"));
}

#[test]
fn a_cursor_on_an_icon_gone_counts_as_none() {
    let shown = tiles(&[("b", 110.0, 10.0), ("a", 10.0, 10.0)]);
    assert_eq!(neighbour(&grid(), &shown, Some(&"drive"), RIGHT), Some("a"));
    assert_eq!(neighbour(&grid(), &[], Some(&"drive"), RIGHT), None);
}

#[test]
fn an_arrow_keeps_to_the_row_before_it_goes_aslant() {
    let shown = tiles(&[
        ("a", 10.0, 10.0),
        ("far", 210.0, 10.0),
        ("aslant", 110.0, 110.0),
    ]);
    assert_eq!(neighbour(&grid(), &shown, Some(&"a"), RIGHT), Some("far"));
    assert_eq!(neighbour(&grid(), &shown, Some(&"a"), DOWN), Some("aslant"));
}

#[test]
fn an_arrow_past_the_last_icon_that_way_goes_nowhere() {
    let shown = tiles(&[("a", 10.0, 10.0), ("b", 110.0, 10.0)]);
    assert_eq!(neighbour(&grid(), &shown, Some(&"b"), RIGHT), None);
    assert_eq!(
        neighbour(&grid(), &shown, Some(&"b"), (-1.0, 0.0)),
        Some("a")
    );
    // An icon freely placed a pixel off the row is not further along it.
    let shown = tiles(&[("a", 10.0, 10.0), ("nudged", 10.4, 120.0)]);
    assert_eq!(neighbour(&grid(), &shown, Some(&"a"), RIGHT), None);
}
