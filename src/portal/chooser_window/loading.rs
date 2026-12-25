//! Directory loading, search, thumbnails, device mounting, and VFS prompts for [`PortalApp`].

use super::Message;
use super::PortalApp;
use super::UnlockPrompt;
use super::session::build_session;
use super::session::spawn_path_loader;
use super::session::watch_reply_cancellation;
use crate::disks::DiskDevice;
use crate::entry::FileEntry;
use crate::enums::SortKey;
use crate::location::Location;
use crate::portal::Request;
use futures_channel::oneshot;
use meridian_toolkit::App;
use meridian_toolkit::Modifiers;
use meridian_toolkit::Secret;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;

impl PortalApp {
    /// Preloads a local directory synchronously on initial session open within
    /// the startup budget so the first frame populates before falling back to
    /// async streaming.
    fn try_preload_session(&mut self, id: u64) -> bool {
        let folders_first = crate::prefs::folders_first();
        let Some((dir, show_hidden, sort, rev, generation)) = self.session_mut(id).and_then(|s| {
            let dir = s.location.as_path()?.to_path_buf();
            s.load_cancel.cancel();
            s.load_cancel = crate::search::CancelGuard::new();
            s.load_gen += 1;
            s.load_listed = false;
            s.load_sort = (s.sort_key, s.sort_reversed, folders_first);
            Some((dir, s.show_hidden, s.sort_key, s.sort_reversed, s.load_gen))
        }) else {
            return false;
        };
        let read_tags = crate::prefs::use_tags();
        let count_items = crate::prefs::counts_for(&Location::Path(dir.clone()));
        let crate::folder::PreloadOutcome::Complete(mut entries, _) =
            crate::folder::preload_directory(
                &dir,
                show_hidden,
                read_tags,
                count_items,
                crate::folder::STARTUP_PRELOAD_BUDGET,
                crate::folder::STARTUP_PRELOAD_LIMIT,
            )
        else {
            return false;
        };
        crate::sort::sort_entries(&mut entries, sort, rev, folders_first);
        self.apply_folder_loaded(id, generation, entries);
        true
    }

    pub(super) fn load_session(
        &mut self,
        id: u64,
        loc: Location,
        show_hidden: bool,
        sort: SortKey,
        rev: bool,
    ) {
        let folders_first = crate::prefs::folders_first();
        let Some((generation, cancel)) = self.session_mut(id).map(|s| {
            s.load_cancel.cancel();
            s.load_cancel = crate::search::CancelGuard::new();
            s.load_gen += 1;
            s.load_listed = false;
            s.load_sort = (sort, rev, folders_first);
            (s.load_gen, s.load_cancel.flag())
        }) else {
            return;
        };
        let sender = self.sender.clone();
        match loc {
            Location::Computer => {
                if let Some(s) = self.session_mut(id) {
                    s.entries = Rc::new(Vec::new());
                    s.refresh_visible();
                }
                self.read_devices();
            }
            Location::Network => {
                let cached = crate::vfs::discovered_file_entries(&crate::vfs::cached_discovered());
                if let Some(s) = self.session_mut(id) {
                    s.entries = Rc::new(cached);
                    s.refresh_visible();
                }
                if self.display.is_some() {
                    meridian_loop::Task::start(async move {
                        if let Ok(entries) = crate::vfs::list_discovered().await {
                            sender.send(Message::VfsDiscovered(entries));
                        }
                    })
                    .detach();
                }
            }
            Location::RemoteHost(host_uri) => {
                let handler = self.vfs_prompt_handler(id);
                meridian_loop::Task::start(async move {
                    let res = crate::vfs::list_exports(host_uri.as_str(), handler)
                        .await
                        .map(|exports| crate::vfs::export_file_entries(&exports));
                    sender.send(Message::VfsExportsLoaded(id, generation, res));
                })
                .detach();
            }
            Location::Remote(remote_uri) => {
                if let Some((_, mounted)) = crate::vfs::cached_mount_for_uri(&remote_uri) {
                    self.replace_session_location(id, Location::Path(mounted.clone()));
                    self.load_session(id, Location::Path(mounted), show_hidden, sort, rev);
                    return;
                }
                self.start_remote_mount(id, generation, remote_uri, false);
            }
            Location::Path(dir) => {
                spawn_path_loader(
                    sender,
                    id,
                    generation,
                    dir,
                    show_hidden,
                    sort,
                    rev,
                    folders_first,
                    cancel,
                );
            }
            other => {
                meridian_loop::Task::start(async move {
                    let listing = blocking::unblock(move || {
                        crate::folder::load(&other, show_hidden, sort, rev)
                    })
                    .await;
                    sender.send(Message::FolderLoaded(id, generation, listing.entries));
                })
                .detach();
            }
        }
    }

