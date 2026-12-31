//! Tab management, split panes, and layout sizing for [`SpiralApp`].

use super::SpiralApp;
use super::desktop;
use super::launch;
use super::loading::is_hidden_path;
use super::toolbar;
use super::views;
use crate::location::Location;
use crate::ui::state::DragStep;
use crate::ui::state::PaneState;
use crate::ui::state::TabDrag;
use crate::ui::state::TabState;
use crate::ui::state::WindowDialog;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use meridian_toolkit::DragPhase;
use std::path::PathBuf;

impl SpiralApp {
    /// Moves the tab at `from` to `to`, shown there, closing the window it
    /// leaves without tabs; whether it moved.
    fn move_tab_to(&mut self, from: (WindowId, usize), to: (WindowId, usize)) -> bool {
        let (from_win, from_at) = from;
        let (to_win, to_at) = to;
        if self.win(to_win).is_none() {
            return false;
        }
        let Some(w) = self.win_mut(from_win).filter(|w| from_at < w.tabs.len()) else {
            return false;
        };
        if from_win == to_win {
            let to_at = to_at.min(w.tabs.len() - 1);
            let tab = w.tabs.remove(from_at);
            w.tabs.insert(to_at, tab);
            if w.active_tab == from_at {
                w.active_tab = to_at;
            } else if from_at < w.active_tab && w.active_tab <= to_at {
                w.active_tab -= 1;
            } else if to_at <= w.active_tab && w.active_tab < from_at {
                w.active_tab += 1;
            }
            self.read_again_where_moved(from_win);
            return true;
        }
        let mut tab = w.tabs.remove(from_at);
        let emptied = w.tabs.is_empty();
        let was_active = w.active_tab == from_at;
        if w.active_tab > from_at || w.active_tab >= w.tabs.len() {
            w.active_tab = w.active_tab.saturating_sub(1);
        }
        if !emptied && was_active {
            w.tab_mut().prepare_scroll_restore();
        }
        if emptied {
            self.windows.retain(|w| w.id != from_win);
            if self
                .sidebar_drag
                .as_ref()
                .is_some_and(|d| d.win == from_win)
            {
                self.sidebar_drag = None;
            }
            if self.active_window == Some(from_win) {
                self.active_window = Some(to_win);
            }
        }
        let Some(w) = self.win_mut(to_win) else {
            return false;
        };
        let to_at = to_at.min(w.tabs.len());
        tab.prepare_scroll_restore();
        w.tabs.insert(to_at, tab);
        w.active_tab = to_at;
        if !emptied {
            self.read_again_where_moved(from_win);
            self.reload_stale_active_tab(from_win);
            self.refresh_details_metadata(from_win);
        }
        self.read_again_where_moved(to_win);
        self.reload_stale_active_tab(to_win);
        self.refresh_details_metadata(to_win);
        true
    }

    pub(super) fn on_new_tab(&mut self, wid: WindowId, loc: Option<Location>) {
        let target = loc.unwrap_or_else(|| {
            self.win(wid)
                .map_or_else(Self::default_start_location, |w| w.pane().location.clone())
        });
        let (target, select) = launch::split_file_target(target);
        self.new_tab_with_select(wid, target, select.into_iter().collect());
    }

    pub(super) fn new_tab_with_select(
        &mut self,
        wid: WindowId,
        target: Location,
        select: Vec<PathBuf>,
    ) {
        if self.win(wid).is_some_and(|w| w.kind == WindowKind::Desktop) {
            desktop::open_in_files(&target);
            return;
        }
        let needs_hidden = select.iter().any(|p| is_hidden_path(p));
        let Some((tab_idx, is_split)) = self.win_mut(wid).map(|w| {
            if matches!(w.dialog, Some(WindowDialog::TabOverview)) {
                w.dialog = None;
            }
            let is_split = w.tabs.first().is_some_and(|t| t.panes.len() > 1);
            let mut tab = TabState::new(target.clone());
            if needs_hidden {
                tab.pane_mut().show_hidden = true;
            }
            if !select.is_empty() {
                tab.pane_mut().show_once_read(select);
            }
            if is_split {
                tab.panes.push(PaneState::new(target));
            }
            w.tabs.push(tab);
            w.active_tab = w.tabs.len() - 1;
            (w.active_tab, is_split)
        }) else {
            return;
        };
        self.load_pane(wid, tab_idx, 0);
        if is_split {
            self.load_pane(wid, tab_idx, 1);
        }
    }

