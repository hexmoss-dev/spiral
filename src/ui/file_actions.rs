//! File activation, clipboard transfers, starring, deletion, and drops for [`SpiralApp`].

use super::SpiralApp;
use super::desktop;
use crate::dbus::connect::{self, ConnectDevice, SendFilesError};
use crate::entry::FileEntry;
use crate::location::Location;
use crate::ops::JobKind;
use crate::tr;
use crate::ui::state::DropChoice;
use crate::ui::state::Message;
use crate::ui::state::PaneState;
use crate::ui::state::Pasting;
use crate::ui::state::WindowDialog;
use crate::ui::state::WindowId;
use crate::ui::state::WindowKind;
use meridian_desktop::DesktopEntry;
use meridian_desktop::exec::path_of_uri;
use meridian_desktop::exec::uri_of_path;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

impl SpiralApp {
    /// Reads again the folders still read for the panes of `wid`, whose
    /// tabs moved: a read hands what it found to the place its pane had.
    pub(super) fn read_again_where_moved(&mut self, wid: WindowId) {
        let reading: Vec<(usize, usize)> = self.win(wid).map_or_else(Vec::new, |w| {
            (w.tabs.iter().enumerate())
                .flat_map(|(tab, t)| {
                    (t.panes.iter().enumerate())
                        .filter(|(_, pane)| pane.loading)
                        .map(move |(pane, _)| (tab, pane))
                })
                .collect()
        });
        for (tab, pane) in reading {
            self.load_pane(wid, tab, pane);
        }
    }

    /// Gives `path` the permissions `mode` off the UI thread, and updates
    /// Properties or shows a toast when complete.
    /// Copies, moves or links `sources` into `dest`, as a drop asked.
    pub(super) fn drop_as(
        &mut self,
        wid: WindowId,
        dest: PathBuf,
        sources: Vec<PathBuf>,
        choice: DropChoice,
    ) {
        let kind = match choice {
            DropChoice::Link => JobKind::Link {
                files: sources,
                dest,
            },
            DropChoice::Copy | DropChoice::Move => JobKind::Transfer {
                pairs: sources.into_iter().map(|s| (s, dest.clone())).collect(),
                is_move: choice == DropChoice::Move,
            },
        };
        self.start_job(wid, kind);
    }

    /// Reads the picture the preview over `wid` shows ahead of drawing it, which then
    /// shows the card if it has not shown yet; a preview with no picture shows at once.
    pub(super) fn activate_entry(&mut self, win_id: WindowId, pane_idx: usize, entry: FileEntry) {
        if let Some(target) = entry.target_location() {
            self.navigate_pane(win_id, pane_idx, target);
            return;
        }
        if entry.target_uri.is_some() {
            return;
        }
        if entry.is_dir {
            self.navigate_pane(win_id, pane_idx, Location::Path(entry.path));
            return;
        }
        if entry.is_launchable_program() {
            self.run_program(win_id, entry);
            return;
        }
        let sender = self.sender.clone();
        crate::launch::open_with_default_async(entry.path, entry.mime_type, move |err| {
            sender.send(Message::ShowToast(win_id, err));
        });
    }

    /// Runs `entry`, a program or a launcher; one not marked as a program yet is run
    /// once the user trusts it. A launcher is no exception: nothing downloaded, sent or
    /// unpacked comes marked, and a launcher among those runs whatever it names.
    pub(super) fn run_program(&mut self, win_id: WindowId, entry: FileEntry) {
        if !crate::disks::is_local_path(&entry.path) {
            self.toast(win_id, tr!("cannot-run-remote-program"), None);
            return;
        }
        if crate::prefs::manage_appimages()
            && entry.is_type2_appimage
            && !crate::appimage::is_in_applications_dir(&entry.path)
        {
            if let Some(w) = self.win_mut(win_id) {
                w.dialog = Some(WindowDialog::AppImageOpen {
                    path: entry.path,
                    name: entry.display_name,
                });
            }
            return;
        }
        if entry.is_executable {
            if crate::prefs::manage_appimages()
                && entry.is_type2_appimage
                && crate::appimage::is_in_applications_dir(&entry.path)
            {
                self.run_installed_appimage(win_id, entry.path);
            } else if let Err(e) = crate::launch::run_program(&entry.path) {
                self.toast(win_id, e.to_string(), None);
            }
        } else if let Some(w) = self.win_mut(win_id) {
            let runs = crate::launch::launcher_command(&entry.path);
            w.dialog = Some(WindowDialog::TrustExecutable {
                path: entry.path,
                name: entry.display_name,
                runs,
            });
        }
    }