    /// Searches for what is typed from the folder shown, and in what is in
    /// it, as the window's search does; a list is searched among what it
    /// lists.
    pub(super) fn search(&mut self, id: u64) {
        let sender = self.sender.clone();
        let Some(s) = self.session_mut(id) else {
            return;
        };
        s.search_cancel.cancel();
        s.search_cancel = crate::search::CancelGuard::new();
        s.search_gen += 1;
        s.clear_selection();
        let query = s.search_query();
        if query.is_empty() {
            s.search_results = None;
            s.searching = false;
            s.refresh_visible();
            return;
        }
        let Some(root) = s.location.as_path().map(Path::to_path_buf) else {
            let mut hits: Vec<FileEntry> = s
                .entries
                .iter()
                .filter(|e| query.matches_name(e))
                .cloned()
                .collect();
            crate::search::sort_results(
                &mut hits,
                None,
                &query,
                s.sort_key,
                s.sort_reversed,
                crate::prefs::folders_first(),
            );
            s.search_results = Some(Rc::new(hits));
            s.searching = false;
            s.refresh_visible();
            return;
        };
        s.search_results = Some(Rc::new(Vec::new()));
        s.searching = true;
        s.refresh_visible();
        let generation = s.search_gen;
        let cancel = s.search_cancel.flag();
        crate::search::start(root, query, cancel, move |entries, finished| {
            sender.send(Message::SearchLoaded(id, generation, entries, finished));
        });
    }

