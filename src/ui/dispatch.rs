//! Top-level `Message` routing for [`SpiralApp`].

use super::SpiralApp;
use super::selection::zoom_pane;
use crate::ui::state::ContextMenu;
use crate::ui::state::Message;
use crate::ui::state::Pasting;
use crate::ui::state::WindowDialog;
use meridian_toolkit::App;
use std::collections::HashSet;
use std::rc::Rc;

impl SpiralApp {
    fn route_window_and_tabs(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Noop | Message::Redraw => {}
            Message::ShowToast(wid, text) => self.toast(wid, text, None),
            Message::DropMovableChecked(wid, gen_id, movable) => {
                if let Some(w) = self.win_mut(wid)
                    && let Some(ContextMenu::Drop {
                        movable: slot,
                        check_gen,
                        ..
                    }) = &mut w.context_menu
                    && *check_gen == gen_id
                {
                    *slot = movable;
                }
            }
            Message::ConflictFilesLoaded(id, files) => {
                if let Some(asking) = self.asking.iter_mut().find(|a| a.id == id) {
                    asking.files = files.map(|pair| *pair);
                }
            }
            Message::WindowChanged {
                win,
                width,
                height,
                maximized,
                active,
            } => {
                let _ = self.on_window_changed(win, width, height, maximized, active);
            }
            Message::ClockFormatChanged(clock_24h) => {
                self.clock_24h = clock_24h;
            }
            Message::CornerScaleChanged(corner_scale) => {
                self.corner_scale = corner_scale;
            }
            Message::ActionPillClearanceChanged(wid, clearance) => {
                if let Some(win) = self.win_mut(wid) {
                    win.action_pill_clearance = clearance;
                }
            }
            Message::ToggleDetails(wid) => self.on_toggle_details(wid),
            Message::CloseWindow(wid) => self.close_window(wid),
            Message::Quit => self.on_quit(),
            Message::ForceQuit => {
                self.quit_timer = None;
                if self.quitting {
                    self.request_quit();
                }
            }
            Message::ShowOperations => self.on_show_operations(None),
            Message::NewWindow(loc) => self.on_new_window(loc),
            Message::OpenArguments(args) => self.on_open_arguments(&args),
            Message::OpenTargets(targets) => self.on_open_targets(targets),
            Message::NewTab(wid, loc) => self.on_new_tab(wid, loc),
            Message::OpenTabOverview(wid) => self.on_open_tab_overview(wid),
            Message::SelectTab(wid, idx) => self.on_select_tab(wid, idx),
            Message::CloseTab(wid, idx) => self.on_close_tab(wid, idx),
            Message::OpenTabMenu(wid, index, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(ContextMenu::Tab { at, index });
                }
            }
            Message::OpenCrumbMenu(wid, location, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(ContextMenu::Crumb { at, location });
                }
            }
            Message::CopyLocation(wid, location) => self.on_copy_location(wid, &location),
            other => return Some(other),
        }
        None
    }

    fn route_tab_reordering(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::MoveTab(wid, index, right) => self.on_move_tab(wid, index, right),
            Message::MoveTabToNewWindow(wid, index) => self.on_move_tab_to_new_window(wid, index),
            Message::DragTab(wid, index, phase) => self.on_drag_tab(wid, index, phase),
            Message::TabOver(wid, before) => {
                let _ = self.on_tab_over(wid, before);
            }
            Message::DetachTab => self.on_detach_tab(),
            Message::CloseOtherTabs(wid, index) => self.on_close_other_tabs(wid, index),
            Message::CloseActiveTab(wid) => {
                if let Some(active) = self.win(wid).map(|w| w.active_tab) {
                    App::update(self, Message::CloseTab(wid, active));
                }
            }
            Message::RestoreClosedTab(wid) => {
                if let Some(loc) = self.win_mut(wid).and_then(|w| w.closed_tabs.pop()) {
                    App::update(self, Message::NewTab(wid, Some(loc)));
                }
            }
            Message::ToggleSplitPane(wid) => self.on_toggle_split_pane(wid),
            Message::FocusPane(wid, pane_idx) => self.on_focus_pane(wid, pane_idx),
            Message::SplitSized(wid, width) => {
                let _ = self.on_split_sized(wid, width);
            }
            Message::DragSplit(wid, drag) => self.on_drag_split(wid, drag),
            other => return Some(other),
        }
        None
    }

    fn route_navigation(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Navigate(wid, pane_idx, loc) => {
                self.navigate_pane(wid, pane_idx, loc);
            }
            Message::GoBack(wid) if self.win(wid).is_some_and(|w| w.pane().search_open) => {
                App::update(self, Message::ClearSearch(wid));
            }
            Message::GoBack(wid) => self.on_go_back(wid),
            Message::GoForward(wid) => self.on_go_forward(wid),
            Message::BackOrUp(wid) => self.on_back_or_up(wid),
            Message::GoUp(wid) => self.on_go_up(wid),
            Message::Reload(wid) => self.on_reload(wid),
            other => return Some(other),
        }
        None
    }

    fn route_location_and_search(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::StartEditLocation(wid) => self.on_start_edit_location(wid),
            Message::EditLocationInput(wid, text) => self.on_edit_location_input(wid, text),
            Message::LocationCompleted(wid, typed, suffix) => {
                self.on_location_completed(wid, &typed, suffix);
            }
            Message::SubmitLocation(wid) => self.on_submit_location(wid),
            Message::CancelEditLocation(wid) => self.on_cancel_edit_location(wid),
            Message::ToggleSearch(wid) => self.on_toggle_search(wid),
            Message::SearchInput(wid, text) => self.on_search_input(wid, text),
            Message::SearchKindChanged(wid, kind) => self.on_search_kind_changed(wid, kind),
            Message::SearchDateChanged(wid, date) => self.on_search_date_changed(wid, date),
            Message::SearchMatchChanged(wid, mode) => self.on_search_match_changed(wid, mode),
            Message::SearchFiltersSized(wid, pane_idx, height) => {
                let _ = self.on_search_filters_sized(wid, pane_idx, height);
            }
            Message::ClearSearch(wid) => self.on_clear_search(wid),
            Message::FocusSearchResults(wid) => self.on_focus_search_results(wid),
            other => return Some(other),
        }
        None
    }

    fn route_background_loads(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::FolderLoaded {
                win,
                tab,
                pane,
                generation,
                entries,
                error,
                finished,
            } => self.folder_loaded(win, tab, pane, generation, entries, error, finished),
            Message::SearchLoaded {
                win,
                tab,
                pane,
                generation,
                entries,
                finished,
            } => self.search_loaded(win, tab, pane, generation, entries, finished),
            Message::SearchGone {
                win,
                tab,
                pane,
                generation,
                gone,
            } => self.on_search_gone(win, tab, pane, generation, &gone),
            Message::Stop(wid) => self.on_stop(wid),
            Message::ThumbnailsReady(batch) => {
                let _ = self.on_thumbnails_ready(&batch);
            }
            Message::DetailsFactsReady { win, path, facts } => {
                self.on_details_facts_ready(win, &path, facts);
            }
            Message::DevicesChanged => self.refresh_devices_async(),
            Message::DevicesRefreshed(generation, devs) => {
                self.on_devices_refreshed(generation, devs);
            }
            Message::TrashFullRefreshed(full) => {
                self.on_trash_full_refreshed(full);
            }
            Message::DirWatchedChanged(dir) => {
                let _ = self.on_dir_watched_changed(dir);
            }
            other => return Some(other),
        }
        None
    }

    fn route_view_and_zoom(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::CycleViewMode(wid) => self.on_cycle_view_mode(wid),
            Message::SetViewMode(wid, mode) => self.on_set_view_mode(wid, mode),
            Message::SetSort(wid, key, reversed) => self.on_set_sort(wid, key, reversed),
            Message::ToggleSortColumn(wid, key) => self.on_toggle_sort_column(wid, key),
            Message::ToggleHidden(wid) => self.on_toggle_hidden(wid),
            Message::ZoomIn(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    zoom_pane(w.pane_mut(), true);
                }
            }
            Message::ZoomOut(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    zoom_pane(w.pane_mut(), false);
                }
            }
            Message::ZoomPane(wid, pane_idx, steps) => self.on_zoom_pane(wid, pane_idx, steps),
            Message::ZoomReset(wid) => self.on_zoom_reset(wid),
            other => return self.record_pane_scroll(other),
        }
        None
    }

    pub(super) fn record_pane_scroll(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PaneScrolled(wid, pane_idx, offset) => {
                if let Some(pane) = self
                    .win_mut(wid)
                    .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
                {
                    pane.scroll.record_y(offset);
                }
            }
            Message::StripScrolled(wid, pane_idx, offset) => {
                if let Some(pane) = self
                    .win_mut(wid)
                    .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
                {
                    pane.scroll.record_strip_x(offset);
                }
            }
            Message::StripColumnScrolled(wid, pane_idx, dir, offset) => {
                if let Some(pane) = self
                    .win_mut(wid)
                    .and_then(|w| w.tab_mut().panes.get_mut(pane_idx))
                {
                    pane.scroll.record_strip_column(dir, offset);
                }
            }
            other => return Some(other),
        }
        None
    }

    fn route_tree_and_columns(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ToggleTreeDir(wid, pane_idx, dir) => {
                self.on_toggle_tree_dir(wid, pane_idx, dir);
            }
            Message::UnfoldAtCursor(wid, pane_idx, unfold) => {
                self.on_unfold_at_cursor(wid, pane_idx, unfold);
            }
            Message::TreeDirLoaded(wid, pane_idx, dir, entries) => {
                self.on_tree_dir_loaded(wid, pane_idx, dir, entries);
            }
            Message::NavigateChoosing(wid, pane_idx, location, path) => {
                self.on_navigate_choosing(wid, pane_idx, location, path);
            }
            Message::StripLoaded { win, dir, entries } => self.on_strip_loaded(win, &dir, entries),
            Message::StripNextDue(wid, dir) => self.on_strip_next_due(wid, dir),
            other => return Some(other),
        }
        None
    }

    fn route_selection(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ItemClick(wid, pane_idx, idx, mods) => {
                self.on_item_click(wid, pane_idx, idx, mods);
            }
            Message::BandSelect(wid, pane_idx, band) => {
                let _ = self.on_band_select(wid, pane_idx, band);
            }
            Message::ColumnResize(wid, pane_idx, key, width, wider, ended) => {
                self.on_column_resize(wid, pane_idx, key, width, wider, ended);
            }
            Message::Step(wid, pane_idx, to, keys) => self.on_step(wid, pane_idx, to, keys),
            Message::ToggleCursor(wid) => self.on_toggle_cursor(wid),
            Message::TypeToSearch(wid, typed) => self.on_type_to_search(wid, &typed),
            Message::ItemActivate(wid, pane_idx, idx) => self.on_item_activate(wid, pane_idx, idx),
            Message::SelectAll(wid) => self.on_select_all(wid),
            Message::InvertSelection(wid) => self.on_invert_selection(wid),
            Message::ClearSelection(wid) => self.on_clear_selection(wid),
            Message::EnterSelectionMode(wid) => self.on_enter_selection_mode(wid),
            Message::ExitSelectionMode(wid) => self.on_exit_selection_mode(wid),
            Message::ToggleSelectionMode(wid) => self.on_toggle_selection_mode(wid),
            other => return Some(other),
        }
        None
    }

    fn route_context_menus(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenSelected(wid) => self.on_open_selected(wid),
            Message::OpenItemMenu(wid, pane_idx, idx, at, by_finger) => {
                self.on_open_item_menu(wid, pane_idx, idx, at, by_finger);
            }
            Message::OpenBgMenu(wid, pane_idx, at) => self.on_open_bg_menu(wid, pane_idx, at),
            Message::OpenStripMenu(target) => {
                self.open_strip_menu(*target);
            }
            Message::OpenSidebarPlaceMenu(target) => self.on_open_sidebar_place_menu(*target),
            Message::OpenSidebarEmptyMenu(wid, at) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = Some(ContextMenu::SidebarEmpty { at });
                }
            }
            Message::OpenComputerTileMenu(wid, device, is_hidden, at) => {
                self.on_open_computer_tile_menu(wid, device, is_hidden, at);
            }
            Message::EditLeftOut(wid, out) => {
                let _ = self.on_edit_left_out(wid, out);
            }
            Message::DismissMenu(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.context_menu = None;
                }
            }
            other => return Some(other),
        }
        None
    }

    fn route_clipboard(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::CopySelected(wid) => self.on_copy_or_cut_selected(wid, false),
            Message::CutSelected(wid) => self.on_copy_or_cut_selected(wid, true),
            Message::Paste(wid) => self.read_clipboard(wid, Pasting::Here),
            Message::PasteInto(wid, folder) => self.read_clipboard(wid, Pasting::Into(folder)),
            Message::PasteLinks(wid) => self.read_clipboard(wid, Pasting::Links),
            Message::ClipboardFilesReady(wid, pasting, Some(clip)) => {
                self.on_clipboard_files_ready_some(wid, pasting, &clip);
            }
            Message::ClipboardFilesReady(wid, pasting, None) => {
                self.on_clipboard_files_ready_none(wid, pasting);
            }
            Message::ClipboardImageReady(wid, parent, image) => {
                self.on_clipboard_image_ready(wid, parent, image);
            }
            Message::ClipboardFilesLost => {
                if !self.cut.is_empty() {
                    self.cut = Rc::new(HashSet::new());
                }
            }
            Message::TransferToOtherPane(wid, is_move) => {
                self.on_transfer_to_other_pane(wid, is_move);
            }
            other => return Some(other),
        }
        None
    }

    fn route_file_actions(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenInNewTabs(wid) => self.open_selected_folders(wid, false),
            Message::OpenInNewWindows(wid) => self.open_selected_folders(wid, true),
            Message::OpenItemLocation(wid, new_tab) => self.on_open_item_location(wid, new_tab),
            Message::RunSelected(wid) => self.on_run_selected(wid),
            Message::SetStarred(wid, paths, starred) => self.on_set_starred(wid, &paths, starred),
            Message::OpenNewFolderWithSelection(wid) => self.on_open_new_folder_with_selection(wid),
            other => return Some(other),
        }
        None
    }

    fn route_delete_and_links(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::TrashSelected(wid) => self.on_trash_selected(wid),
            Message::RestoreSelected(wid) => self.on_restore_selected(wid),
            Message::AskDeleteSelected(wid) => self.on_ask_delete_selected(wid),
            Message::ConfirmDelete(wid) => self.on_confirm_delete(wid),
            Message::AskEmptyTrash(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.dialog = Some(WindowDialog::ConfirmEmptyTrash);
                }
            }
            Message::ConfirmEmptyTrash(wid) => self.on_confirm_empty_trash(wid),
            Message::CreateLink(wid) => self.on_create_link(wid),
            Message::OpenTerminal(wid, dir) => self.on_open_terminal(wid, dir),
            Message::ToggleStar(wid, path) => self.on_toggle_star(wid, &path),
            other => return Some(other),
        }
        None
    }

    fn route_icons_and_tags(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PickIcon(wid, folder) => self.on_pick_icon(wid, folder),
            Message::SetIcon(wid, folder, picture) => self.on_set_icon(wid, folder, picture),
            Message::IconSet(wid, folder, set) => self.on_icon_set(wid, folder, set),
            message @ (Message::TagFiles(..)
            | Message::Tagged(..)
            | Message::SetTagColour(..)
            | Message::OpenTagColour(..)
            | Message::TagColourInput(..)
            | Message::TagColourPicked(..)
            | Message::TagColourClosed(..)
            | Message::OpenNewTag(..)
            | Message::NewTagInput(..)
            | Message::NewTagColour(..)
            | Message::ConfirmNewTag(..)
            | Message::AskRemoveTag(..)
            | Message::ConfirmRemoveTag(..)
            | Message::Retagged(..)
            | Message::OpenRenamePlace(..)
            | Message::RenamePlaceInput(..)
            | Message::ConfirmRenamePlace(..)) => self.tags_message(message),
            other => return Some(other),
        }
        None
    }

    fn route_sidebar_and_bookmarks(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::AddBookmark(wid, loc) => self.on_add_bookmark(wid, &loc),
            Message::MoveBookmark(moved, anchor, after) => {
                crate::bookmarks::move_to(&moved, Some((&anchor, after)));
            }
            Message::MoveTag(moved, anchor, after) => {
                crate::tags::move_to(&moved, Some((&anchor, after)));
            }
            Message::DragSidebarItem(wid, section, item, index, phase) => {
                self.on_drag_sidebar_item(wid, section, item, index, phase);
            }
            Message::SidebarItemOver(wid, section, before) => {
                let _ = self.on_sidebar_item_over(wid, section, before);
            }
            Message::DropSidebarItem(wid, section, slot, fallback) => {
                self.on_drop_sidebar_item(wid, section, slot, fallback);
            }
            Message::BookmarkFolders(wid, paths) => self.on_bookmark_folders(wid, paths),
            Message::RemoveBookmark(wid, loc) => self.on_remove_bookmark(wid, &loc),
            Message::ExtractSelected(wid) => self.on_extract_selected(wid),
            Message::RunDropIn(wid, entry, paths) => self.on_run_drop_in(wid, *entry, paths),
            Message::CreateFromTemplate(wid, template) => {
                self.on_create_from_template(wid, template);
            }
            Message::DropFiles(dropped) => self.apply_drop_files(*dropped),
            Message::DropAs(wid, dest, sources, choice) => {
                self.on_drop_as(wid, dest, sources, choice);
            }
            Message::Undo(wid) => self.undo(wid),
            Message::Redo(wid) => self.redo(wid),
            other => return Some(other),
        }
        None
    }

    fn route_properties(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenProperties(wid, explicit) => self.open_properties(wid, explicit),
            Message::OpenPropertiesForPath(wid, path) => self.open_properties_for_path(wid, path),
            Message::PropertiesTargetLoaded(wid, gen_id, entry) => {
                if gen_id == self.props_open_gen
                    && let Some(entry) = entry
                {
                    self.open_single_properties(wid, *entry);
                }
            }
            Message::SetPropertiesPage(wid, page) => self.on_set_properties_page(wid, page),
            Message::PropertiesDiskReady(wid, path, facts) => {
                self.on_properties_disk_ready(wid, &path, facts);
            }
            Message::OpenInDisks(device) => Self::on_open_in_disks(&device),
            Message::PropertiesSummaryReady(wid, generation, bytes, count) => {
                self.on_properties_summary_ready(wid, generation, bytes, count);
            }
            Message::RevealFromProperties(wid, dir, select) => {
                self.on_reveal_from_properties(wid, dir, select);
            }
            other => return Some(other),
        }
        None
    }

    fn route_permissions(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ToggleExecutableBit(wid, path) => self.on_toggle_executable_bit(wid, path),
            Message::ModeApplied(wid, path, mode, ok) => self.on_mode_applied(wid, &path, mode, ok),
            Message::FolderModeRefreshed(folder, mode) => {
                self.on_folder_mode_refreshed(&folder, mode);
            }
            Message::SetAccessLevel(wid, shift, level) => {
                self.on_set_access_level(wid, shift, level);
            }
            Message::OpenEnclosedAccess(wid) => self.on_open_enclosed_access(wid),
            Message::SetEnclosedAccess(wid, folders, class, choice) => {
                self.on_set_enclosed_access(wid, folders, class, choice);
            }
            Message::DismissEnclosedAccess(wid) => self.on_dismiss_enclosed_access(wid),
            Message::ConfirmEnclosedAccess(wid) => self.on_confirm_enclosed_access(wid),
            other => return Some(other),
        }
        None
    }

    fn route_preview(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenPreview(wid) => self.on_open_preview(wid),
            Message::PreviewStep(wid, delta) => self.on_preview_step(wid, delta),
            Message::PreviewSettled(wid, generation) => self.on_preview_settled(wid, generation),
            Message::PreviewLoaded {
                win,
                generation,
                shown,
            } => self.on_preview_loaded(win, generation, shown),
            Message::PreviewReveal(wid, generation) => self.on_preview_reveal(wid, generation),
            Message::PreviewPictureRead {
                win,
                generation,
                path,
            } => self.on_preview_picture_read(win, generation, &path),
            Message::PreviewOpen(wid) => self.on_preview_open(wid),
            other => return Some(other),
        }
        None
    }

    fn route_preview_viewport(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::PreviewPage(wid, delta) => self.on_preview_page(wid, delta),
            Message::PreviewPageDrawn {
                win,
                generation,
                page,
                drawn,
            } => self.on_preview_page_drawn(win, generation, page, drawn),
            Message::PreviewZoom(wid, step) => self.on_preview_zoom(wid, step),
            Message::PreviewZoomToggle(wid) => self.on_preview_zoom_toggle(wid),
            Message::PreviewPinch(wid, pinch) => self.on_preview_pinch(wid, pinch),
            Message::PreviewScroll(wid, delta) => self.on_preview_scroll(wid, delta),
            Message::PreviewPan(wid, drag) => self.on_preview_pan(wid, drag),
            Message::PreviewVideo(wid, event) => self.on_preview_video(wid, event),
            Message::PreviewVideoTick(wid, generation) => {
                self.on_preview_video_tick(wid, generation);
            }
            other => return Some(other),
        }
        None
    }

    fn route_create_and_rename(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenNewFolder(wid) => self.on_open_new_folder(wid),
            Message::NewFolderInput(wid, name) => self.on_new_folder_input(wid, name),
            Message::ConfirmNewFolder(wid) => self.on_confirm_new_folder(wid),
            Message::OpenNewFile(wid) => self.on_open_new_file(wid),
            Message::NewFileInput(wid, name) => self.on_new_file_input(wid, name),
            Message::ConfirmNewFile(wid) => self.on_confirm_new_file(wid),
            Message::OpenRename(wid) => self.on_open_rename(wid),
            Message::RenameInput(wid, name) => self.on_rename_input(wid, name),
            Message::ConfirmRename(wid) => self.on_confirm_rename(wid),
            other => return Some(other),
        }
        None
    }

    fn route_batch_rename(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::BatchRenameMode(wid, m) => self.on_batch_rename_mode(wid, m),
            Message::BatchRenameFind(wid, s) => self.on_batch_rename_find(wid, s),
            Message::BatchRenameReplace(wid, s) => self.on_batch_rename_replace(wid, s),
            Message::BatchRenameAdd(wid, s) => self.on_batch_rename_add(wid, s),
            Message::BatchRenameAtEnd(wid, v) => self.on_batch_rename_at_end(wid, v),
            Message::BatchRenamePrefix(wid, s) => self.on_batch_rename_prefix(wid, s),
            Message::BatchRenameStart(wid, v) => self.on_batch_rename_start(wid, v),
            Message::BatchRenamePad(wid, v) => self.on_batch_rename_pad(wid, v),
            Message::ConfirmBatchRename(wid) => self.on_confirm_batch_rename(wid),
            other => return Some(other),
        }
        None
    }

    fn route_compress(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenCompress(wid) => self.on_open_compress(wid),
            Message::CompressName(wid, name) => self.on_compress_name(wid, name),
            Message::CompressFormat(wid, idx) => self.on_compress_format(wid, idx),
            Message::ConfirmCompress(wid) => self.on_confirm_compress(wid),
            other => return Some(other),
        }
        None
    }

    fn route_folder_chooser(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenFolderChooser(wid, purpose) => self.on_open_folder_chooser(wid, purpose),
            Message::FolderChooserOpen(wid, dir) => self.on_folder_chooser_open(wid, dir),
            Message::FolderChooserLoaded {
                win,
                generation,
                dir,
                entries,
                error,
            } => self.on_folder_chooser_loaded(win, generation, &dir, entries, error),
            Message::FolderChooserSelect(wid, idx) => self.on_folder_chooser_select(wid, idx),
            Message::ConfirmFolderChooser(wid) => self.on_confirm_folder_chooser(wid),
            other => return Some(other),
        }
        None
    }

    fn route_open_with_and_unlock(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenWithDialog(wid, paths, mime) => self.on_open_with_dialog(wid, paths, mime),
            Message::OpenWithSearch(wid, s) => self.on_open_with_search(wid, s),
            Message::OpenWithToggleDefault(wid) => self.on_open_with_toggle_default(wid),
            Message::OpenWithToggleAll(wid) => self.on_open_with_toggle_all(wid),
            Message::OpenWithChoose(wid, id) => self.on_open_with_choose(wid, id),
            Message::OpenWithPick(wid, app) => self.on_open_with_pick(wid, *app),
            Message::ConfirmTrustExecutable(wid, path) => {
                self.on_confirm_trust_executable(wid, &path);
            }
            Message::UnlockPassphrase(wid, secret) => self.on_unlock_passphrase(wid, secret),
            Message::ConfirmUnlock(wid) => self.on_confirm_unlock(wid),
            other => return Some(other),
        }
        None
    }

    fn route_view_dialogs(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::OpenVisibleColumns(wid) => self.on_open_visible_columns(wid),
            Message::ToggleColumn(key) => Self::on_toggle_column(key),
            Message::OpenCaptions(wid) => self.on_open_captions(wid),
            Message::SetCaption(line, key) => Self::on_set_caption(line, key),
            Message::OpenSelectPattern(wid) => self.on_open_select_pattern(wid),
            Message::SelectPatternInput(wid, p) => self.on_select_pattern_input(wid, p),
            Message::ConfirmSelectPattern(wid) => self.on_confirm_select_pattern(wid),
            Message::PauseJob(id) => self.pause_job(id),
            Message::ResumeJob(id) => self.resume_job(id),
            Message::CancelJob(id) => {
                self.jobs.cancel(id);
            }
            Message::DismissDialog(wid) => self.on_dismiss_dialog(wid),
            Message::DismissToast(wid) => {
                if let Some(w) = self.win_mut(wid) {
                    w.toast = None;
                }
            }
            other => return Some(other),
        }
        None
    }

    fn route_desktop_events(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::DesktopOutputs(outputs) => {
                if let Some(desktop) = &mut self.desktop {
                    desktop.set_outputs(outputs);
                }
            }
            Message::DesktopPlaceFacts(facts) => {
                self.on_desktop_place_facts(facts);
            }
            Message::DesktopOn(output, message) => self.dispatch_desktop_on(&output, *message),
            Message::DragBegan(wid, _, uris) => {
                self.close_menu(wid);
                self.dragging_win = Some(wid);
                self.dragging = Rc::new(uris.iter().cloned().collect());
            }
            Message::DragEnded(_, refused) => self.clear_drag_marks(refused),
            Message::DesktopPlaceDrag(wid, id, drag) => self.drag_desktop_place(wid, id, drag),
            Message::DesktopPlacesDropped(wid, at) => self.on_desktop_places_dropped(wid, at),
            Message::DesktopBand(wid, drag) => self.band_desktop(wid, drag),
            Message::DesktopStep(wid, step, extend) => self.on_desktop_step(wid, step, extend),
            Message::DesktopType(wid, text) => self.on_desktop_type(wid, &text),
            Message::DesktopSpecialClick(wid, id, keys) => {
                self.on_desktop_special_click(wid, id, keys);
            }
            other => return Some(other),
        }
        None
    }

    fn route_desktop_menus_and_jobs(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::DesktopSpecialMenu(wid, id, at) => self.on_desktop_special_menu(wid, id, at),
            Message::DesktopOpenSpecial(wid, id) => self.activate_desktop_special(wid, &id),
            Message::DesktopMountDevice(wid, dev, open) => {
                self.mount_desktop_device(wid, *dev, open);
            }
            Message::SetDesktopArrangement(wid, arrangement) => {
                self.close_menu(wid);
                crate::prefs::change_desktop(|desktop| desktop.arrangement = arrangement);
            }
            Message::SetDesktopSort(wid, key) => {
                self.close_menu(wid);
                crate::prefs::change_desktop(|desktop| desktop.sort_key = key);
                self.handle(Message::SettingsReloaded);
            }
            Message::ToggleDesktopSortReversed(wid) => self.on_toggle_desktop_sort_reversed(wid),
            Message::SortDesktopNow(wid) => self.on_sort_desktop_now(wid),
            Message::DesktopPreviewSized(wid, size) => self.on_desktop_preview_sized(wid, size),
            Message::DesktopContextMenuKey(wid) => self.open_desktop_context_menu_from_key(wid),
            Message::DesktopBehind(output, light) => {
                if let Some(desktop) = &mut self.desktop {
                    let _ = desktop.set_behind(output, light);
                }
            }
            Message::DesktopSurfaceSized(output, width, height) => {
                let _ = self.on_desktop_surface_sized(output, width, height);
            }
            Message::QuestionName(name) => self.edit_question(|asking| asking.rename = name),
            Message::QuestionApplyAll => {
                self.edit_question(|asking| asking.apply_all = !asking.apply_all);
            }
            Message::QuestionPassword(password) => {
                self.edit_question(|asking| asking.password = password);
            }
            Message::Answer(reply) => self.answer(reply),
            Message::ForgetFinishedJobs => self.forget_finished_jobs(),
            Message::ShowFiles(wid, folder, files) => self.on_show_files(wid, folder, files),
            Message::JobEventReceived(slot) => {
                if let Some(event) = slot.lock().ok().and_then(|mut g| g.take()) {
                    self.job_event(event);
                }
            }
            Message::TransferEvent(event) => self.on_transfer_event(event),
            Message::TransfersFlushed => self.on_transfers_flushed(),
            Message::NotificationAction(action) => self.on_notification_action(action),
            Message::BackgroundNotifyDone => self.on_background_notify_done(),
            other => return Some(other),
        }
        None
    }

    fn route_connectivity(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ConnectDevicesChanged(devices) => {
                let _ = self.on_connect_devices_changed(devices);
            }
            Message::SendToDevice {
                win,
                device_id,
                device_name,
                paths,
            } => self.on_send_to_device(win, device_id, device_name, &paths),
            Message::ConnectSendFinished {
                win,
                device_name,
                result,
            } => self.on_connect_send_finished(win, &device_name, result),
            other => return Some(other),
        }
        None
    }

    fn route_file_manager1(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::FileManager1(req) => self.on_file_manager1(req),
            Message::FileManager1PropertiesLoaded { entries } => {
                self.on_file_manager1_properties_loaded(entries);
            }
            other => return Some(other),
        }
        None
    }

    fn route_workspace_messages(&mut self, message: Message) -> Option<Message> {
        let message = self.route_window_and_tabs(message)?;
        let message = self.route_tab_reordering(message)?;
        let message = self.route_navigation(message)?;
        let message = self.route_location_and_search(message)?;
        let message = self.route_background_loads(message)?;
        let message = self.route_view_and_zoom(message)?;
        let message = self.route_tree_and_columns(message)?;
        Some(message)
    }

    fn route_interaction_messages(&mut self, message: Message) -> Option<Message> {
        let message = self.route_selection(message)?;
        let message = self.route_context_menus(message)?;
        let message = self.route_clipboard(message)?;
        let message = self.route_file_actions(message)?;
        let message = self.route_delete_and_links(message)?;
        let message = self.route_icons_and_tags(message)?;
        let message = self.route_sidebar_and_bookmarks(message)?;
        let message = self.route_devices_and_prefs_dialog(message)?;
        Some(message)
    }

    fn route_dialog_and_preview_messages(&mut self, message: Message) -> Option<Message> {
        let message = self.route_properties(message)?;
        let message = self.route_permissions(message)?;
        let message = self.route_preview(message)?;
        let message = self.route_preview_viewport(message)?;
        let message = self.route_create_and_rename(message)?;
        let message = self.route_batch_rename(message)?;
        let message = self.route_compress(message)?;
        let message = self.route_folder_chooser(message)?;
        let message = self.route_open_with_and_unlock(message)?;
        let message = self.route_appimage_actions(message)?;
        let message = self.route_view_dialogs(message)?;
        Some(message)
    }

    fn route_settings_and_desktop_messages(&mut self, message: Message) -> Option<Message> {
        let message = self.route_general_preferences(message)?;
        let message = Self::route_menu_preferences(message)?;
        let message = self.route_desktop_preferences(message)?;
        let message = self.route_desktop_events(message)?;
        let message = self.route_desktop_menus_and_jobs(message)?;
        let message = self.route_connectivity(message)?;
        let message = self.route_file_manager1(message)?;
        Some(message)
    }

    pub(super) fn handle(&mut self, message: Message) {
        if let Message::InPane(wid, pane_idx, inner) = message {
            self.activate_pane(wid, pane_idx);
            self.handle(*inner);
            return;
        }
        let Some(message) = self.route_workspace_messages(message) else {
            return;
        };
        let Some(message) = self.route_interaction_messages(message) else {
            return;
        };
        let Some(message) = self.route_dialog_and_preview_messages(message) else {
            return;
        };
        let remaining = self.route_settings_and_desktop_messages(message);
        debug_assert!(remaining.is_none(), "unhandled spiral message");
    }
}
