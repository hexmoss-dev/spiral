//! Navigation, selection, view controls, and message routing for [`PortalApp`].

use super::ChooserPreview;
use super::DOUBLE_CLICK_MS;
use super::Message;
use super::Mode;
use super::PortalApp;
use super::session::AcceptOutcome;
use super::session::resolve_accept_outcome;
use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::enums::ViewMode;
use crate::location::Location;
use crate::naming::Verdict;
use crate::tr;
use crate::ui::state::BandPick;
use ashpd::PortalError;
use ashpd::desktop::file_chooser::SelectedFiles;
use meridian_toolkit::App;
use meridian_toolkit::Modifiers;
use std::path::Path;
use std::rc::Rc;
use std::sync::PoisonError;
use std::time::Instant;

impl PortalApp {
    fn step_history(&mut self, id: u64, forward: bool) {
        let params = self.session_mut(id).and_then(|s| {
            if forward {
                if s.history_pos + 1 >= s.history.len() {
                    return None;
                }
                s.history_pos += 1;
            } else {
                if s.history_pos == 0 {
                    return None;
                }
                s.history_pos -= 1;
            }
            s.location = s.history[s.history_pos].clone();
            s.reset_for_navigation();
            Some((
                s.location.clone(),
                s.show_hidden,
                s.sort_key,
                s.sort_reversed,
            ))
        });
        if let Some((loc, h, k, r)) = params {
            self.load_session(id, loc, h, k, r);
        }
    }

    fn zoom_session(&mut self, id: u64, steps: i32) {
        if let Some(s) = self.session_mut(id) {
            if s.view_mode == ViewMode::Grid {
                let next = crate::ui::zoom_steps(&crate::ui::GRID_ZOOM_SIZES, s.grid_zoom, steps);
                if next != s.grid_zoom {
                    s.grid_zoom = next;
                    crate::prefs::change_views(|v| v.chooser_grid_zoom = next);
                }
            } else {
                let next = crate::ui::zoom_steps(&crate::ui::LIST_ZOOM_SIZES, s.list_zoom, steps);
                if next != s.list_zoom {
                    s.list_zoom = next;
                    crate::prefs::change_views(|v| v.chooser_list_zoom = next);
                }
            }
        }
    }