    /// Opens each folder of the selection in a tab of its own, or a window.
    pub(super) fn open_selected_folders(&mut self, wid: WindowId, windows: bool) {
        let (is_desktop, targets): (bool, Vec<Location>) = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                let targets = w
                    .pane()
                    .selected_entries()
                    .iter()
                    .filter_map(|e| e.target_location())
                    .collect();
                (w.kind == WindowKind::Desktop, targets)
            })
            .unwrap_or_default();
        if is_desktop {
            for target in targets {
                desktop::open_in_files(&target);
            }
            return;
        }
        for target in targets {
            let location = Some(target);
            self.sender.send(if windows {
                Message::NewWindow(location)
            } else {
                Message::NewTab(wid, location)
            });
        }
    }

    pub(super) fn read_clipboard(&mut self, wid: WindowId, pasting: Pasting) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        if let Some(display) = &self.display {
            let sender = self.sender.clone();
            display.read_clipboard_files(move |files| {
                sender.send(Message::ClipboardFilesReady(wid, pasting, files));
            });
        }
    }

    pub(super) fn on_copy_or_cut_selected(&mut self, wid: WindowId, cut: bool) {
        let uris: Vec<String> = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                w.pane()
                    .selected_paths()
                    .iter()
                    .map(|p| uri_of_path(p))
                    .collect()
            })
            .unwrap_or_default();
        if !uris.is_empty() {
            if let Some(display) = &self.display {
                display.copy_files(uris.clone(), cut);
            }
            self.cut = Rc::new(if cut {
                uris.iter().cloned().collect()
            } else {
                HashSet::new()
            });
            let n = uris.len();
            let msg = if cut {
                tr!("cut-count-item", count = n)
            } else {
                tr!("copied-count-item", count = n)
            };
            self.toast(wid, msg, None);
        }
    }

    pub(super) fn on_clipboard_files_ready_some(
        &mut self,
        wid: WindowId,
        pasting: Pasting,
        clip: &meridian_toolkit::ClipboardFiles,
    ) {
        let Some(here) = self
            .win(wid)
            .and_then(|w| w.pane().location.as_path().map(Path::to_path_buf))
        else {
            return;
        };
        let files: Vec<PathBuf> = clip.uris.iter().filter_map(|u| path_of_uri(u)).collect();
        if files.is_empty() {
            return;
        }
        let kind = match pasting {
            Pasting::Links => JobKind::Link { files, dest: here },
            Pasting::Here | Pasting::Into(_) => {
                let dest = match pasting {
                    Pasting::Into(folder) => folder,
                    _ => here,
                };
                JobKind::Transfer {
                    pairs: files.into_iter().map(|f| (f, dest.clone())).collect(),
                    is_move: clip.cut,
                }
            }
        };
        self.start_job(wid, kind);
    }

    pub(super) fn on_clipboard_files_ready_none(&mut self, wid: WindowId, pasting: Pasting) {
        let here = self
            .win(wid)
            .and_then(|w| w.pane().location.as_path().map(Path::to_path_buf));
        let dest = match pasting {
            Pasting::Into(folder) => Some(folder),
            Pasting::Here => here,
            Pasting::Links => None,
        };
        if let (Some(dest), Some(display)) = (dest, &self.display)
            && display.has_clipboard_image()
        {
            let sender = self.sender.clone();
            display.read_clipboard_image(move |image| {
                sender.send(Message::ClipboardImageReady(wid, dest, image));
            });
        }
    }

    pub(super) fn on_clipboard_image_ready(
        &mut self,
        wid: WindowId,
        parent: PathBuf,
        image: Option<meridian_toolkit::ClipboardImage>,
    ) {
        match image {
            Some(image) => {
                let extension = crate::ops::walk::image_extension(&image.mime);
                self.start_job(
                    wid,
                    JobKind::SaveImage {
                        parent,
                        image: image.bytes.into(),
                        extension,
                    },
                );
            }
            None => self.toast(wid, tr!("could-not-paste-image"), None),
        }
    }

    pub(super) fn on_transfer_to_other_pane(&mut self, wid: WindowId, is_move: bool) {
        let Some((dest, sources)) = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            let tab = w.tab();
            if w.narrow || tab.panes.len() < 2 || w.pane().location == Location::Trash {
                return None;
            }
            let other = tab.panes.get(1 - tab.active_pane.min(1))?;
            let dest = other.location.as_path()?.to_path_buf();
            Some((dest, w.pane().selected_paths()))
        }) else {
            return;
        };
        let pairs: Vec<(PathBuf, PathBuf)> = sources
            .into_iter()
            .filter(|s| !is_move || (s != &dest && s.parent() != Some(dest.as_path())))
            .map(|s| (s, dest.clone()))
            .collect();
        if !pairs.is_empty() {
            self.start_job(wid, JobKind::Transfer { pairs, is_move });
        }
    }

    pub(super) fn on_open_item_location(&mut self, wid: WindowId, new_tab: bool) {
        let Some(file) = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            if w.pane().location == Location::Trash {
                return None;
            }
            match w.pane().selected_paths().as_slice() {
                [file] => Some(file.clone()),
                _ => None,
            }
        }) else {
            return;
        };
        let Some(folder) = file.parent().map(Path::to_path_buf) else {
            return;
        };
        if new_tab {
            self.new_tab_with_select(wid, Location::Path(folder), vec![file]);
        } else {
            let pane_idx = self.win(wid).map_or(0, |w| w.tab().active_pane);
            self.reveal_in_pane(wid, pane_idx, folder, vec![file]);
        }
    }

    pub(super) fn on_run_selected(&mut self, wid: WindowId) {
        let entry = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            match w.pane().selected_entries().as_slice() {
                [entry] => Some((*entry).clone()),
                _ => None,
            }
        });
        if let Some(entry) = entry {
            self.run_program(wid, entry);
        }
    }

    fn reload_favorites_panes(&mut self) {
        let mut to_reload = Vec::new();
        for win in &self.windows {
            for (ti, tab) in win.tabs.iter().enumerate() {
                for (pi, pane) in tab.panes.iter().enumerate() {
                    if pane.location == Location::Favorites && !pane.stopped {
                        to_reload.push((win.id, ti, pi));
                    }
                }
            }
        }
        for (wid, ti, pi) in to_reload {
            self.load_pane(wid, ti, pi);
        }
    }

    pub(super) fn on_set_starred(&mut self, wid: WindowId, paths: &[PathBuf], starred: bool) {
        for path in paths {
            crate::starred::set_starred(path, starred);
        }
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        for w in &mut self.windows {
            for tab in &mut w.tabs {
                for pane in &mut tab.panes {
                    mark_starred(pane, |p| paths.iter().any(|x| x == p), starred);
                }
            }
        }
        self.reload_favorites_panes();
    }

    pub(super) fn on_open_new_folder_with_selection(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let names: Vec<String> = w
                .pane()
                .selected_entries()
                .iter()
                .map(|e| e.name.clone())
                .collect();
            let files = w.pane().selected_paths();
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf)
                && files.len() > 1
            {
                w.dialog = Some(WindowDialog::NewFolder {
                    dir,
                    name: crate::naming::common_name(&names),
                    files,
                });
            }
        }
    }

    pub(super) fn trash_or_confirm_delete(&mut self, wid: WindowId, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        if files.iter().all(|path| crate::disks::is_managed_path(path)) {
            if let Some(w) = self.win_mut(wid) {
                w.dialog = Some(WindowDialog::ConfirmDelete { paths: files });
            }
            return;
        }
        self.start_job(wid, JobKind::Trash { files });
    }

    pub(super) fn on_trash_selected(&mut self, wid: WindowId) {
        let (in_trash, paths) = self.win_mut(wid).map_or((false, Vec::new()), |w| {
            w.context_menu = None;
            let pane = w.pane();
            if matches!(
                pane.location,
                Location::Computer | Location::Network | Location::RemoteHost(_)
            ) {
                return (false, Vec::new());
            }
            (pane.location == Location::Trash, pane.selected_paths())
        });
        if paths.is_empty() {
            return;
        }
        if in_trash {
            if let Some(w) = self.win_mut(wid) {
                w.dialog = Some(WindowDialog::ConfirmDelete { paths });
            }
            return;
        }
        self.trash_or_confirm_delete(wid, paths);
    }

    pub(super) fn on_restore_selected(&mut self, wid: WindowId) {
        let entries: Vec<FileEntry> = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                w.pane().selected_entries().into_iter().cloned().collect()
            })
            .unwrap_or_default();
        let pairs: Vec<(PathBuf, PathBuf)> = entries
            .into_iter()
            .filter_map(|e| Some((e.path, e.trash_original?)))
            .collect();
        if !pairs.is_empty() {
            self.start_job(wid, JobKind::Restore { pairs });
        }
    }

    pub(super) fn on_ask_delete_selected(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let pane = w.pane();
            if matches!(
                pane.location,
                Location::Computer | Location::Network | Location::RemoteHost(_)
            ) {
                return;
            }
            let paths = pane.selected_paths();
            if !paths.is_empty() {
                w.dialog = Some(WindowDialog::ConfirmDelete { paths });
            }
        }
    }

    pub(super) fn on_confirm_delete(&mut self, wid: WindowId) {
        let paths = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::ConfirmDelete { paths }) = w.dialog.take() {
                Some(paths)
            } else {
                None
            }
        });
        if let Some(paths) = paths {
            self.start_job(wid, JobKind::Delete { files: paths });
        }
    }

    pub(super) fn on_confirm_empty_trash(&mut self, wid: WindowId) {
        self.start_empty_trash(wid, None);
    }

    pub(super) fn start_empty_trash(&mut self, wid: WindowId, folders: Option<Vec<PathBuf>>) {
        if let Some(w) = self.win_mut(wid) {
            w.dialog = None;
        }
        self.start_job(wid, JobKind::EmptyTrash { folders });
    }

    pub(super) fn on_create_link(&mut self, wid: WindowId) {
        let Some((dir, paths)) = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            Some((
                w.pane().location.as_path()?.to_path_buf(),
                w.pane().selected_paths(),
            ))
        }) else {
            return;
        };
        if !paths.is_empty() {
            self.start_job(
                wid,
                JobKind::Link {
                    files: paths,
                    dest: dir,
                },
            );
        }
    }

    pub(super) fn on_open_terminal(&mut self, wid: WindowId, dir: Option<PathBuf>) {
        let target = dir.or_else(|| {
            self.win(wid)
                .and_then(|w| w.pane().location.as_path().map(Path::to_path_buf))
        });
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        if let Some(dir) = target
            && let Err(e) = crate::terminal::open_in(&dir)
        {
            self.toast(wid, e.to_string(), None);
        }
    }

    pub(super) fn on_toggle_star(&mut self, wid: WindowId, path: &Path) {
        let now_starred = crate::starred::toggle(path);
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        for w in &mut self.windows {
            for tab in &mut w.tabs {
                for pane in &mut tab.panes {
                    mark_starred(pane, |p| p == path, now_starred);
                }
            }
        }
        self.reload_favorites_panes();
    }

    pub(super) fn on_pick_icon(&mut self, wid: WindowId, folder: PathBuf) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            match blocking::unblock(crate::custom_icon::pick).await {
                Ok(Some(picture)) => {
                    sender.send(Message::SetIcon(wid, folder, Some(picture)));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(
                        "no file chooser to pick an icon for {}: {error}",
                        folder.display()
                    );
                    sender.send(Message::IconSet(wid, folder, false));
                }
            }
        })
        .detach();
    }

    pub(super) fn on_set_icon(&mut self, wid: WindowId, folder: PathBuf, picture: Option<PathBuf>) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let (folder, set) = blocking::unblock(move || {
                let set = crate::custom_icon::set(&folder, picture.as_deref());
                if let Err(error) = &set {
                    tracing::warn!("could not set the icon of {}: {error}", folder.display());
                }
                (folder, set.is_ok())
            })
            .await;
            sender.send(Message::IconSet(wid, folder, set));
        })
        .detach();
    }

    pub(super) fn on_icon_set(&mut self, wid: WindowId, folder: PathBuf, set: bool) {
        if set {
            let picture = crate::custom_icon::of(&folder);
            for w in &mut self.windows {
                if let Some(WindowDialog::Properties { entry, .. }) = &mut w.dialog
                    && entry.path == folder
                {
                    entry.thumbnail.clone_from(&picture);
                }
            }
            self.reload_panes_in(&[folder]);
        } else {
            self.toast(wid, tr!("could-not-change-icon"), None);
        }
    }

    pub(super) fn on_extract_selected(&mut self, wid: WindowId) {
        let Some((dest, paths)) = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            Some((
                w.pane().location.as_path()?.to_path_buf(),
                w.pane().selected_paths(),
            ))
        }) else {
            return;
        };
        if !paths.is_empty() {
            self.start_job(
                wid,
                JobKind::Extract {
                    archives: paths,
                    dest,
                },
            );
        }
    }

    pub(super) fn on_run_drop_in(
        &mut self,
        wid: WindowId,
        entry: DesktopEntry,
        paths: Vec<PathBuf>,
    ) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        let sender = self.sender.clone();
        crate::launch::open_with_entry(entry, paths, move |err| {
            sender.send(Message::ShowToast(wid, err));
        });
    }

    pub(super) fn on_create_from_template(&mut self, wid: WindowId, template: PathBuf) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf) {
                let name = template
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                w.dialog = Some(WindowDialog::NewFile {
                    dir,
                    name,
                    template: Some(template),
                });
            }
        }
    }

    pub(super) fn on_drop_as(
        &mut self,
        wid: WindowId,
        dest: PathBuf,
        sources: Vec<PathBuf>,
        choice: DropChoice,
    ) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        self.drop_as(wid, dest, sources, choice);
    }

    pub(super) fn on_connect_devices_changed(&mut self, devices: Vec<ConnectDevice>) -> bool {
        if *self.connect_devices == devices {
            return false;
        }
        self.connect_devices = Rc::new(devices);
        self.windows.iter().any(|w| {
            matches!(
                w.context_menu,
                Some(crate::ui::state::ContextMenu::Item { .. })
            )
        })
    }

    pub(super) fn on_send_to_device(
        &mut self,
        wid: WindowId,
        device_id: String,
        device_name: String,
        paths: &[PathBuf],
    ) {
        self.close_menu(wid);
        let checker = crate::disks::LocalPathChecker::new();
        let local_paths = connect::filter_local_paths(paths.iter().map(PathBuf::as_path), |path| {
            checker.is_local(path)
        });
        if local_paths.is_empty() {
            self.toast(
                wid,
                SendFilesError::NoLocalPaths.toast_message(&device_name),
                None,
            );
            return;
        }
        let Some(client) = self.connect.clone() else {
            self.toast(
                wid,
                SendFilesError::Unavailable.toast_message(&device_name),
                None,
            );
            return;
        };
        let sender = self.sender.clone();
        let request = client.send_files(device_id, local_paths);
        meridian_loop::Task::start(async move {
            let result = request.await;
            sender.send(Message::ConnectSendFinished {
                win: wid,
                device_name,
                result,
            });
        })
        .detach();
    }

    pub(super) fn on_connect_send_finished(
        &mut self,
        wid: WindowId,
        device_name: &str,
        result: Result<String, SendFilesError>,
    ) {
        match result {
            Ok(transfer_id) => {
                tracing::debug!("started connectivity transfer {transfer_id} to {device_name}");
            }
            Err(error) => {
                tracing::warn!("connectivity send to {device_name} failed: {error}");
                self.toast(wid, error.toast_message(device_name), None);
            }
        }
    }
}

fn mark_starred(pane: &mut PaneState, matches: impl Fn(&Path) -> bool, starred: bool) {
    let apply = |rc: &mut Rc<Vec<FileEntry>>| {
        if rc.iter().any(|e| matches(&e.path)) {
            for e in Rc::make_mut(rc) {
                if matches(&e.path) {
                    e.is_starred = starred;
                }
            }
        }
    };
    apply(&mut pane.entries);
    apply(&mut pane.tree_rows);
    if let Some(results) = &mut pane.search_results {
        apply(results);
    }
    for e in pane.expanded_children.values_mut().flatten() {
        if matches(&e.path) {
            e.is_starred = starred;
        }
    }
}
