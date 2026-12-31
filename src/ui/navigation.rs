//! Pane navigation, location editing, search, and column strips for [`SpiralApp`].

use super::STRIP_NEXT_WAIT;
use super::SpiralApp;
use super::desktop;
use super::loading::is_hidden_path;
use super::toolbar;
use super::views;
use crate::entry::FileEntry;
use crate::enums::ViewMode;
use crate::location::Location;
use crate::search::SearchDate;
use crate::search::SearchKind;
use crate::search::SearchMatch;
use crate::sort;
use crate::tr;
use crate::ui::state::ContextMenu;
use crate::ui::state::Message;
use crate::ui::state::StripColumn;
use crate::ui::state::StripMenuTarget;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use meridian_toolkit::App;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

impl SpiralApp {
    /// What a pane's search found, when it is still the search the pane waits for.
    pub(super) fn search_loaded(
        &mut self,
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        entries: Vec<FileEntry>,
        finished: bool,
    ) {
        let active = self.win_mut(win).is_some_and(|w| {
            let is_active = w.active_tab == tab && w.tab().active_pane == pane;
            let Some(p) = w.tabs.get_mut(tab).and_then(|t| t.panes.get_mut(pane)) else {
                return false;
            };
            if !p.search_open || p.search_gen != generation {
                return false;
            }
            let kept = p.selected_paths();
            let results = Rc::make_mut(p.search_results.get_or_insert_with(|| Rc::new(Vec::new())));
            let folders_first = crate::prefs::folders_first();
            crate::search::merge_results(
                results,
                entries,
                p.location.as_path(),
                &p.search,
                p.sort_key,
                p.sort_reversed,
                folders_first,
            );
            if finished {
                p.searching = false;
            }
            p.select_paths(&kept);
            // The first result is chosen until another is, so Return opens it.
            p.sync_search_cursor();
            is_active
        });
        if active {
            self.refresh_details_metadata(win);
        }
    }