    fn finish_session(&mut self, id: u64, res: ashpd::backend::Result<SelectedFiles>) {
        if let Some(pos) = self.sessions.iter().position(|s| s.id == id) {
            let mut sess = self.sessions.remove(pos);
            sess.load_cancel.cancel();
            sess.search_cancel.cancel();
            if let Some(prompt) = sess.vfs_prompt.take() {
                prompt.cancel();
            }
            if let Some(reply) = sess
                .reply
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                let _ = reply.send(res);
            }
        }
    }

    pub(super) fn navigate_session(&mut self, id: u64, loc: Location) {
        let params = self.session_mut(id).map(|s| {
            s.history.truncate(s.history_pos + 1);
            s.history.push(loc.clone());
            s.history_pos = s.history.len() - 1;
            s.location = loc.clone();
            s.reset_for_navigation();
            s.error = None;
            (s.show_hidden, s.sort_key, s.sort_reversed)
        });
        if let Some((h, k, r)) = params {
            self.load_session(id, loc, h, k, r);
        }
    }

    fn set_view_mode(&mut self, id: u64, mode: ViewMode) {
        if let Some(s) = self.session_mut(id)
            && s.view_mode != mode
        {
            s.view_mode = mode;
            crate::prefs::change_views(|v| v.chooser_view_mode = mode);
        }
    }

    fn toggle_view(&mut self, id: u64) {
        if let Some(s) = self.session_mut(id) {
            s.view_mode = match s.view_mode {
                ViewMode::Grid => ViewMode::List,
                _ => ViewMode::Grid,
            };
            let mode = s.view_mode;
            crate::prefs::change_views(|v| v.chooser_view_mode = mode);
        }
    }

    fn toggle_hidden(&mut self, id: u64) {
        let params = self.session_mut(id).map(|s| {
            s.show_hidden = !s.show_hidden;
            (
                s.location.clone(),
                s.show_hidden,
                s.sort_key,
                s.sort_reversed,
                s.searched(),
            )
        });
        if let Some((loc, h, k, r, searched)) = params {
            let is_path = loc.as_path().is_some();
            self.load_session(id, loc, h, k, r);
            if searched && is_path {
                self.search(id);
            }
        }
    }

    fn set_sort(&mut self, id: u64, key: SortKey, rev: bool) {
        crate::prefs::change_views(|v| {
            v.chooser_sort_key = key;
            v.chooser_sort_reversed = rev;
        });
        if let Some(s) = self.session_mut(id) {
            let kept = s.selected_paths();
            let query = s.search_query();
            let root = s.location.as_path().map(Path::to_path_buf);
            s.sort_key = key;
            s.sort_reversed = rev;
            let folders_first = crate::prefs::folders_first();
            crate::sort::sort_entries(
                Rc::make_mut(&mut s.entries).as_mut_slice(),
                key,
                rev,
                folders_first,
            );
            s.load_sort = (key, rev, folders_first);
            if let Some(results) = &mut s.search_results {
                crate::search::sort_results(
                    Rc::make_mut(results).as_mut_slice(),
                    root.as_deref(),
                    &query,
                    key,
                    rev,
                    folders_first,
                );
            }
            s.refresh_visible();
            s.select_paths(&kept);
        }
    }

    fn toggle_search(&mut self, id: u64) {
        let opened = self.session_mut(id).is_some_and(|s| {
            if s.search_open {
                s.end_search();
            } else {
                s.search_open = true;
                s.location_input = None;
            }
            s.search_open
        });
        if opened {
            self.sender.focus(("search-bar", id));
        }
    }

    fn click_item(&mut self, id: u64, idx: usize, keys: Modifiers) {
        let mut open_dir = None;
        let mut accept_now = false;
        if let Some(s) = self.session_mut(id)
            && let Some(entry) = s.visible_entries().get(idx).cloned()
        {
            let now = Instant::now();
            let is_double = s.last_click.is_some_and(|(li, at)| {
                li == idx && now.duration_since(at).as_millis() <= DOUBLE_CLICK_MS
            });
            s.last_click = Some((idx, now));
            s.cursor = Some(entry.path.clone());
            let multiple = matches!(s.mode, Mode::Open { multiple: true, .. });
            let click_keys = if multiple && s.selection_mode {
                Modifiers {
                    control: true,
                    ..Modifiers::default()
                }
            } else if multiple && !is_double {
                keys
            } else {
                Modifiers::default()
            };
            s.selection_mut().press(idx, click_keys);
            if matches!(s.mode, Mode::Save) && !entry.is_dir {
                s.save_name.clone_from(&entry.display_name);
            }
            if is_double && !s.selection_mode {
                if let Some(target) = entry.target_location() {
                    open_dir = Some(target);
                } else {
                    accept_now = true;
                }
            }
        }
        if let Some(loc) = open_dir {
            self.update(Message::Navigate(id, loc));
        } else if accept_now {
            self.update(Message::Accept(id));
        }
    }

    fn enter_selection_mode(&mut self, id: u64, idx: usize) {
        if let Some(s) = self.session_mut(id)
            && matches!(s.mode, Mode::Open { multiple: true, .. })
        {
            s.selection_mode = true;
            if !s.selection.is_chosen(idx) {
                s.selection_mut().press(
                    idx,
                    Modifiers {
                        control: true,
                        ..Modifiers::default()
                    },
                );
            }
        }
    }

    fn step_selection(&mut self, id: u64, to: usize, keys: Modifiers) {
        let Some(s) = self.session_mut(id) else {
            return;
        };
        let visible = s.visible_entries();
        let entry = visible.get(to).cloned();
        let Some(entry) = entry else {
            return;
        };
        s.cursor = Some(entry.path.clone());
        s.stepped += 1;
        let multiple = matches!(s.mode, Mode::Open { multiple: true, .. });
        let step_keys = if multiple { keys } else { Modifiers::default() };
        if !step_keys.control {
            s.selection_mut().press(to, step_keys);
        }
        if matches!(s.mode, Mode::Save) && !entry.is_dir {
            s.save_name.clone_from(&entry.display_name);
        }
    }

    pub(super) fn band_select(&mut self, id: u64, band: BandPick) -> bool {
        let Some(s) = self.session_mut(id) else {
            return false;
        };
        if matches!(s.mode, Mode::Open { multiple: true, .. }) {
            let base = s.band_base.get_or_insert_with(|| Rc::clone(&s.selection));
            let mut selection = (**base).clone();
            selection.band(band.cells, band.keys);
            let changed = selection != *s.selection;
            if changed {
                s.selection = Rc::new(selection);
            }
            if band.ended {
                s.band_base = None;
            }
            changed
        } else if let Some(&first) = band.cells.first() {
            let mut next = (*s.selection).clone();
            next.press(first, Modifiers::default());
            if next == *s.selection {
                false
            } else {
                s.selection = Rc::new(next);
                true
            }
        } else {
            false
        }
    }

    fn activate_selection(&mut self, id: u64) {
        let target = self.session_mut(id).and_then(|s| {
            let visible = s.visible_entries();
            let chosen: Vec<&FileEntry> = s
                .selection
                .chosen()
                .filter_map(|i| visible.get(i))
                .collect();
            match chosen.as_slice() {
                [only] => only.target_location(),
                _ => None,
            }
        });
        if let Some(loc) = target {
            self.update(Message::Navigate(id, loc));
        } else {
            self.update(Message::Accept(id));
        }
    }

    fn reload_session(&mut self, id: u64) {
        let params = self.session_mut(id).map(|s| {
            (
                s.location.clone(),
                s.show_hidden,
                s.sort_key,
                s.sort_reversed,
                s.searched() && s.location.as_path().is_some(),
            )
        });
        if let Some((loc, h, k, r, searched)) = params {
            self.load_session(id, loc, h, k, r);
            if searched {
                self.search(id);
            }
        }
    }

    fn toggle_preview(&mut self, id: u64) {
        let thumbnails = self.thumbnails.clone();
        let to_load = self.session_mut(id).and_then(|s| {
            if s.preview.is_some() {
                s.preview = None;
                return None;
            }
            let visible = s.visible_entries();
            let mut entry = s
                .selection
                .chosen()
                .next()
                .and_then(|i| visible.get(i))
                .cloned()?;
            if entry.is_dir {
                return None;
            }
            thumbnails.attach_to(&mut entry);
            s.preview_gen += 1;
            let generation = s.preview_gen;
            s.preview = Some(ChooserPreview {
                entry: entry.clone(),
                shown: crate::ui::preview::Shown::Nothing,
                text_editor: None,
                loading: true,
                generation,
            });
            Some((entry, generation))
        });
        if let Some((entry, generation)) = to_load {
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let shown = blocking::unblock(move || crate::ui::preview::load(&entry)).await;
                sender.send(Message::PreviewLoaded(id, generation, shown));
            })
            .detach();
        }
    }

    fn dismiss_on_escape(&mut self, id: u64) {
        let dismissed = self.session_mut(id).is_some_and(|s| {
            if let Some(prompt) = s.vfs_prompt.take() {
                prompt.cancel();
                true
            } else if s.unlock.is_some() {
                s.unlock = None;
                true
            } else if s.connect_server.is_some() {
                s.connect_server = None;
                true
            } else if s.preview.is_some() {
                s.preview = None;
                true
            } else if s.new_folder.is_some() {
                s.new_folder = None;
                true
            } else if s.replacing.is_some() {
                s.replacing = None;
                true
            } else if s.location_input.is_some() {
                s.location_input = None;
                s.location_completion = None;
                true
            } else if s.search_open {
                s.end_search();
                true
            } else if s.selection_mode {
                s.selection_mode = false;
                s.clear_selection();
                true
            } else {
                false
            }
        });
        if !dismissed {
            self.update(Message::Cancel(id));
        }
    }

    fn accept_session(&mut self, id: u64) {
        let outcome = self
            .session_mut(id)
            .map_or(AcceptOutcome::Stay, resolve_accept_outcome);
        match outcome {
            AcceptOutcome::Reply(res) => self.finish_session(id, res),
            AcceptOutcome::Enter(loc) => self.update(Message::Navigate(id, loc)),
            AcceptOutcome::Stay => {}
        }
    }

    fn edit_location_input(&mut self, id: u64, text: String) {
        let sender = self.sender.clone();
        let Some(s) = self.session_mut(id) else {
            return;
        };
        // Completed after typing only, so deleting never fights the completion.
        let grew = text.len() > s.location_input.as_ref().map_or(0, String::len);
        s.location_input = Some(text.clone());
        s.location_completion = None;
        if grew {
            let current = s.location.clone();
            meridian_loop::Task::start(async move {
                let typed = text.clone();
                let suffix =
                    blocking::unblock(move || crate::location::folder_completion(&typed, &current))
                        .await;
                if let Some(suffix) = suffix {
                    sender.send(Message::LocationCompleted(id, text, suffix));
                }
            })
            .detach();
        }
    }

    fn submit_location(&mut self, id: u64) {
        let found = self.session_mut(id).and_then(|s| {
            let typed = s.location_input.take()?;
            s.location_completion = None;
            let found = Location::from_user_input(&typed, &s.location);
            if found.is_none() {
                s.error = Some(tr!("location-does-not-exist"));
            }
            found
        });
        if let Some(location) = found {
            self.update(Message::Navigate(id, location));
        }
    }

    fn reset_zoom(&mut self, id: u64) {
        if let Some(s) = self.session_mut(id) {
            if s.view_mode == ViewMode::Grid {
                s.grid_zoom = 96;
                crate::prefs::change_views(|v| v.chooser_grid_zoom = 96);
            } else {
                s.list_zoom = 32;
                crate::prefs::change_views(|v| v.chooser_list_zoom = 32);
            }
        }
    }

    fn confirm_new_folder(&mut self, id: u64) {
        let made = self.session_mut(id).and_then(|s| {
            let name = s.new_folder.take()?;
            let trimmed = name.trim();
            let dir = s.location.as_path()?;
            if let Verdict::Error(error) =
                crate::naming::validate(trimmed, None, true, crate::naming::name_max(dir))
            {
                s.error = Some(if error.is_empty() {
                    tr!("enter-a-valid-file-name")
                } else {
                    error
                });
                return None;
            }
            let path = dir.join(trimmed);
            match std::fs::create_dir(&path) {
                Ok(()) => {
                    s.select_after = Some(path);
                    Some((
                        s.location.clone(),
                        s.show_hidden,
                        s.sort_key,
                        s.sort_reversed,
                    ))
                }
                Err(error) => {
                    s.error = Some(error.to_string());
                    None
                }
            }
        });
        if let Some((location, hidden, key, reversed)) = made {
            self.load_session(id, location, hidden, key, reversed);
        }
    }

    pub(super) fn update_session(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Incoming(slot) => self.accept_incoming(&slot),
            Message::ClockFormatChanged(clock_24h) => self.clock_24h = clock_24h,
            Message::CornerScaleChanged(corner_scale) => self.corner_scale = corner_scale,
            Message::Devices(devices) => {
                if *self.devices != devices {
                    self.devices = Rc::new(devices);
                }
            }
            Message::DevicesChanged => {
                if !self.sessions.is_empty() {
                    self.read_devices();
                }
            }
            Message::Redraw => {}
            Message::ThumbnailsReady(batch) => {
                let _ = self.apply_thumbnails_ready(&batch);
            }
            Message::ActivateDevice(id, dev) => self.activate_device(id, *dev),
            Message::DeviceMounted(id, mounted) => self.finish_device_mount(id, mounted),
            Message::EjectDevice(id, dev) => {
                let sender = self.sender.clone();
                meridian_loop::Task::start(async move {
                    let res = crate::disks::unmount_device(&dev, false).await.map(|_| ());
                    sender.send(Message::DeviceUnmounted(id, res));
                })
                .detach();
            }
            Message::DeviceUnmounted(id, res) => {
                self.read_devices();
                if let Err(err) = res
                    && let Some(s) = self.session_mut(id)
                {
                    s.error = Some(err.to_string());
                }
            }
            Message::VfsDiscovered(entries) => {
                crate::vfs::set_cached_discovered(entries.clone());
                let listed = Rc::new(crate::vfs::discovered_file_entries(&entries));
                for s in &mut self.sessions {
                    if s.location == Location::Network {
                        s.entries = Rc::clone(&listed);
                        s.refresh_visible();
                    }
                }
            }
            Message::VfsEvent(event) => {
                if let crate::vfs::VfsEvent::MountLost { id: mount_id, .. } = event {
                    let mut mounts = crate::vfs::cached_mounts();
                    mounts.retain(|mount| mount.id != mount_id);
                    crate::vfs::set_cached_mounts(mounts);
                }
                self.read_devices();
                if self.display.is_some()
                    && self
                        .sessions
                        .iter()
                        .any(|s| s.location == Location::Network)
                {
                    let sender = self.sender.clone();
                    meridian_loop::Task::start(async move {
                        if let Ok(entries) = crate::vfs::list_discovered().await {
                            sender.send(Message::VfsDiscovered(entries));
                        }
                    })
                    .detach();
                }
            }
            Message::WindowChanged { id, width, height } => {
                if let Some(s) = self.session_mut(id) {
                    s.window_size = Some((width, height));
                    s.narrow = width < 600.0;
                }
            }
            Message::Cancel(id) => {
                self.finish_session(id, Err(PortalError::Cancelled("cancelled".into())));
            }
            other => return Some(other),
        }
        None
    }

    pub(super) fn update_navigation(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::Navigate(id, loc) => self.navigate_session(id, loc),
            Message::GoBack(id) => {
                if self.sessions.iter().any(|s| s.id == id && s.search_open) {
                    if let Some(s) = self.session_mut(id) {
                        s.end_search();
                    }
                } else {
                    self.step_history(id, false);
                }
            }
            Message::GoForward(id) => self.step_history(id, true),
            Message::GoUp(id) => {
                if let Some(parent) = self.session_mut(id).and_then(|s| s.location.parent()) {
                    self.update(Message::Navigate(id, parent));
                }
            }
            Message::ToggleView(id) => self.toggle_view(id),
            Message::SetViewMode(id, mode) => self.set_view_mode(id, mode),
            Message::EditLeftOut(id, left) => {
                if let Some(s) = self.session_mut(id) {
                    s.edit_left_out = left;
                }
            }
            Message::ToggleHidden(id) => self.toggle_hidden(id),
            Message::SetSort(id, key, rev) => self.set_sort(id, key, rev),
            Message::Reload(id) => self.reload_session(id),
            Message::FolderLoaded(id, generation, entries) => {
                self.apply_folder_loaded(id, generation, entries);
            }
            Message::FolderChunk(id, generation, chunk, finished) => {
                self.apply_folder_chunk(id, generation, chunk, finished);
            }
            Message::Zoom(id, inward) => self.zoom_session(id, if inward { 1 } else { -1 }),
            Message::ZoomSteps(id, steps) => self.zoom_session(id, steps),
            Message::ZoomReset(id) => self.reset_zoom(id),
            other => return Some(other),
        }
        None
    }

    pub(super) fn update_selection(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::ToggleSearch(id) => self.toggle_search(id),
            Message::SearchInput(id, text) => {
                if let Some(s) = self.session_mut(id) {
                    s.search_text = text;
                }
                self.search(id);
            }
            Message::SearchLoaded(id, generation, entries, finished) => {
                self.apply_search_loaded(id, generation, entries, finished);
            }
            Message::SaveNameInput(id, text) => {
                if let Some(s) = self.session_mut(id) {
                    s.save_name = text;
                    s.error = None;
                }
            }
            Message::SelectFilter(id, idx) => {
                if let Some(s) = self.session_mut(id)
                    && idx < s.filters.len()
                    && s.active_filter != idx
                {
                    s.active_filter = idx;
                    s.refresh_visible();
                    s.clear_selection();
                    s.band_base = None;
                    s.last_click = None;
                    if let Some(cursor) = &s.cursor
                        && !s.visible_entries().iter().any(|e| &e.path == cursor)
                    {
                        s.cursor = None;
                    }
                }
            }
            Message::SetChoice(id, key, value) => {
                if let Some(s) = self.session_mut(id) {
                    s.choice_values.insert(key, value);
                }
            }
            Message::ItemClick(id, idx, keys) => self.click_item(id, idx, keys),
            Message::EnterSelectionMode(id, idx) => self.enter_selection_mode(id, idx),
            Message::ExitSelectionMode(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.selection_mode = false;
                    s.clear_selection();
                }
            }
            Message::Step(id, to, keys) => self.step_selection(id, to, keys),
            Message::BandSelect(id, band) => {
                let _ = self.band_select(id, band);
            }
            Message::SelectAll(id) => {
                if let Some(s) = self.session_mut(id)
                    && matches!(s.mode, Mode::Open { multiple: true, .. })
                {
                    let len = s.visible_entries().len();
                    s.selection_mut().all(len);
                }
            }
            Message::ActivateSelection(id) => self.activate_selection(id),
            other => return Some(other),
        }
        None
    }

    pub(super) fn update_location_bar(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::StartEditLocation(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.end_search();
                    s.location_input = Some(s.location.editable_text());
                    s.location_completion = None;
                }
                self.sender.focus(("location-bar", id));
            }
            Message::EditLocationInput(id, text) => self.edit_location_input(id, text),
            Message::LocationCompleted(id, typed, suffix) => {
                if let Some(s) = self.session_mut(id)
                    && s.location_input.as_ref() == Some(&typed)
                {
                    s.location_completion = Some(suffix);
                }
            }
            Message::SubmitLocation(id) => self.submit_location(id),
            Message::CancelEditLocation(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.location_input = None;
                    s.location_completion = None;
                }
            }
            other => return Some(other),
        }
        None
    }

    pub(super) fn update_dialogs(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::TogglePreview(id) => self.toggle_preview(id),
            Message::PreviewLoaded(id, generation, shown) => {
                if let Some(s) = self.session_mut(id)
                    && let Some(preview) = &mut s.preview
                    && preview.generation == generation
                {
                    preview.text_editor = match &shown {
                        crate::ui::preview::Shown::Text(text) => Some(
                            crate::ui::preview::TextEditor::new(&preview.entry.path, text),
                        ),
                        _ => None,
                    };
                    preview.shown = shown;
                    preview.loading = false;
                }
            }
            Message::DismissPreview(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.preview = None;
                }
            }
            Message::EscapePressed(id) => self.dismiss_on_escape(id),
            Message::Accept(id) => self.accept_session(id),
            Message::OpenNewFolder(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.new_folder = Some(String::new());
                }
            }
            Message::NewFolderInput(id, text) => {
                if let Some(s) = self.session_mut(id) {
                    s.new_folder = Some(text);
                }
            }
            Message::ConfirmReplace(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.replace_agreed = s.replacing.take().unwrap_or_default();
                }
                self.update(Message::Accept(id));
            }
            Message::DismissReplace(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.replacing = None;
                }
            }
            Message::DismissNewFolder(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.new_folder = None;
                }
            }
            Message::ConfirmNewFolder(id) => self.confirm_new_folder(id),
            Message::OpenConnectServer(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.connect_server = Some(crate::ui::vfs_dialogs::ConnectServerState::default());
                }
            }
            Message::ConnectServerAction(id, action) => self.handle_connect_action(id, action),
            Message::VfsPromptRequested(id, request, reply) => {
                let tx = reply.lock().ok().and_then(|mut slot| slot.take())?;
                if let Some(s) = self.session_mut(id) {
                    if let Some(old) = s.vfs_prompt.take() {
                        old.cancel();
                    }
                    s.vfs_prompt = Some(crate::ui::vfs_dialogs::VfsPromptState::new(*request, tx));
                } else {
                    let _ = tx.send(spiral_vfs_common::PromptReply::Cancel);
                }
            }
            Message::VfsPromptAction(id, action) => {
                if let Some(s) = self.session_mut(id)
                    && s.vfs_prompt
                        .as_mut()
                        .is_some_and(|prompt| prompt.apply(action))
                {
                    s.vfs_prompt = None;
                }
            }
            Message::VfsExportsLoaded(id, generation, res) => match res {
                Ok(entries) => self.apply_folder_loaded(id, generation, entries),
                Err(err) => {
                    if let Some(s) = self.session_mut(id)
                        && s.load_gen == generation
                    {
                        s.error = Some(err.to_string());
                    }
                }
            },
            Message::VfsMounted(id, generation, target, from_connect, outcome) => {
                self.finish_vfs_mount(id, generation, &target, from_connect, outcome);
            }
            other => return Some(other),
        }
        None
    }
}