    /// Reads hardware mounts, managed VFS mounts, lazy MTP devices, and saved servers.
    pub(super) fn read_devices(&self) {
        let read_remote_space = self
            .sessions
            .iter()
            .any(|s| s.location == Location::Computer);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let devices = crate::disks::list_devices_async(read_remote_space).await;
            sender.send(Message::Devices(devices));
        })
        .detach();
    }

    pub(super) fn accept_incoming(&mut self, slot: &Arc<Mutex<Option<Request>>>) {
        let Some(req) = slot.lock().ok().and_then(|mut g| g.take()) else {
            return;
        };
        crate::prefs::invalidate();
        let id = self.next_id;
        self.next_id += 1;
        let mut sess = build_session(id, req);
        sess.cancel_watch = Some(watch_reply_cancellation(
            id,
            Arc::clone(&sess.reply),
            self.sender.clone(),
        ));
        let (loc, show_hidden, sort, rev) = (
            sess.location.clone(),
            sess.show_hidden,
            sess.sort_key,
            sess.sort_reversed,
        );
        self.sessions.push(sess);
        let is_computer = loc == Location::Computer;
        if !self.try_preload_session(id) {
            self.load_session(id, loc, show_hidden, sort, rev);
        }
        if !is_computer {
            self.read_devices();
        }
    }

    pub(super) fn apply_thumbnails_ready(&mut self, batch: &[(PathBuf, u64, PathBuf)]) -> bool {
        if batch.is_empty() {
            return false;
        }
        self.thumbnails.insert_batch(batch);
        let by_path: HashMap<&Path, (u64, &PathBuf)> = batch
            .iter()
            .map(|(path, modified, thumb)| (path.as_path(), (*modified, thumb)))
            .collect();
        let batch_parents: HashSet<&Path> = batch
            .iter()
            .filter_map(|(path, _, _)| path.parent())
            .collect();
        let lookup = |e: &FileEntry| -> Option<&PathBuf> {
            if e.is_dir {
                return None;
            }
            let &(modified, thumb) = by_path.get(e.path.as_path())?;
            (crate::thumbnails::mtime_of(e) == modified).then_some(thumb)
        };
        let mut changed = false;
        for s in &mut self.sessions {
            if let Some(preview) = &mut s.preview
                && let Some(thumb) = lookup(&preview.entry)
            {
                preview.entry.thumbnail = Some(thumb.clone());
                changed = true;
            }
            let entries_may_match = s
                .location
                .as_path()
                .is_none_or(|dir| batch_parents.contains(dir));
            let matched = (entries_may_match && s.entries.iter().any(|e| lookup(e).is_some()))
                || s.search_results
                    .as_deref()
                    .is_some_and(|r| r.iter().any(|e| lookup(e).is_some()));
            if matched {
                s.thumb_gen = s.thumb_gen.wrapping_add(1);
                changed = true;
            }
        }
        changed
    }

    fn vfs_prompt_handler(&self, id: u64) -> crate::vfs::PromptHandler {
        let sender = self.sender.clone();
        Rc::new(move |request| {
            let (tx, rx) = oneshot::channel();
            sender.send(Message::VfsPromptRequested(
                id,
                Box::new(request),
                Arc::new(Mutex::new(Some(tx))),
            ));
            rx
        })
    }

    fn start_remote_mount(
        &self,
        id: u64,
        generation: u64,
        target: spiral_vfs_common::RemoteUri,
        from_connect: bool,
    ) {
        let handler = self.vfs_prompt_handler(id);
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let outcome = crate::vfs::mount(target.as_str(), handler).await;
            sender.send(Message::VfsMounted(
                id,
                generation,
                target,
                from_connect,
                outcome,
            ));
        })
        .detach();
    }

    fn replace_session_location(&mut self, id: u64, loc: Location) {
        if let Some(s) = self.session_mut(id) {
            let pos = s.history_pos;
            s.location = loc.clone();
            if let Some(slot) = s.history.get_mut(pos) {
                *slot = loc;
            }
        }
    }

    pub(super) fn sync_discovery_lease(&mut self) {
        if self.display.is_none() {
            self.discovery_lease = None;
            return;
        }
        let wanted = self
            .sessions
            .iter()
            .any(|s| s.location == Location::Network || s.connect_server.is_some());
        match (wanted, self.discovery_lease.is_some()) {
            (true, false) => self.discovery_lease = Some(crate::vfs::DiscoveryLease::acquire()),
            (false, true) => self.discovery_lease = None,
            _ => {}
        }
    }

    pub(super) fn activate_device(&mut self, id: u64, dev: DiskDevice) {
        if let Some(mount_point) = dev.mount_point {
            self.update(Message::Navigate(id, Location::Path(mount_point)));
        } else if dev.is_encrypted
            && let Some(object_path) = dev.object_path
        {
            if let Some(s) = self.session_mut(id) {
                s.error = None;
                s.unlock = Some(UnlockPrompt {
                    object_path,
                    name: dev.name,
                    passphrase: Secret::default(),
                });
            }
        } else if !dev.is_encrypted
            && let Some(object_path) = dev.object_path
        {
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let mounted = crate::disks::mount_device(&object_path).await;
                sender.send(Message::DeviceMounted(id, mounted));
            })
            .detach();
        } else if let Some(remote_uri) = dev.remote_uri
            && let Some(target) = Location::from_uri(&remote_uri)
        {
            self.update(Message::Navigate(id, target));
        }
    }

    fn confirm_unlock(&mut self, id: u64) {
        let prompt = self.session_mut(id).and_then(|s| s.unlock.take());
        let Some(prompt) = prompt else {
            return;
        };
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let res = crate::disks::unlock_and_mount_device(
                &prompt.object_path,
                prompt.passphrase.as_str(),
            )
            .await;
            sender.send(Message::DeviceMounted(id, res));
        })
        .detach();
    }

    pub(super) fn update_unlock(&mut self, message: Message) -> Option<Message> {
        match message {
            Message::UnlockPassphrase(id, secret) => {
                if let Some(s) = self.session_mut(id)
                    && let Some(prompt) = &mut s.unlock
                {
                    prompt.passphrase = secret;
                }
            }
            Message::ConfirmUnlock(id) => self.confirm_unlock(id),
            Message::DismissUnlock(id) => {
                if let Some(s) = self.session_mut(id) {
                    s.unlock = None;
                }
            }
            other => return Some(other),
        }
        None
    }

    pub(super) fn finish_device_mount(
        &mut self,
        id: u64,
        mounted: Result<PathBuf, crate::disks::MountError>,
    ) {
        self.read_devices();
        match mounted {
            Ok(mount_point) => self.update(Message::Navigate(id, Location::Path(mount_point))),
            Err(error) => {
                if let Some(s) = self.session_mut(id) {
                    s.error = Some(error.to_string());
                }
            }
        }
    }

    pub(super) fn apply_search_loaded(
        &mut self,
        id: u64,
        generation: u64,
        entries: Vec<FileEntry>,
        finished: bool,
    ) {
        if let Some(s) = self.session_mut(id)
            && s.search_gen == generation
        {
            let kept = s.selected_paths();
            let query = s.search_query();
            let root = s.location.as_path().map(Path::to_path_buf);
            let (sort_key, sort_reversed) = (s.sort_key, s.sort_reversed);
            let results = Rc::make_mut(s.search_results.get_or_insert_with(|| Rc::new(Vec::new())));
            crate::search::merge_results(
                results,
                entries,
                root.as_deref(),
                &query,
                sort_key,
                sort_reversed,
                crate::prefs::folders_first(),
            );
            s.refresh_visible();
            s.select_paths(&kept);
            if finished {
                s.searching = false;
            }
        }
    }

    pub(super) fn apply_folder_loaded(
        &mut self,
        id: u64,
        generation: u64,
        entries: Vec<FileEntry>,
    ) {
        if let Some(s) = self.session_mut(id)
            && s.load_gen == generation
        {
            s.load_listed = true;
            s.pending_select.clear();
            s.entries = Rc::new(entries);
            if s.searched() && s.location.as_path().is_none() {
                let kept = s.selected_paths();
                let query = s.search_query();
                let mut hits: Vec<FileEntry> = s
                    .entries
                    .iter()
                    .filter(|e| query.matches_name(e))
                    .cloned()
                    .collect();
                crate::search::sort_results(
                    &mut hits,
                    None,
                    &query,
                    s.sort_key,
                    s.sort_reversed,
                    crate::prefs::folders_first(),
                );
                s.search_results = Some(Rc::new(hits));
                s.refresh_visible();
                s.select_paths(&kept);
            } else {
                s.refresh_visible();
            }
            if let Some(made) = s.select_after.take()
                && let Some(at) = s.visible_entries().iter().position(|e| e.path == made)
            {
                s.clear_selection();
                s.selection_mut().press(at, Modifiers::default());
                s.cursor = Some(made);
            }
        }
    }

    pub(super) fn apply_folder_chunk(
        &mut self,
        id: u64,
        generation: u64,
        chunk: Vec<FileEntry>,
        finished: bool,
    ) {
        if let Some(s) = self.session_mut(id)
            && s.load_gen == generation
        {
            if !s.load_listed {
                s.load_listed = true;
                if s.pending_select.is_empty() {
                    s.pending_select = s.selected_paths();
                }
                s.entries = Rc::new(Vec::new());
            }
            let mut wanted = s.selected_paths();
            for path in &s.pending_select {
                if !wanted.contains(path) {
                    wanted.push(path.clone());
                }
            }
            if !chunk.is_empty() {
                let current_sort = (s.sort_key, s.sort_reversed, crate::prefs::folders_first());
                let target = Rc::make_mut(&mut s.entries);
                if s.load_sort == current_sort {
                    crate::sort::merge_sorted_entries(
                        target,
                        chunk,
                        current_sort.0,
                        current_sort.1,
                        current_sort.2,
                    );
                } else {
                    target.extend(chunk);
                    crate::sort::sort_entries(
                        target,
                        current_sort.0,
                        current_sort.1,
                        current_sort.2,
                    );
                    s.load_sort = current_sort;
                }
            }
            s.refresh_visible();
            if !wanted.is_empty() {
                s.select_paths(&wanted);
            }
            if finished {
                s.pending_select.clear();
                if let Some(made) = s.select_after.take()
                    && let Some(at) = s.visible_entries().iter().position(|e| e.path == made)
                {
                    s.clear_selection();
                    s.selection_mut().press(at, Modifiers::default());
                    s.cursor = Some(made);
                }
            }
        }
    }

    pub(super) fn finish_vfs_mount(
        &mut self,
        id: u64,
        generation: u64,
        target: &spiral_vfs_common::RemoteUri,
        from_connect: bool,
        outcome: Result<spiral_vfs_common::MountInfo, crate::vfs::VfsError>,
    ) {
        self.read_devices();
        match outcome {
            Ok(info) => {
                let dest = crate::vfs::mount_for_uri_in(target, std::slice::from_ref(&info))
                    .map_or_else(|| PathBuf::from(&info.mount_path), |(_, path)| path);
                if from_connect {
                    if let Some(s) = self.session_mut(id) {
                        s.connect_server = None;
                    }
                    self.navigate_session(id, Location::Path(dest));
                } else if let Some((h, k, r)) = self
                    .session_mut(id)
                    .filter(|s| s.load_gen == generation)
                    .map(|s| (s.show_hidden, s.sort_key, s.sort_reversed))
                {
                    self.replace_session_location(id, Location::Path(dest.clone()));
                    self.load_session(id, Location::Path(dest), h, k, r);
                }
            }
            Err(err) => {
                if let Some(s) = self.session_mut(id) {
                    if from_connect && let Some(connect) = &mut s.connect_server {
                        connect.busy = false;
                        connect.error = Some(err.to_string());
                    } else {
                        s.error = Some(err.to_string());
                    }
                }
            }
        }
    }

    pub(super) fn handle_connect_action(
        &mut self,
        id: u64,
        action: crate::ui::vfs_dialogs::ConnectAction,
    ) {
        use crate::ui::vfs_dialogs::ConnectOutcome;
        let Some((outcome, generation)) = self.session_mut(id).and_then(|s| {
            let generation = s.load_gen;
            Some((s.connect_server.as_mut()?.apply(action), generation))
        }) else {
            return;
        };
        match outcome {
            ConnectOutcome::Stay => {}
            ConnectOutcome::Cancel => {
                if let Some(s) = self.session_mut(id) {
                    s.connect_server = None;
                }
            }
            ConnectOutcome::Forget(uri) => {
                crate::vfs::forget_server_and_credentials(&uri);
                self.read_devices();
            }
            ConnectOutcome::Navigate(loc) => {
                if let Some(s) = self.session_mut(id) {
                    s.connect_server = None;
                }
                self.navigate_session(id, loc);
            }
            ConnectOutcome::Mount(uri) => {
                self.start_remote_mount(id, generation, uri, true);
            }
        }
    }
}