    /// Takes out of the results a pane brought back what has gone since.
    fn prune_search(&self, win: WindowId, tab: usize, pane: usize) {
        let Some((generation, results)) = self
            .win(win)
            .and_then(|w| w.tabs.get(tab)?.panes.get(pane))
            .and_then(|p| Some((p.search_gen, p.search_results.as_ref()?)))
        else {
            return;
        };
        let paths: Vec<PathBuf> = results.iter().map(|e| e.path.clone()).collect();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let gone: Vec<PathBuf> = blocking::unblock(move || {
                paths
                    .into_iter()
                    .filter(|p| {
                        p.symlink_metadata()
                            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    })
                    .collect()
            })
            .await;
            if !gone.is_empty() {
                sender.send(Message::SearchGone {
                    win,
                    tab,
                    pane,
                    generation,
                    gone,
                });
            }
        })
        .detach();
    }

    /// Searches the active pane for its words and filters after a pause;
    /// with `keep`, the results it shows stay and what it finds joins them.
    pub(super) fn trigger_search(&mut self, win_id: WindowId, keep: bool) {
        let Some(w) = self.win_mut(win_id) else {
            return;
        };
        let (tab, pane_idx) = (w.active_tab, w.tab().active_pane);
        let pane = w.pane_mut();
        let mut query = pane.search.clone();
        query.show_hidden = pane.show_hidden;
        query.recursive = crate::prefs::recursive_search_for(&pane.location);
        if query.is_empty() {
            pane.end_search();
            return;
        }
        pane.stop_search();
        pane.search_cancel = crate::search::CancelGuard::new();
        if !keep {
            if pane.search_results.is_none() {
                pane.scroll.reset();
            }
            pane.search_results = Some(Rc::new(Vec::new()));
        }
        let generation = pane.search_gen;
        let Some(root) = pane.location.as_path().map(Path::to_path_buf) else {
            // A list (favorites, tags, recent files, the trash): searched
            // among what it lists.
            let hits = (pane.entries.iter())
                .filter(|e| query.matches_name(e))
                .cloned()
                .collect();
            self.search_loaded(win_id, tab, pane_idx, generation, hits, true);
            return;
        };
        pane.searching = true;
        let cancel = pane.search_cancel.flag();
        let sender = self.sender.clone();
        crate::search::start(root, query, cancel, move |entries, finished| {
            sender.send(Message::SearchLoaded {
                win: win_id,
                tab,
                pane: pane_idx,
                generation,
                entries,
                finished,
            });
        });
    }

    pub(super) fn focus_pane_files(&self, win_id: WindowId, pane_idx: usize) {
        let Some(pane) = self.win(win_id).and_then(|w| w.tab().panes.get(pane_idx)) else {
            return;
        };
        if pane.location == Location::Computer || pane.visible_entries().is_empty() {
            self.sender.focus(views::pane_focus_key(win_id, pane_idx));
            return;
        }
        match pane.view_mode {
            ViewMode::Grid | ViewMode::Columns => {
                self.sender.focus(views::pane_focus_key(win_id, pane_idx));
            }
            ViewMode::List => {
                let entries = pane.visible_entries();
                let target = pane
                    .cursor
                    .as_ref()
                    .filter(|c| entries.iter().any(|e| &e.path == *c))
                    .cloned()
                    .or_else(|| {
                        #[expect(clippy::cast_precision_loss, reason = "clamped icon size")]
                        let icon_size = pane.list_zoom.clamp(16, 64) as f32;
                        let pitch = views::list_row_height(icon_size) + views::list_row_spacing();
                        let first_visible = ((pane.scroll.y / pitch).ceil().max(0.0) as usize)
                            .min(entries.len().saturating_sub(1));
                        entries.get(first_visible).map(|e| e.path.clone())
                    });
                if let Some(path) = target {
                    self.sender
                        .focus(views::list::list_row_key(win_id, pane_idx, &path));
                } else {
                    self.sender.focus(views::list::list_table_key(
                        pane.id,
                        pane.listed_at.clone(),
                        pane.search_results.is_some(),
                    ));
                }
            }
        }
    }

    pub(super) fn navigate_pane(&mut self, win_id: WindowId, pane_idx: usize, loc: Location) {
        if self
            .win(win_id)
            .is_some_and(|w| w.kind == WindowKind::Desktop)
        {
            desktop::open_in_files(&loc);
            return;
        }
        let Some((tab_idx, closed_search)) = self.win_mut(win_id).map(|w| {
            let ti = w.active_tab;
            let mut closed_search = false;
            if let Some(tab) = w.tabs.get_mut(ti)
                && let Some(pane) = tab.panes.get_mut(pane_idx)
            {
                if pane.location == loc && pane.search_open {
                    pane.end_search();
                    pane.search_open = false;
                    pane.search = crate::search::SearchQuery::default();
                    closed_search = true;
                } else {
                    pane.push_location(loc);
                }
            }
            w.context_menu = None;
            (ti, closed_search)
        }) else {
            return;
        };
        if closed_search {
            self.refresh_details_metadata(win_id);
            self.focus_pane_files(win_id, pane_idx);
            return;
        }
        self.load_pane(win_id, tab_idx, pane_idx);
    }

    pub(super) fn reveal_in_pane(
        &mut self,
        win_id: WindowId,
        pane_idx: usize,
        folder: PathBuf,
        files: Vec<PathBuf>,
    ) {
        let loc = Location::Path(folder);
        if self
            .win(win_id)
            .is_some_and(|w| w.kind == WindowKind::Desktop)
        {
            desktop::open_in_files(&loc);
            return;
        }
        let needs_hidden = files.iter().any(|p| is_hidden_path(p));
        let Some((tab_idx, needs_load)) = self.win_mut(win_id).map(|w| {
            let ti = w.active_tab;
            w.context_menu = None;
            let Some(pane) = w.tabs.get_mut(ti).and_then(|t| t.panes.get_mut(pane_idx)) else {
                return (ti, false);
            };
            let needs_load = if pane.location == loc {
                pane.record_search_step();
                pane.reveal_here(files, needs_hidden)
            } else {
                pane.push_location(loc);
                if needs_hidden {
                    pane.show_hidden = true;
                }
                pane.show_once_read(files);
                true
            };
            (ti, needs_load)
        }) else {
            return;
        };
        if needs_load {
            self.load_pane(win_id, tab_idx, pane_idx);
        } else {
            self.refresh_details_metadata(win_id);
            self.focus_pane_files(win_id, pane_idx);
        }
    }

    pub(super) fn open_strip_menu(&mut self, target: StripMenuTarget) {
        let loc = Location::Path(target.dir.clone());
        let (needs_nav, cached) = self
            .win(target.win)
            .and_then(|w| w.tab().panes.get(target.pane))
            .map_or((false, None), |pane| {
                let cached = pane
                    .strip
                    .iter()
                    .chain(&pane.strip_next)
                    .find(|col| col.dir == target.dir)
                    .and_then(|col| col.entries.clone());
                (pane.location != loc, cached)
            });
        if needs_nav {
            self.navigate_pane(target.win, target.pane, loc);
        }
        let Some(w) = self.win_mut(target.win) else {
            return;
        };
        w.tab_mut().active_pane = target.pane;
        let pane = w.pane_mut();
        if needs_nav && let Some(entries) = cached {
            pane.entries = entries;
            pane.loading = false;
        }
        if let Some(path) = target.item {
            pane.select_paths(std::slice::from_ref(&path));
            pane.cursor = Some(path.clone());
            if needs_nav {
                pane.show_once_read(vec![path.clone()]);
            }
            w.context_menu = Some(ContextMenu::Item {
                at: target.at,
                paths: vec![path],
                by_finger: target.by_finger,
            });
        } else {
            w.context_menu = Some(ContextMenu::Background {
                at: target.at,
                dir: Some(target.dir),
            });
        }
    }

    pub(super) fn resort_pane(&mut self, win_id: WindowId) {
        let folders_first = crate::prefs::folders_first();
        if let Some(w) = self.win_mut(win_id) {
            let pane = w.pane_mut();
            let selected = pane.selected_paths();
            sort::sort_entries(
                Rc::make_mut(&mut pane.entries).as_mut_slice(),
                pane.sort_key,
                pane.sort_reversed,
                folders_first,
            );
            pane.load_sort = (pane.sort_key, pane.sort_reversed, folders_first);
            if let Some(res) = &mut pane.search_results {
                crate::search::sort_results(
                    Rc::make_mut(res).as_mut_slice(),
                    pane.location.as_path(),
                    &pane.search,
                    pane.sort_key,
                    pane.sort_reversed,
                    folders_first,
                );
            }
            for children in pane.expanded_children.values_mut() {
                sort::sort_entries(children, pane.sort_key, pane.sort_reversed, folders_first);
            }
            pane.relist_tree();
            pane.select_paths(&selected);
            if crate::prefs::remember_view() {
                crate::prefs::set_remembered_view(
                    &pane.location.to_uri(),
                    pane.view_mode,
                    pane.sort_key,
                    pane.sort_reversed,
                );
            }
        }
    }

    /// Keeps each pane's Columns view on the path to its folder and on the
    /// folder chosen in it, reading the folders it has not read yet.
    pub(super) fn follow_strips(&mut self) {
        let (mut reads, mut nexts, mut moved) = (Vec::new(), Vec::new(), Vec::new());
        for w in &mut self.windows {
            let (wid, active) = (w.id, w.active_tab);
            for (ti, tab) in w.tabs.iter_mut().enumerate() {
                for (pi, pane) in tab.panes.iter_mut().enumerate() {
                    let chain = pane.strip_chain();
                    let kept = pane
                        .strip
                        .iter()
                        .zip(&chain)
                        .take_while(|(column, dir)| &column.dir == *dir)
                        .count();
                    let mut changed = kept != pane.strip.len() || kept != chain.len();
                    pane.strip.truncate(kept);
                    for dir in &chain[kept..] {
                        reads.push((wid, dir.clone(), pane.show_hidden));
                        pane.strip.push(StripColumn {
                            dir: dir.clone(),
                            entries: None,
                        });
                    }
                    let next = pane.strip_next_dir();
                    if next.as_ref() != pane.strip_next.as_ref().map(|column| &column.dir) {
                        changed = true;
                        pane.strip_next = next.map(|dir| {
                            nexts.push((wid, dir.clone()));
                            StripColumn { dir, entries: None }
                        });
                    }
                    if changed && ti == active && pane.view_mode == ViewMode::Columns {
                        moved.push((wid, pi));
                    }
                }
            }
        }
        for (wid, dir, hidden) in reads {
            self.read_strip_column(wid, dir, hidden);
        }
        for (wid, dir) in nexts {
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                meridian_loop::sleep(STRIP_NEXT_WAIT).await;
                sender.send(Message::StripNextDue(wid, dir));
            })
            .detach();
        }
        for (wid, pi) in moved {
            self.sender.reveal(views::strip::strip_end(wid, pi));
        }
    }

    /// Reads `dir` for the Columns view in the order it opens in.
    pub(super) fn read_strip_column(&self, wid: WindowId, dir: PathBuf, hidden: bool) {
        let views = crate::prefs::views();
        let (key, reversed) = crate::prefs::remember_view()
            .then(|| crate::prefs::remembered_view(&Location::Path(dir.clone()).to_uri()))
            .flatten()
            .map_or(
                (views.sort_key, views.sort_reversed),
                |(_, key, reversed)| (key, reversed),
            );
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let location = Location::Path(dir.clone());
            let listing =
                blocking::unblock(move || crate::folder::load(&location, hidden, key, reversed))
                    .await;
            sender.send(Message::StripLoaded {
                win: wid,
                dir,
                entries: listing.entries,
            });
        })
        .detach();
    }

    pub(super) fn on_go_back(&mut self, wid: WindowId) {
        self.step_pane_history(wid, false);
    }

    pub(super) fn on_go_forward(&mut self, wid: WindowId) {
        self.step_pane_history(wid, true);
    }

    fn step_pane_history(&mut self, wid: WindowId, forward: bool) {
        let outcome = self.win_mut(wid).and_then(|w| {
            let ti = w.active_tab;
            let pi = w.tab().active_pane;
            let pane = w.pane_mut();
            let can_step = if forward {
                pane.can_go_forward()
            } else {
                pane.can_go_back()
            };
            if !can_step {
                return None;
            }
            let prev = pane.location.clone();
            pane.leave();
            if forward {
                pane.history_pos += 1;
            } else {
                pane.history_pos -= 1;
            }
            let target = pane.history[pane.history_pos].clone();
            let came_from = (!forward).then_some(&prev);
            if pane.location == target && pane.listed && !pane.loading {
                pane.stop_search();
                pane.clear_selection();
                pane.selection_mode = false;
                pane.search_open = false;
                pane.search_results = None;
                pane.search = crate::search::SearchQuery::default();
                pane.cursor = None;
                pane.cancel_location_edit();
                pane.come_back_from(came_from);
                let wanted = std::mem::take(&mut pane.pending_select);
                pane.select_read(&wanted);
                pane.reveal = false;
                let again = std::mem::take(&mut pane.search_again);
                return Some((ti, pi, false, again, true));
            }
            pane.switch_to(target);
            pane.come_back_from(came_from);
            Some((ti, pi, true, false, pane.search_results.is_some()))
        });
        if let Some((ti, pi, needs_load, search_again, focus_now)) = outcome {
            if needs_load {
                self.load_pane(wid, ti, pi);
            } else {
                self.refresh_details_metadata(wid);
            }
            if focus_now {
                self.focus_pane_files(wid, pi);
            }
            if search_again {
                self.trigger_search(wid, true);
            }
            self.prune_search(wid, ti, pi);
        }
    }

    pub(super) fn on_back_or_up(&mut self, wid: WindowId) {
        let back = self.win(wid).is_some_and(|w| w.pane().opened_from_search());
        App::update(
            self,
            if back {
                Message::GoBack(wid)
            } else {
                Message::GoUp(wid)
            },
        );
    }

    pub(super) fn on_go_up(&mut self, wid: WindowId) {
        let step = self.win(wid).and_then(|w| {
            let pane = w.pane();
            Some((
                w.tab().active_pane,
                pane.location.clone(),
                pane.location.parent()?,
            ))
        });
        match step {
            Some((pi, Location::Path(here), Location::Path(parent_dir))) => {
                self.reveal_in_pane(wid, pi, parent_dir, vec![here]);
            }
            Some((pi, _, parent)) => self.navigate_pane(wid, pi, parent),
            None => {}
        }
    }

    pub(super) fn on_reload(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            pane.search_again = pane.search_open && !pane.search.is_empty();
            if pane.search_again {
                pane.stop_search();
                pane.search_results = Some(Rc::new(Vec::new()));
            }
        }
        if let Some((ti, pi)) = self.win(wid).map(|w| (w.active_tab, w.tab().active_pane)) {
            self.load_pane(wid, ti, pi);
        }
    }

    pub(super) fn on_start_edit_location(&mut self, wid: WindowId) {
        let exited_selection = self.win_mut(wid).is_some_and(|w| {
            let pane = w.pane_mut();
            let exited = pane.selection_mode;
            if pane.selection_mode {
                pane.selection_mode = false;
                pane.clear_selection();
            }
            if pane.search_open {
                pane.end_search();
                pane.search_open = false;
                pane.search = crate::search::SearchQuery::default();
            }
            pane.location_editing = true;
            pane.location_input = pane.location.editable_text();
            pane.location_completion = None;
            exited
        });
        if exited_selection {
            self.refresh_details_metadata(wid);
        }
        self.sender.focus(toolbar::location_bar_key(wid));
    }

    pub(super) fn on_edit_location_input(&mut self, wid: WindowId, text: String) {
        let sender = self.sender.clone();
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            // Completed after typing only, so deleting never fights the completion.
            let grew = text.len() > pane.location_input.len();
            pane.location_input = text;
            pane.location_completion = None;
            if grew {
                let typed = pane.location_input.clone();
                let current = pane.location.clone();
                meridian_loop::Task::start(async move {
                    let completing = typed.clone();
                    let suffix = blocking::unblock(move || {
                        crate::location::folder_completion(&completing, &current)
                    })
                    .await;
                    if let Some(suffix) = suffix {
                        sender.send(Message::LocationCompleted(wid, typed, suffix));
                    }
                })
                .detach();
            }
        }
    }

    pub(super) fn on_location_completed(&mut self, wid: WindowId, typed: &str, suffix: String) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            if pane.location_editing && pane.location_input == typed {
                pane.location_completion = Some(suffix);
            }
        }
    }

    pub(super) fn on_cancel_edit_location(&mut self, wid: WindowId) {
        let pane_idx = self.win_mut(wid).map(|w| {
            let pi = w.tab().active_pane;
            w.pane_mut().cancel_location_edit();
            pi
        });
        if let Some(pi) = pane_idx {
            self.focus_pane_files(wid, pi);
        }
    }

    pub(super) fn on_submit_location(&mut self, wid: WindowId) {
        let outcome = self.win_mut(wid).map(|w| {
            let pi = w.tab().active_pane;
            let pane = w.pane_mut();
            let current = pane.location.clone();
            let parsed = Location::from_user_input(&pane.location_input, &current);
            pane.cancel_location_edit();
            (pi, parsed)
        });
        match outcome {
            Some((pi, Some(loc))) => self.navigate_pane(wid, pi, loc),
            Some((pi, None)) => {
                self.toast(wid, tr!("location-does-not-exist"), None);
                self.focus_pane_files(wid, pi);
            }
            None => {}
        }
    }

    pub(super) fn on_toggle_search(&mut self, wid: WindowId) {
        let outcome = self.win_mut(wid).and_then(|w| {
            let pane_idx = w.tab().active_pane;
            let pane = w.pane_mut();
            if pane.location == Location::Computer {
                return None;
            }
            pane.cancel_location_edit();
            if pane.selection_mode {
                pane.selection_mode = false;
                pane.clear_selection();
                pane.search_open = true;
                return Some((true, pane_idx, true));
            }
            pane.search_open = !pane.search_open;
            if pane.search_open {
                Some((true, pane_idx, false))
            } else {
                pane.end_search();
                pane.search_filters_height = None;
                pane.search = crate::search::SearchQuery::default();
                Some((false, pane_idx, false))
            }
        });
        match outcome {
            Some((true, _, exited_selection)) => {
                if exited_selection {
                    self.refresh_details_metadata(wid);
                }
                self.sender.focus(toolbar::search_bar_key(wid));
            }
            Some((false, pane_idx, _)) => {
                self.refresh_details_metadata(wid);
                self.focus_pane_files(wid, pane_idx);
            }
            None => {}
        }
    }

    pub(super) fn on_search_input(&mut self, wid: WindowId, text: String) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let pane = w.pane_mut();
        pane.search.text = text;
        if pane.search.is_empty() {
            pane.end_search();
        } else {
            self.trigger_search(wid, false);
        }
    }

    pub(super) fn on_search_kind_changed(&mut self, wid: WindowId, kind: SearchKind) {
        if let Some(w) = self.win_mut(wid) {
            w.pane_mut().search.kind = kind;
        }
        self.trigger_search(wid, false);
    }

    pub(super) fn on_search_date_changed(&mut self, wid: WindowId, date: SearchDate) {
        if let Some(w) = self.win_mut(wid) {
            w.pane_mut().search.date = date;
        }
        self.trigger_search(wid, false);
    }

    pub(super) fn on_search_match_changed(&mut self, wid: WindowId, mode: SearchMatch) {
        if let Some(w) = self.win_mut(wid) {
            w.pane_mut().search.match_mode = mode;
        }
        self.trigger_search(wid, false);
    }

    pub(super) fn on_clear_search(&mut self, wid: WindowId) {
        let pane_idx = self.win_mut(wid).map(|w| {
            let pane_idx = w.tab().active_pane;
            let pane = w.pane_mut();
            pane.end_search();
            pane.search_open = false;
            pane.search_filters_height = None;
            pane.search = crate::search::SearchQuery::default();
            pane_idx
        });
        if let Some(pane_idx) = pane_idx {
            self.refresh_details_metadata(wid);
            self.focus_pane_files(wid, pane_idx);
        }
    }

    pub(super) fn on_focus_search_results(&mut self, wid: WindowId) {
        let pane_idx = self.win_mut(wid).and_then(|w| {
            let pane_idx = w.tab().active_pane;
            let pane = w.pane_mut();
            if !pane.search_open || pane.visible_entries().is_empty() {
                return None;
            }
            pane.sync_search_cursor();
            Some(pane_idx)
        });
        if let Some(pane_idx) = pane_idx {
            self.focus_pane_files(wid, pane_idx);
        }
    }

    pub(super) fn on_search_gone(
        &mut self,
        win: WindowId,
        tab: usize,
        pane: usize,
        generation: u64,
        gone: &[PathBuf],
    ) {
        if let Some(p) = self
            .win_mut(win)
            .and_then(|w| w.tabs.get_mut(tab)?.panes.get_mut(pane))
            && p.search_open
            && p.search_gen == generation
            && let Some(results) = p.search_results.as_ref()
        {
            let kept = p.selected_paths();
            let gone_lookup = crate::ui::state::PathLookup::new(gone);
            let left: Vec<FileEntry> = (results.iter())
                .filter(|e| !gone_lookup.contains(&e.path))
                .cloned()
                .collect();
            p.search_results = Some(Rc::new(left));
            p.select_paths(&kept);
            if p.cursor
                .as_ref()
                .is_some_and(|c| !p.visible_entries().iter().any(|e| &e.path == c))
            {
                p.cursor = p.selected_paths().into_iter().next();
            }
        }
    }

    pub(super) fn on_stop(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            let pane = w.pane_mut();
            if pane.searching {
                pane.stop_search();
            } else if pane.loading {
                pane.stop_listing();
            }
        }
    }
}
