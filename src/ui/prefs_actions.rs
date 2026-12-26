//! Preferences dialog actions and setting updates for [`SpiralApp`].

use super::SpiralApp;
use crate::ui::state::Message;
use crate::ui::state::WindowDialog;
use crate::ui::state::WindowId;

impl SpiralApp {
    pub(super) fn on_open_preferences_at(&mut self, wid: WindowId, page: usize) {
        let terminals = crate::terminal::installed();
        let mut displays = crate::desktop::displays::Displays::open(
            &crate::desktop::displays::Displays::default_path(),
        )
        .known_keys();
        if let Some(desktop) = &self.desktop {
            for key in desktop.displays.known_keys() {
                if !displays.contains(&key) {
                    displays.push(key);
                }
            }
        }
        let chosen_display = crate::prefs::desktop().main_display;
        if !chosen_display.is_empty() && !displays.contains(&chosen_display) {
            displays.push(chosen_display);
        }
        let item_drop_ins = crate::drop_ins::discover(crate::drop_ins::ITEM_MENU);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::Preferences {
                page,
                query: String::new(),
                terminals,
                displays,
                item_drop_ins,
            });
        }
    }

    pub(super) fn on_set_preferences_page(&mut self, wid: WindowId, page: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preferences { page: slot, .. }) = &mut w.dialog
        {
            *slot = page;
        }
    }

    pub(super) fn on_set_preferences_search(&mut self, wid: WindowId, query: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Preferences { query: slot, .. }) = &mut w.dialog
        {
            *slot = query;
        }
    }

    fn on_pref_folders_first(&mut self) {
        crate::prefs::change_general(|g| g.folders_first = !g.folders_first);
        let ids: Vec<WindowId> = self.windows.iter().map(|w| w.id).collect();
        for wid in ids {
            self.resort_pane(wid);
        }
    }

    fn on_pref_tree_view(&mut self) {
        crate::prefs::change_views(|v| v.use_tree_view = !v.use_tree_view);
        for pane in self
            .windows
            .iter_mut()
            .flat_map(|w| &mut w.tabs)
            .flat_map(|t| &mut t.panes)
        {
            pane.unfold();
        }
    }

    fn on_settings_reloaded(&mut self) {
        crate::prefs::invalidate();
        self.sync_appimage_monitor();
        if let Some(id) = self.desktop.as_ref().map(|desktop| desktop.win) {
            self.sync_desktop_specials();
            let prefs = crate::prefs::desktop();
            if prefs.show_drives {
                self.refresh_devices_async();
            }
            let sorted = self
                .win(id)
                .map(|w| (w.pane().sort_key, w.pane().sort_reversed));
            if sorted.is_some_and(|sorted| sorted != (prefs.sort_key, prefs.sort_reversed)) {
                self.handle(Message::SetSort(id, prefs.sort_key, prefs.sort_reversed));
            }
        }
    }

    pub(super) fn route_general_preferences(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PrefSizeUnits(u) => crate::prefs::change_general(|g| g.size_units = u),
            Message::PrefClickPolicy(p) => crate::prefs::change_general(|g| g.click_policy = p),
            Message::PrefDateFormat(f) => crate::prefs::change_general(|g| g.date_format = f),
            Message::PrefFoldersFirst => self.on_pref_folders_first(),
            Message::PrefTreeView => self.on_pref_tree_view(),
            Message::PrefColumnView => {
                crate::prefs::change_views(|v| v.use_column_view = !v.use_column_view);
            }
            Message::PrefRememberView => {
                crate::prefs::change_views(|v| v.remember_view = !v.remember_view);
            }
            Message::PrefGuessView => crate::prefs::change_views(|v| v.guess_view = !v.guess_view),
            Message::PrefShowRoot => crate::prefs::change_views(|v| v.show_root = !v.show_root),
            Message::PrefShowFavorites => {
                crate::prefs::change_views(|v| v.show_favorites = !v.show_favorites);
            }
            Message::PrefShowComputer => {
                crate::prefs::change_views(|v| v.show_computer = !v.show_computer);
            }
            Message::PrefShowComputerSummary => {
                crate::prefs::change_views(|v| v.show_computer_summary = !v.show_computer_summary);
            }
            Message::PrefUseNetwork => {
                crate::prefs::change_views(|v| v.use_network = !v.use_network);
                self.refresh_devices_async();
            }
            Message::PrefStartLocation(s) => crate::prefs::change_views(|v| v.start_location = s),
            Message::PrefUseTags => crate::prefs::change_views(|v| v.use_tags = !v.use_tags),
            Message::PrefThumbnails(s) => crate::prefs::change_general(|g| g.thumbnails = s),
            Message::PrefRecursiveSearch(s) => {
                crate::prefs::change_general(|g| g.recursive_search = s);
                let active: Vec<WindowId> = self
                    .windows
                    .iter()
                    .filter(|w| {
                        let pane = w.pane();
                        pane.search_open && !pane.search.is_empty()
                    })
                    .map(|w| w.id)
                    .collect();
                for wid in active {
                    self.trigger_search(wid, false);
                }
            }
            Message::PrefItemCounts(s) => crate::prefs::change_general(|g| g.item_counts = s),
            Message::PrefThumbnailLimit(mb) => {
                crate::prefs::change_general(|g| g.thumbnail_limit = mb.clamp(1.0, 500.0) as u32);
            }
            Message::PrefAskOnDrop => {
                crate::prefs::change_general(|g| g.ask_on_drop = !g.ask_on_drop);
            }
            Message::PrefManageAppImages => self.on_pref_manage_appimages(),
            other => return Some(other),
        }
        None
    }

    pub(super) fn route_menu_preferences(message: Message) -> Option<Message> {
        match message {
            Message::PrefShowDeletePerm => {
                crate::prefs::change_general(|g| {
                    g.show_delete_permanently = !g.show_delete_permanently;
                });
            }
            Message::PrefShowCreateLink => {
                crate::prefs::change_general(|g| g.show_create_link = !g.show_create_link);
            }
            Message::PrefShowOpenNewTab => {
                crate::prefs::change_general(|g| g.show_open_new_tab = !g.show_open_new_tab);
            }
            Message::PrefShowOpenNewWindow => {
                crate::prefs::change_general(|g| g.show_open_new_window = !g.show_open_new_window);
            }
            Message::PrefShowCopyTo => {
                crate::prefs::change_general(|g| g.show_copy_to = !g.show_copy_to);
            }
            Message::PrefShowMoveTo => {
                crate::prefs::change_general(|g| g.show_move_to = !g.show_move_to);
            }
            Message::PrefItemMenuDropIn {
                id,
                enabled,
                default_disabled,
            } => {
                crate::prefs::set_item_menu_drop_in_enabled(&id, enabled, default_disabled);
            }
            Message::PrefTerminal(term) => {
                crate::prefs::change_general(|g| g.terminal = term);
            }
            other => return Some(other),
        }
        None
    }

    pub(super) fn route_desktop_preferences(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PrefDesktopArrangement(a) => {
                crate::prefs::change_desktop(|d| d.arrangement = a);
            }
            Message::PrefDesktopSortKey(key) => {
                crate::prefs::change_desktop(|d| d.sort_key = key);
            }
            Message::PrefDesktopSortReversed => {
                crate::prefs::change_desktop(|d| d.sort_reversed = !d.sort_reversed);
            }
            Message::PrefDesktopAlignment(a) => {
                crate::prefs::change_desktop(|d| d.alignment = a);
            }
            Message::PrefDesktopIconSize(v) => {
                crate::prefs::change_desktop(|d| d.icon_size = v.clamp(32.0, 128.0) as u32);
            }
            Message::PrefDesktopIconSpacing(v) => {
                crate::prefs::change_desktop(|d| d.icon_spacing = v.clamp(0.0, 64.0) as u32);
            }
            Message::PrefDesktopShowHome => {
                crate::prefs::change_desktop(|d| d.show_home = !d.show_home);
            }
            Message::PrefDesktopShowTrash => {
                crate::prefs::change_desktop(|d| d.show_trash = !d.show_trash);
            }
            Message::PrefDesktopShowDrives => {
                crate::prefs::change_desktop(|d| d.show_drives = !d.show_drives);
            }
            Message::PrefDesktopEveryDisplay => {
                crate::prefs::change_desktop(|d| d.every_display = !d.every_display);
            }
            Message::PrefDesktopMainDisplay(display) => {
                crate::prefs::change_desktop(|d| d.main_display = display);
            }
            Message::PrefDesktopShowCaptions => {
                crate::prefs::change_desktop(|d| d.show_captions = !d.show_captions);
            }
            Message::SettingsReloaded => {
                self.on_settings_reloaded();
                self.refresh_user_dirs_async();
            }
            other => return Some(other),
        }
        None
    }
}