    pub(super) fn on_open_tab_overview(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::TabOverview);
        }
    }

    fn reload_stale_active_tab(&mut self, wid: WindowId) {
        let Some((tab_idx, stale_panes)) = self.win_mut(wid).map(|w| {
            let tab_idx = w.active_tab;
            let mut stale = Vec::new();
            if let Some(tab) = w.tabs.get_mut(tab_idx) {
                for (pi, pane) in tab.panes.iter_mut().enumerate() {
                    if pane.stale {
                        pane.stale = false;
                        pane.strip.clear();
                        pane.strip_next = None;
                        stale.push(pi);
                    }
                }
            }
            (tab_idx, stale)
        }) else {
            return;
        };
        for pi in stale_panes {
            self.load_pane(wid, tab_idx, pi);
        }
    }

    pub(super) fn on_select_tab(&mut self, wid: WindowId, idx: usize) {
        let focus_target = self.win_mut(wid).and_then(|w| {
            if idx >= w.tabs.len() {
                return None;
            }
            if idx != w.active_tab {
                w.active_tab = idx;
                w.tab_mut().prepare_scroll_restore();
            }
            w.context_menu = None;
            if matches!(w.dialog, Some(WindowDialog::TabOverview)) {
                w.dialog = None;
            }
            if w.kind != WindowKind::Window || w.dialog.is_some() {
                return None;
            }
            let pi = w.tab().active_pane;
            let pane = w.pane();
            if pane.location_editing {
                None
            } else if pane.search_open && pane.visible_entries().is_empty() {
                Some(Err(toolbar::search_bar_key(wid)))
            } else {
                Some(Ok(pi))
            }
        });
        self.reload_stale_active_tab(wid);
        self.refresh_details_metadata(wid);
        match focus_target {
            Some(Ok(pi)) => self.focus_pane_files(wid, pi),
            Some(Err(search_key)) => self.sender.focus(search_key),
            None => {}
        }
    }

    pub(super) fn on_close_tab(&mut self, wid: WindowId, idx: usize) {
        let close_win = self.win_mut(wid).is_some_and(|w| {
            if w.tabs.len() <= 1 {
                return true;
            }
            if idx < w.tabs.len() {
                let was_active = w.active_tab == idx;
                let removed = w.tabs.remove(idx);
                w.closed_tabs.push(removed.pane().location.clone());
                if w.active_tab > idx || w.active_tab >= w.tabs.len() {
                    w.active_tab = w.active_tab.saturating_sub(1).min(w.tabs.len() - 1);
                }
                if was_active {
                    w.tab_mut().prepare_scroll_restore();
                }
            }
            false
        });
        if close_win {
            self.close_window(wid);
        } else {
            self.reload_stale_active_tab(wid);
        }
    }

    pub(super) fn on_copy_location(&mut self, wid: WindowId, location: &Location) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        let text = location.editable_text();
        if let Some(display) = &self.display {
            display.copy(text);
        }
    }

    pub(super) fn on_move_tab(&mut self, wid: WindowId, index: usize, right: bool) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let to = if right {
                index + 1
            } else {
                index.wrapping_sub(1)
            };
            if index < w.tabs.len() && to < w.tabs.len() {
                w.tabs.swap(index, to);
                if w.active_tab == index {
                    w.active_tab = to;
                } else if w.active_tab == to {
                    w.active_tab = index;
                }
            }
        }
    }

    pub(super) fn on_move_tab_to_new_window(&mut self, wid: WindowId, index: usize) {
        let moved = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            if w.tabs.len() < 2 || index >= w.tabs.len() {
                return None;
            }
            let was_active = w.active_tab == index;
            let mut tab = w.tabs.remove(index);
            if w.active_tab > index || w.active_tab >= w.tabs.len() {
                w.active_tab = w.active_tab.saturating_sub(1).min(w.tabs.len() - 1);
            }
            if was_active {
                w.tab_mut().prepare_scroll_restore();
            }
            tab.prepare_scroll_restore();
            Some(tab)
        });
        if let Some(tab) = moved {
            let id = self.open_window_holding(tab, WindowKind::Window);
            self.read_again_where_moved(wid);
            self.reload_stale_active_tab(wid);
            self.read_again_where_moved(id);
            self.reload_stale_active_tab(id);
        }
    }

    pub(super) fn on_drag_tab(&mut self, wid: WindowId, index: usize, phase: DragPhase) {
        match phase {
            DragPhase::Began => {
                self.close_menu(wid);
                let shown = self.win(wid).map_or(index, |w| w.active_tab);
                self.tab_drag = Some(TabDrag {
                    from: (wid, index),
                    shown,
                    at: (wid, index),
                    detached: None,
                });
            }
            DragPhase::Moved => {}
            DragPhase::Ended => self.tab_drag = None,
            DragPhase::Refused => {
                if let Some(drag) = self.tab_drag.take() {
                    self.move_tab_to(drag.at, drag.from);
                    if let Some(w) = self.win_mut(drag.from.0) {
                        let next = drag.shown.min(w.tabs.len().saturating_sub(1));
                        if w.active_tab != next {
                            w.active_tab = next;
                            w.tab_mut().prepare_scroll_restore();
                        }
                    }
                    self.reload_stale_active_tab(drag.from.0);
                }
            }
        }
    }

    pub(super) fn on_tab_over(&mut self, wid: WindowId, before: usize) -> bool {
        let Some(mut drag) = self.tab_drag else {
            return false;
        };
        let to = if wid == drag.at.0 && before > drag.at.1 {
            before - 1
        } else {
            before
        };
        if (wid, to) != drag.at && self.move_tab_to(drag.at, (wid, to)) {
            drag.at = (wid, to);
            drag.detached = drag.detached.filter(|&id| self.win(id).is_some());
            self.tab_drag = Some(drag);
            true
        } else {
            false
        }
    }

    pub(super) fn on_detach_tab(&mut self) {
        let Some(drag) = self.tab_drag.filter(|drag| drag.detached.is_none()) else {
            return;
        };
        let (wid, index) = drag.at;
        let moved = self.win_mut(wid).and_then(|w| {
            if w.tabs.len() < 2 || index >= w.tabs.len() {
                return None;
            }
            let was_active = w.active_tab == index;
            let mut tab = w.tabs.remove(index);
            if w.active_tab > index || w.active_tab >= w.tabs.len() {
                w.active_tab -= 1;
            }
            if was_active {
                w.tab_mut().prepare_scroll_restore();
            }
            tab.prepare_scroll_restore();
            Some(tab)
        });
        if let Some(tab) = moved {
            let id = self.open_window_holding(tab, WindowKind::Window);
            self.read_again_where_moved(wid);
            self.reload_stale_active_tab(wid);
            self.read_again_where_moved(id);
            self.reload_stale_active_tab(id);
            self.refresh_details_metadata(wid);
            self.tab_drag = Some(TabDrag {
                at: (id, 0),
                detached: Some(id),
                ..drag
            });
            self.sender.carry_window(("spiral-win", id.0));
        }
    }

    pub(super) fn on_close_other_tabs(&mut self, wid: WindowId, index: usize) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if index < w.tabs.len() {
                let changed = w.active_tab != index;
                let mut kept = w.tabs.remove(index);
                if changed {
                    kept.prepare_scroll_restore();
                }
                w.closed_tabs
                    .extend(w.tabs.drain(..).map(|t| t.pane().location.clone()));
                w.tabs = vec![kept];
                w.active_tab = 0;
            }
        }
        self.reload_stale_active_tab(wid);
    }

    pub(super) fn on_toggle_split_pane(&mut self, wid: WindowId) {
        let (loads, focus_pane) = self
            .win_mut(wid)
            .map(|w| {
                let active_ti = w.active_tab;
                let was_split = w.tab().panes.len() > 1;
                let mut loads = Vec::new();
                if was_split {
                    for tab in &mut w.tabs {
                        tab.panes.truncate(1);
                        tab.active_pane = 0;
                        tab.narrow_restore_pane = None;
                    }
                    w.tab_mut().prepare_scroll_restore();
                    crate::prefs::change_window(|wp| wp.split_view = false);
                    (loads, Some(0))
                } else {
                    for (ti, tab) in w.tabs.iter_mut().enumerate() {
                        if tab.panes.len() < 2 {
                            let loc = tab.panes[0].location.clone();
                            tab.panes.push(PaneState::new(loc));
                            loads.push((ti, 1));
                        }
                        if ti == active_ti && !w.narrow {
                            tab.active_pane = 1;
                        }
                    }
                    w.tab_mut().prepare_scroll_restore();
                    crate::prefs::change_window(|wp| wp.split_view = true);
                    (loads, (!w.narrow).then_some(1))
                }
            })
            .unwrap_or_default();
        for (ti, pi) in loads {
            self.load_pane(wid, ti, pi);
        }
        self.refresh_details_metadata(wid);
        if let Some(pi) = focus_pane
            && self
                .win(wid)
                .is_some_and(|w| w.kind == WindowKind::Window && w.dialog.is_none())
        {
            self.focus_pane_files(wid, pi);
        }
    }

    pub(super) fn activate_pane(&mut self, wid: WindowId, pane_idx: usize) {
        let changed = self.win_mut(wid).is_some_and(|w| {
            let tab = w.tab_mut();
            if pane_idx < tab.panes.len() && tab.active_pane != pane_idx {
                tab.pane_mut().cancel_location_edit();
                tab.active_pane = pane_idx;
                true
            } else {
                false
            }
        });
        if changed {
            self.refresh_details_metadata(wid);
        }
    }

    pub(super) fn on_focus_pane(&mut self, wid: WindowId, pane_idx: usize) {
        self.activate_pane(wid, pane_idx);
        let should_focus = self.win(wid).is_some_and(|w| {
            w.kind == WindowKind::Window && w.dialog.is_none() && pane_idx < w.tab().panes.len()
        });
        if should_focus {
            self.focus_pane_files(wid, pane_idx);
        }
    }

    pub(super) fn on_drag_split(&mut self, wid: WindowId, drag: DragStep) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let tab = w.tab_mut();
        match drag.phase {
            DragPhase::Began => tab.split_drag_from = Some(tab.split_ratio),
            DragPhase::Moved => {
                let available = tab.split_width - views::split_divider_width();
                if available > 0.0 {
                    let base = *tab.split_drag_from.get_or_insert(tab.split_ratio);
                    let min_ratio = (160.0 / available).clamp(0.15, 0.5);
                    let max_ratio = (1.0 - min_ratio).max(min_ratio);
                    tab.split_ratio = (base + drag.dx / available).clamp(min_ratio, max_ratio);
                }
            }
            DragPhase::Ended => tab.split_drag_from = None,
            DragPhase::Refused => {
                if let Some(prev) = tab.split_drag_from.take() {
                    tab.split_ratio = prev;
                }
            }
        }
    }

    pub(super) fn on_split_sized(&mut self, wid: WindowId, width: f32) -> bool {
        if let Some(w) = self.win_mut(wid)
            && (w.tab().split_width - width).abs() > 0.5
        {
            w.tab_mut().split_width = width;
            return true;
        }
        false
    }

    pub(super) fn on_search_filters_sized(
        &mut self,
        wid: WindowId,
        pane_idx: usize,
        height: f32,
    ) -> bool {
        if let Some(pane) = self
            .win_mut(wid)
            .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
            && height > 0.0
            && pane
                .search_filters_height
                .is_none_or(|prev| (prev - height).abs() > 0.5)
        {
            pane.search_filters_height = Some(height);
            return true;
        }
        false
    }

    pub(super) fn on_edit_left_out(&mut self, wid: WindowId, out: bool) -> bool {
        if let Some(w) = self.win_mut(wid) {
            let changed = w.edit_left_out != out;
            w.edit_left_out = out;
            changed
        } else {
            false
        }
    }
}
