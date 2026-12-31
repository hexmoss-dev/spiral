//! View modes, sorting, zoom, selection, and context menu triggers for [`SpiralApp`].

use super::COLUMN_LEAST;
use super::DOUBLE_CLICK_MS;
use super::GRID_ZOOM_SIZES;
use super::LIST_ZOOM_SIZES;
use super::SpiralApp;
use super::ctrl_held;
use super::toolbar;
use super::zoom_steps;
use crate::disks::DiskDevice;
use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::enums::ViewMode;
use crate::location::Location;
use crate::ui::state::BandPick;
use crate::ui::state::ContextMenu;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::SidebarMenuTarget;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use meridian_toolkit::App;
use meridian_toolkit::Modifiers;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

impl SpiralApp {
    fn apply_view_mode(&mut self, wid: WindowId, mode: Option<ViewMode>) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let pane = w.pane_mut();
        if pane.location == Location::Computer {
            let next_list = match mode {
                Some(ViewMode::Grid) => false,
                Some(ViewMode::List) => true,
                Some(ViewMode::Columns) => return,
                None => !pane.computer_list_mode,
            };
            if pane.computer_list_mode != next_list {
                pane.computer_list_mode = next_list;
                pane.scroll.reset();
            }
            if crate::prefs::remember_view() {
                let remembered = if next_list {
                    ViewMode::List
                } else {
                    ViewMode::Grid
                };
                crate::prefs::set_remembered_view(
                    &pane.location.to_uri(),
                    remembered,
                    pane.sort_key,
                    pane.sort_reversed,
                );
            }
            return;
        }
        let next_mode = mode.unwrap_or_else(|| pane.view_mode.next());
        if pane.view_mode != next_mode {
            pane.view_mode = next_mode;
            pane.scroll.reset();
        }
        pane.unfold();
        if crate::prefs::remember_view() {
            crate::prefs::set_remembered_view(
                &pane.location.to_uri(),
                next_mode,
                pane.sort_key,
                pane.sort_reversed,
            );
        }
        crate::prefs::change_views(|v| v.view_mode = next_mode);
    }

    pub(super) fn on_cycle_view_mode(&mut self, wid: WindowId) {
        self.apply_view_mode(wid, None);
    }

    pub(super) fn on_set_view_mode(&mut self, wid: WindowId, mode: ViewMode) {
        self.apply_view_mode(wid, Some(mode));
    }

    pub(super) fn on_set_sort(&mut self, wid: WindowId, key: SortKey, reversed: bool) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.sort_key = key;
            pane.sort_reversed = reversed;
            w.context_menu = None;
        }
        self.resort_pane(wid);
    }

    pub(super) fn on_toggle_sort_column(&mut self, wid: WindowId, key: SortKey) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            if pane.sort_key == key {
                pane.sort_reversed = !pane.sort_reversed;
            } else {
                pane.sort_key = key;
                pane.sort_reversed = false;
            }
        }
        self.resort_pane(wid);
    }

    pub(super) fn on_toggle_hidden(&mut self, wid: WindowId) {
        if let Some((ti, pi)) = self.win_mut(wid).map(|w| {
            let pane = w.pane_mut();
            pane.show_hidden = !pane.show_hidden;
            pane.strip.clear();
            pane.strip_next = None;
            if pane.search_open && !pane.search.is_empty() {
                pane.stop_search();
                pane.search_again = true;
                pane.search_results = Some(Rc::new(Vec::new()));
            }
            let val = pane.show_hidden;
            crate::prefs::change_views(|v| v.show_hidden = val);
            w.context_menu = None;
            (w.active_tab, w.tab().active_pane)
        }) {
            self.load_pane(wid, ti, pi);
        }
    }

    pub(super) fn on_zoom_pane(&mut self, wid: WindowId, pane_idx: usize, steps: i32) {
        if let Some(pane) = self
            .win_mut(wid)
            .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
        {
            zoom_pane_steps(pane, steps);
        }
    }

    pub(super) fn on_zoom_reset(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.grid_zoom = 96;
            pane.list_zoom = 32;
            crate::prefs::change_views(|v| {
                v.grid_zoom = 96;
                v.list_zoom = 32;
            });
        }
    }

    pub(super) fn on_toggle_tree_dir(&mut self, wid: WindowId, pane_idx: usize, dir: PathBuf) {
        let read = self.win_mut(wid).and_then(|w| {
            let pane = w.tab_mut().panes.get_mut(pane_idx)?;
            if Rc::make_mut(&mut pane.expanded_dirs).remove(&dir) {
                pane.unfold();
                return None;
            }
            Rc::make_mut(&mut pane.expanded_dirs).insert(dir.clone());
            Some((pane.show_hidden, pane.sort_key, pane.sort_reversed))
        });
        if let Some((show_hidden, sort_key, sort_reversed)) = read {
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let location = Location::Path(dir.clone());
                let listing = blocking::unblock(move || {
                    crate::folder::load(&location, show_hidden, sort_key, sort_reversed)
                })
                .await;
                sender.send(Message::TreeDirLoaded(wid, pane_idx, dir, listing.entries));
            })
            .detach();
        }
    }

    pub(super) fn on_unfold_at_cursor(&mut self, wid: WindowId, pane_idx: usize, unfold: bool) {
        let Some(pane) = self.win(wid).and_then(|w| w.tab().panes.get(pane_idx)) else {
            return;
        };
        let rows = pane.visible_entries();
        let Some(at) = pane
            .cursor
            .as_ref()
            .and_then(|cursor| rows.iter().position(|entry| &entry.path == cursor))
        else {
            return;
        };
        let entry = &rows[at];
        let unfolded = pane.expanded_dirs.contains(&entry.path);
        let depth = pane.depth(at);
        let next = if entry.is_dir && unfold != unfolded {
            Message::ToggleTreeDir(wid, pane_idx, entry.path.clone())
        } else if !unfold && depth > 0 {
            let Some(holder) = (0..at).rev().find(|&row| pane.depth(row) < depth) else {
                return;
            };
            Message::Step(wid, pane_idx, holder, Modifiers::default())
        } else {
            return;
        };
        App::update(self, next);
    }

    pub(super) fn on_tree_dir_loaded(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        dir: PathBuf,
        entries: Vec<FileEntry>,
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(pane) = w.tab_mut().panes.get_mut(pane_idx)
            && pane.expanded_dirs.contains(&dir)
        {
            pane.expanded_children.insert(dir, entries);
            pane.unfold();
        }
    }

    pub(super) fn on_navigate_choosing(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        location: Location,
        path: PathBuf,
    ) {
        if let Location::Path(folder) = location {
            self.reveal_in_pane(wid, pane_idx, folder, vec![path]);
            return;
        }
        self.navigate_pane(wid, pane_idx, location);
        if let Some(pane) = self
            .win_mut(wid)
            .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
        {
            pane.show_once_read(vec![path]);
        }
    }

    pub(super) fn on_strip_loaded(&mut self, win: WindowId, dir: &Path, entries: Vec<FileEntry>) {
        if let Some(w) = self.win_mut(win) {
            let shared = Rc::new(entries);
            let panes = w.tabs.iter_mut().flat_map(|t| &mut t.panes);
            let columns = panes.flat_map(|p| p.strip.iter_mut().chain(&mut p.strip_next));
            for column in columns.filter(|c| c.dir == dir) {
                column.entries = Some(Rc::clone(&shared));
            }
        }
    }

    pub(super) fn on_strip_next_due(&mut self, wid: WindowId, dir: PathBuf) {
        let hidden = self.win(wid).and_then(|w| {
            w.tabs
                .iter()
                .flat_map(|t| &t.panes)
                .find(|p| {
                    p.strip_next
                        .as_ref()
                        .is_some_and(|c| c.dir == dir && c.entries.is_none())
                })
                .map(|p| p.show_hidden)
        });
        if let Some(hidden) = hidden {
            self.read_strip_column(wid, dir, hidden);
        }
    }

    pub(super) fn on_item_click(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        idx: usize,
        mods: Modifiers,
    ) {
        let single_click = crate::prefs::single_click();
        let mut activate: Option<FileEntry> = None;
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let tab = w.tab_mut();
            if tab.active_pane != pane_idx {
                tab.pane_mut().cancel_location_edit();
            }
            tab.active_pane = pane_idx;
            let pane = tab.pane_mut();
            pane.cancel_location_edit();
            pane.cursor = pane
                .visible_entries()
                .get(idx)
                .map(|entry| entry.path.clone());
            if pane.selection_mode {
                let pick = Modifiers {
                    control: true,
                    shift: mods.shift,
                    ..Modifiers::default()
                };
                pane.selection_mut().press(idx, pick);
            } else if mods.control || mods.shift {
                pane.selection_mut().press(idx, mods);
            } else {
                let now = Instant::now();
                let is_double = pane.last_click.is_some_and(|(last_idx, at)| {
                    last_idx == idx && now.duration_since(at).as_millis() <= DOUBLE_CLICK_MS
                });
                pane.selection_mut().press(idx, Modifiers::default());
                pane.last_click = Some((idx, now));
                if single_click || is_double {
                    pane.last_click = None;
                    activate = pane.visible_entries().get(idx).cloned();
                }
            }
        }
        if let Some(entry) = activate {
            self.activate_entry(wid, pane_idx, entry);
        } else {
            self.refresh_details_metadata(wid);
        }
    }

    pub(super) fn on_band_select(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        band: BandPick,
    ) -> bool {
        let mut changed = false;
        if let Some(w) = self.win_mut(wid) {
            if w.context_menu.take().is_some() {
                changed = true;
            }
            let tab = w.tab_mut();
            if tab.active_pane != pane_idx {
                tab.pane_mut().cancel_location_edit();
                tab.active_pane = pane_idx;
                changed = true;
            }
            let pane = tab.pane_mut();
            if pane.location_editing {
                pane.cancel_location_edit();
                changed = true;
            }
            let base = pane
                .band_base
                .get_or_insert_with(|| Rc::clone(&pane.selection));
            let mut selection = (**base).clone();
            let band_keys = if pane.selection_mode {
                Modifiers {
                    control: true,
                    ..band.keys
                }
            } else {
                band.keys
            };
            selection.band(band.cells, band_keys);
            if selection != *pane.selection {
                pane.selection = Rc::new(selection);
                changed = true;
            }
            if band.ended {
                pane.band_base = None;
            }
        }
        if changed {
            self.refresh_details_metadata(wid);
        }
        changed
    }

    pub(super) fn on_column_resize(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        key: &'static str,
        width: f32,
        wider: f32,
        ended: bool,
    ) {
        if let Some(w) = self.win_mut(wid) {
            let tab = w.tab_mut();
            tab.active_pane = pane_idx;
            let pane = tab.pane_mut();
            let from = *pane.resized_from.get_or_insert(width);
            Rc::make_mut(&mut pane.column_widths).insert(key, (from + wider).max(COLUMN_LEAST));
            if ended {
                pane.resized_from = None;
            }
        }
    }

    pub(super) fn on_step(&mut self, wid: WindowId, pane_idx: usize, to: usize, keys: Modifiers) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let tab = w.tab_mut();
            if tab.active_pane != pane_idx {
                tab.pane_mut().cancel_location_edit();
            }
            tab.active_pane = pane_idx;
            let pane = tab.pane_mut();
            pane.cancel_location_edit();
            pane.cursor = pane
                .visible_entries()
                .get(to)
                .map(|entry| entry.path.clone());
            pane.stepped += 1;
            // Selection Mode preserves multi-selection across arrow steps; outside it,
            // Ctrl alone moves the cursor without altering selection.
            if pane.selection_mode {
                if keys.shift {
                    let pick = Modifiers {
                        control: true,
                        shift: true,
                        ..Modifiers::default()
                    };
                    pane.selection_mut().press(to, pick);
                }
            } else if keys.shift || !keys.control {
                pane.selection_mut().press(to, keys);
            }
        }
        self.refresh_details_metadata(wid);
    }

    pub(super) fn on_toggle_cursor(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            let at = pane.cursor.as_ref().and_then(|cursor| {
                pane.visible_entries()
                    .iter()
                    .position(|entry| &entry.path == cursor)
            });
            if let Some(at) = at {
                let ctrl = Modifiers {
                    control: true,
                    ..Modifiers::default()
                };
                pane.selection_mut().press(at, ctrl);
            }
        }
        self.refresh_details_metadata(wid);
    }

    pub(super) fn on_type_to_search(&mut self, wid: WindowId, typed: &str) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let pane = w.pane_mut();
        if pane.location == Location::Computer || pane.selection_mode {
            return;
        }
        pane.cancel_location_edit();
        pane.search_open = true;
        pane.search.text.push_str(typed);
        self.sender.focus_typing(toolbar::search_bar_key(wid));
        self.trigger_search(wid, false);
    }

    pub(super) fn on_item_activate(&mut self, wid: WindowId, pane_idx: usize, idx: usize) {
        let entry = self
            .win(wid)
            .and_then(|w| w.tab().panes.get(pane_idx))
            .and_then(|p| p.visible_entries().get(idx).cloned());
        if let Some(entry) = entry {
            self.activate_entry(wid, pane_idx, entry);
        }
    }

    pub(super) fn on_select_all(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            let entries = pane.visible_entries();
            let n = entries.len();
            let first = entries.first().map(|e| e.path.clone());
            pane.selection_mut().all(n);
            if pane.cursor.is_none() {
                pane.cursor = first;
            }
            w.context_menu = None;
        }
        self.refresh_details_metadata(wid);
    }

    pub(super) fn on_invert_selection(&mut self, wid: WindowId) {
        let ctrl = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            let n = pane.visible_entries().len();
            let selection = pane.selection_mut();
            for i in 0..n {
                selection.press(i, ctrl);
            }
            let first = pane
                .selection
                .chosen()
                .next()
                .and_then(|i| pane.visible_entries().get(i))
                .map(|e| e.path.clone());
            pane.cursor = first;
        }
        self.refresh_details_metadata(wid);
    }

    pub(super) fn on_clear_selection(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.cancel_location_edit();
            pane.clear_selection();
            pane.selection_mode = false;
        }
        self.refresh_details_metadata(wid);
    }

    fn activate_selection_mode(pane: &mut PaneState) {
        pane.location_editing = false;
        pane.location_completion = None;
        pane.selection_mode = true;
    }

    pub(super) fn on_enter_selection_mode(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if w.kind != WindowKind::Desktop && w.pane().supports_selection_mode() {
                Self::activate_selection_mode(w.pane_mut());
            }
        }
    }

    pub(super) fn on_exit_selection_mode(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.selection_mode = false;
            pane.clear_selection();
        }
        self.refresh_details_metadata(wid);
    }

    pub(super) fn on_toggle_selection_mode(&mut self, wid: WindowId) {
        let exited = self.win_mut(wid).is_some_and(|w| {
            w.context_menu = None;
            if w.kind == WindowKind::Desktop || !w.pane().supports_selection_mode() {
                return false;
            }
            let pane = w.pane_mut();
            if pane.selection_mode {
                pane.selection_mode = false;
                pane.clear_selection();
                true
            } else {
                Self::activate_selection_mode(pane);
                false
            }
        });
        if exited {
            self.refresh_details_metadata(wid);
        }
    }

    pub(super) fn on_open_selected(&mut self, wid: WindowId) {
        let items: Vec<(usize, FileEntry)> = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                let pi = w.tab().active_pane;
                w.pane()
                    .selected_entries()
                    .into_iter()
                    .map(|e| (pi, e.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (pi, entry) in items {
            self.activate_entry(wid, pi, entry);
        }
    }

    pub(super) fn on_open_item_menu(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        idx: usize,
        at: (f32, f32),
        by_finger: bool,
    ) {
        if let Some(w) = self.win_mut(wid) {
            w.tab_mut().active_pane = pane_idx;
            let pane = w.pane_mut();
            if !pane.selection.is_chosen(idx) {
                let pick = if pane.selection_mode {
                    ctrl_held()
                } else {
                    Modifiers::default()
                };
                pane.selection_mut().press(idx, pick);
            }
            pane.cursor = pane
                .visible_entries()
                .get(idx)
                .map(|entry| entry.path.clone());
            let paths = pane.selected_paths();
            if !paths.is_empty() {
                w.context_menu = Some(ContextMenu::Item {
                    at,
                    paths,
                    by_finger,
                });
            }
        }
    }

    pub(super) fn on_open_bg_menu(&mut self, wid: WindowId, pane_idx: usize, at: (f32, f32)) {
        if let Some(w) = self.win_mut(wid) {
            w.tab_mut().active_pane = pane_idx;
            if w.pane().location != Location::Computer {
                let dir = w.pane().location.as_path().map(Path::to_path_buf);
                w.context_menu = Some(ContextMenu::Background { at, dir });
            }
        }
    }

    pub(super) fn on_open_sidebar_place_menu(&mut self, target: SidebarMenuTarget) {
        if let Some(w) = self.win_mut(target.win) {
            w.context_menu = Some(ContextMenu::SidebarPlace {
                at: target.at,
                key: target.key,
                location: target.location,
                section: target.section,
                is_bookmark: target.is_bookmark,
                device_id: target.device_id,
                is_hidden: target.is_hidden,
            });
        }
    }

    pub(super) fn on_open_computer_tile_menu(
        &mut self,
        wid: WindowId,
        device: Box<DiskDevice>,
        is_hidden: bool,
        at: (f32, f32),
    ) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = Some(ContextMenu::ComputerTile {
                at,
                device: *device,
                is_hidden,
            });
        }
    }
}

/// Zooms the icons `pane` shows a step, `inward` larger, and starts new
/// views of its kind at that size.
pub(super) fn zoom_pane(pane: &mut PaneState, inward: bool) {
    zoom_pane_steps(pane, if inward { 1 } else { -1 });
}

fn zoom_pane_steps(pane: &mut PaneState, steps: i32) {
    if pane.view_mode == ViewMode::Grid {
        let next = zoom_steps(&GRID_ZOOM_SIZES, pane.grid_zoom, steps);
        if next != pane.grid_zoom {
            pane.grid_zoom = next;
            crate::prefs::change_views(|v| v.grid_zoom = next);
        }
    } else {
        let next = zoom_steps(&LIST_ZOOM_SIZES, pane.list_zoom, steps);
        if next != pane.list_zoom {
            pane.list_zoom = next;
            crate::prefs::change_views(|v| v.list_zoom = next);
        }
    }
}
