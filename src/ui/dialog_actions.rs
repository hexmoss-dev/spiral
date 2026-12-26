//! Modal dialog open, input, and confirmation handlers for [`SpiralApp`].

use std::path::{Path, PathBuf};

use meridian_desktop::DesktopEntry;
use meridian_toolkit::{Modifiers, Secret, Sender};

use crate::disks;
use crate::entry::{self, FileEntry};
use crate::enums::SortKey;
use crate::format;
use crate::launch;
use crate::location::Location;
use crate::ops::JobKind;
use crate::tr;
use crate::ui::SpiralApp;
use crate::ui::dialogs;
use crate::ui::state::{Choosing, Message, WindowDialog, WindowId};

impl SpiralApp {
    pub(super) fn on_open_new_folder(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf) {
                w.dialog = Some(WindowDialog::NewFolder {
                    dir,
                    name: String::new(),
                    files: Vec::new(),
                });
            }
        }
    }

    pub(super) fn on_new_folder_input(&mut self, wid: WindowId, name: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::NewFolder { name: slot, .. }) = &mut w.dialog
        {
            *slot = name;
        }
    }

    pub(super) fn on_confirm_new_folder(&mut self, wid: WindowId) {
        let data = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::NewFolder { dir, name, files }) = w.dialog.take() {
                Some((dir, name, files))
            } else {
                None
            }
        });
        if let Some((parent, name, files)) = data {
            let name = name.trim().to_owned();
            let kind = if files.is_empty() {
                JobKind::CreateFolder { parent, name }
            } else {
                JobKind::NewFolderWith {
                    parent,
                    name,
                    files,
                }
            };
            self.start_job(wid, kind);
        }
    }

    pub(super) fn on_open_new_file(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf) {
                w.dialog = Some(WindowDialog::NewFile {
                    dir,
                    name: tr!("untitled-document"),
                    template: None,
                });
            }
        }
    }

    pub(super) fn on_new_file_input(&mut self, wid: WindowId, name: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::NewFile { name: slot, .. }) = &mut w.dialog
        {
            *slot = name;
        }
    }

    pub(super) fn on_confirm_new_file(&mut self, wid: WindowId) {
        let data = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::NewFile {
                dir,
                name,
                template,
            }) = w.dialog.take()
            {
                Some((dir, name, template))
            } else {
                None
            }
        });
        if let Some((dir, name, template)) = data {
            let name = name.trim().to_owned();
            self.start_job(
                wid,
                JobKind::CreateFile {
                    parent: dir,
                    name,
                    template,
                },
            );
        }
    }

    pub(super) fn on_open_rename(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            if matches!(
                w.pane().location,
                Location::Trash | Location::Computer | Location::Network | Location::RemoteHost(_)
            ) {
                return;
            }
            let selected: Vec<FileEntry> =
                w.pane().selected_entries().into_iter().cloned().collect();
            match selected.len() {
                0 => {}
                1 => {
                    let entry = selected[0].clone();
                    let name = entry.name.clone();
                    w.dialog = Some(WindowDialog::Rename { entry, name });
                }
                _ => {
                    w.dialog = Some(WindowDialog::BatchRename {
                        entries: selected,
                        mode: 0,
                        find: String::new(),
                        replace: String::new(),
                        add_text: String::new(),
                        at_end: true,
                        prefix: String::new(),
                        start: 1,
                        pad: 3,
                    });
                }
            }
        }
    }

    pub(super) fn on_rename_input(&mut self, wid: WindowId, name: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Rename { name: slot, .. }) = &mut w.dialog
        {
            *slot = name;
        }
    }

    pub(super) fn on_confirm_rename(&mut self, wid: WindowId) {
        let data = self.win_mut(wid).and_then(|w| {
            if let Some(WindowDialog::Rename { entry, name }) = w.dialog.take() {
                Some((entry, name))
            } else {
                None
            }
        });
        if let Some((entry, name)) = data
            && name.trim() != entry.name
        {
            let renames = vec![(entry.path, name.trim().to_owned())];
            self.start_job(wid, JobKind::Rename { renames });
        }
    }

    pub(super) fn on_batch_rename_mode(&mut self, wid: WindowId, m: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { mode, .. }) = &mut w.dialog
        {
            *mode = m;
        }
    }

    pub(super) fn on_batch_rename_find(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { find, .. }) = &mut w.dialog
        {
            *find = s;
        }
    }

    pub(super) fn on_batch_rename_replace(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { replace, .. }) = &mut w.dialog
        {
            *replace = s;
        }
    }

    pub(super) fn on_batch_rename_add(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { add_text, .. }) = &mut w.dialog
        {
            *add_text = s;
        }
    }

    pub(super) fn on_batch_rename_at_end(&mut self, wid: WindowId, v: bool) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { at_end, .. }) = &mut w.dialog
        {
            *at_end = v;
        }
    }

    pub(super) fn on_batch_rename_prefix(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { prefix, .. }) = &mut w.dialog
        {
            *prefix = s;
        }
    }

    pub(super) fn on_batch_rename_start(&mut self, wid: WindowId, v: f64) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { start, .. }) = &mut w.dialog
        {
            *start = v.max(0.0) as u32;
        }
    }

    pub(super) fn on_batch_rename_pad(&mut self, wid: WindowId, v: f64) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::BatchRename { pad, .. }) = &mut w.dialog
        {
            *pad = v.clamp(1.0, 6.0) as usize;
        }
    }

    pub(super) fn on_confirm_batch_rename(&mut self, wid: WindowId) {
        let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
        if let Some(WindowDialog::BatchRename {
            entries,
            mode,
            find,
            replace,
            add_text,
            at_end,
            prefix,
            start,
            pad,
        }) = dlg
        {
            let pairs = dialogs::file_forms::compute_batch_renames(
                &entries, mode, &find, &replace, &add_text, at_end, &prefix, start, pad,
            );
            if dialogs::file_forms::validate_batch_renames(&entries, &pairs).is_some() {
                return;
            }
            let renames: Vec<(PathBuf, String)> = entries
                .into_iter()
                .zip(pairs)
                .filter(|(entry, (_, new_name))| *new_name != entry.name)
                .map(|(entry, (_, new_name))| (entry.path, new_name))
                .collect();
            if !renames.is_empty() {
                self.start_job(wid, JobKind::Rename { renames });
            }
        }
    }

    pub(super) fn on_open_compress(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            let sources = w.pane().selected_paths();
            if let Some(dir) = w.pane().location.as_path().map(Path::to_path_buf)
                && !sources.is_empty()
            {
                let default_name = if sources.len() == 1 {
                    sources[0]
                        .file_stem()
                        .map_or_else(|| tr!("archive"), |s| s.to_string_lossy().into_owned())
                } else {
                    tr!("archive")
                };
                w.dialog = Some(WindowDialog::Compress {
                    sources,
                    dir,
                    name: default_name,
                    format_idx: 0,
                });
            }
        }
    }

    pub(super) fn on_compress_name(&mut self, wid: WindowId, name: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Compress { name: slot, .. }) = &mut w.dialog
        {
            *slot = name;
        }
    }

    pub(super) fn on_compress_format(&mut self, wid: WindowId, idx: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Compress { format_idx, .. }) = &mut w.dialog
        {
            *format_idx = idx;
        }
    }

    pub(super) fn on_confirm_compress(&mut self, wid: WindowId) {
        let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
        if let Some(WindowDialog::Compress {
            sources,
            dir,
            name,
            format_idx,
        }) = dlg
        {
            let formats = crate::ops::archive::creatable_formats();
            if let Some(fmt) = formats.get(format_idx).or_else(|| formats.first()) {
                if matches!(
                    dialogs::file_forms::validate_archive_name(&dir, &name, fmt.extension),
                    crate::naming::Verdict::Error(_)
                ) {
                    return;
                }
                let file_name = format!("{}{}", name.trim(), fmt.extension);
                self.start_job(
                    wid,
                    JobKind::Compress {
                        files: sources,
                        dest: dir,
                        file_name,
                        password: None,
                    },
                );
            }
        }
    }

    fn spawn_folder_chooser_load(&mut self, wid: WindowId, dir: PathBuf) -> u64 {
        self.folder_chooser_gen += 1;
        let generation = self.folder_chooser_gen;
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let read_dir = dir.clone();
            let listing = blocking::unblock(move || {
                crate::folder::load(&Location::Path(read_dir), false, SortKey::Name, false)
            })
            .await;
            sender.send(Message::FolderChooserLoaded {
                win: wid,
                generation,
                dir,
                entries: listing.entries,
                error: listing.error,
            });
        })
        .detach();
        generation
    }

    pub(super) fn on_open_folder_chooser(&mut self, wid: WindowId, purpose: Choosing) {
        let opened = self.win_mut(wid).and_then(|w| {
            w.context_menu = None;
            let sources = w.pane().selected_paths();
            if sources.is_empty() {
                return None;
            }
            let current = w
                .pane()
                .location
                .as_path()
                .map_or_else(meridian_dirs::home, Path::to_path_buf);
            Some((sources, current))
        });
        let Some((sources, current)) = opened else {
            return;
        };
        let generation = self.spawn_folder_chooser_load(wid, current.clone());
        if let Some(w) = self.win_mut(wid) {
            w.dialog = Some(WindowDialog::FolderChooser {
                purpose,
                sources,
                current,
                entries: Vec::new(),
                error: None,
                selected: None,
                loading: true,
                generation,
            });
        }
    }

    pub(super) fn on_folder_chooser_open(&mut self, wid: WindowId, dir: PathBuf) {
        let is_open = self
            .win(wid)
            .is_some_and(|w| matches!(w.dialog, Some(WindowDialog::FolderChooser { .. })));
        if !is_open {
            return;
        }
        let generation = self.spawn_folder_chooser_load(wid, dir.clone());
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::FolderChooser {
                current,
                entries,
                error,
                selected,
                loading,
                generation: slot_gen,
                ..
            }) = &mut w.dialog
        {
            *current = dir;
            entries.clear();
            *error = None;
            *selected = None;
            *loading = true;
            *slot_gen = generation;
        }
    }

    pub(super) fn on_folder_chooser_loaded(
        &mut self,
        wid: WindowId,
        generation: u64,
        dir: &Path,
        loaded_entries: Vec<FileEntry>,
        loaded_error: Option<String>,
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::FolderChooser {
                current,
                entries,
                error,
                loading,
                generation: slot_gen,
                ..
            }) = &mut w.dialog
            && *slot_gen == generation
            && *current == dir
        {
            *entries = loaded_entries;
            *error = loaded_error;
            *loading = false;
        }
    }

    pub(super) fn on_folder_chooser_select(&mut self, wid: WindowId, idx: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::FolderChooser { selected, .. }) = &mut w.dialog
        {
            *selected = Some(idx);
        }
    }

    pub(super) fn on_confirm_folder_chooser(&mut self, wid: WindowId) {
        let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
        if let Some(WindowDialog::FolderChooser {
            purpose,
            sources,
            current,
            entries,
            selected,
            ..
        }) = dlg
        {
            let destination = selected
                .and_then(|i| entries.get(i))
                .filter(|e| e.is_dir)
                .map_or(current, |e| e.path.clone());
            let kind = match purpose {
                Choosing::ExtractTo => JobKind::Extract {
                    archives: sources,
                    dest: destination,
                },
                Choosing::CopyTo | Choosing::MoveTo => JobKind::Transfer {
                    pairs: sources
                        .into_iter()
                        .map(|s| (s, destination.clone()))
                        .collect(),
                    is_move: purpose == Choosing::MoveTo,
                },
            };
            self.start_job(wid, kind);
        }
    }

    pub(super) fn on_open_with_dialog(&mut self, wid: WindowId, paths: Vec<PathBuf>, mime: String) {
        let (mut apps, assoc) = launch::load_apps();
        apps.retain(meridian_desktop::DesktopEntry::shows);
        apps.sort_by_key(|a| a.name().to_lowercase());
        let db = entry::mime_db();
        let fitting: Vec<String> = assoc
            .all_for(&mime, &apps, &db)
            .into_iter()
            .map(|app| app.id().to_owned())
            .collect();
        let default = assoc
            .default_for(&mime, &apps, &db)
            .map(|app| app.id().to_owned());
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::OpenWith {
                paths,
                mime,
                search: String::new(),
                apps,
                show_all: fitting.is_empty(),
                fitting,
                picked: default.clone(),
                default,
                set_default: false,
            });
        }
    }

    pub(super) fn on_open_with_search(&mut self, wid: WindowId, s: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::OpenWith { search, .. }) = &mut w.dialog
        {
            *search = s;
        }
    }

    pub(super) fn on_open_with_toggle_default(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::OpenWith { set_default, .. }) = &mut w.dialog
        {
            *set_default = !*set_default;
        }
    }

    pub(super) fn on_open_with_toggle_all(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::OpenWith { show_all, .. }) = &mut w.dialog
        {
            *show_all = !*show_all;
        }
    }

    pub(super) fn on_open_with_choose(&mut self, wid: WindowId, id: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::OpenWith { picked, .. }) = &mut w.dialog
        {
            *picked = Some(id);
        }
    }

    pub(super) fn on_open_with_pick(&mut self, wid: WindowId, app: DesktopEntry) {
        let (paths, mime_to_set) = self
            .win_mut(wid)
            .map(|w| {
                w.context_menu = None;
                match w.dialog.take() {
                    Some(WindowDialog::OpenWith {
                        paths,
                        mime,
                        set_default,
                        ..
                    }) => (paths, set_default.then_some(mime)),
                    _ => (w.pane().selected_paths(), None),
                }
            })
            .unwrap_or_default();
        if let Some(mime) = mime_to_set {
            let app_id = app.id().to_owned();
            report_default_app_save(self.sender.clone(), wid, move || {
                meridian_desktop::defaults::set_default(&[mime.as_str()], &app_id)
            });
        }
        if !paths.is_empty() {
            let sender = self.sender.clone();
            launch::open_with_entry(app, paths, move |err| {
                sender.send(Message::ShowToast(wid, err));
            });
        }
    }

    pub(super) fn on_confirm_trust_executable(&mut self, wid: WindowId, path: &Path) {
        if let Some(w) = self.win_mut(wid) {
            w.dialog = None;
        }
        if !crate::disks::is_local_path(path) {
            return;
        }
        if let Err(e) = launch::mark_executable(path) {
            self.toast(wid, e.to_string(), None);
        } else {
            if crate::prefs::manage_appimages() && crate::appimage::is_in_applications_dir(path) {
                Self::sync_appimages_async();
            }
            if let Err(e) = launch::run_program(path) {
                self.toast(wid, e.to_string(), None);
            }
        }
    }

    pub(super) fn on_unlock_passphrase(&mut self, wid: WindowId, secret: Secret) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::UnlockDevice { passphrase, .. }) = &mut w.dialog
        {
            *passphrase = secret;
        }
    }

    pub(super) fn on_confirm_unlock(&mut self, wid: WindowId) {
        let dlg = self.win_mut(wid).and_then(|w| w.dialog.take());
        if let Some(WindowDialog::UnlockDevice {
            object_path,
            passphrase,
            ..
        }) = dlg
        {
            if self.busy_devices.contains_key(&object_path) {
                return;
            }
            self.set_device_busy(object_path.clone(), disks::DeviceOp::Unlocking);
            let sender = self.sender.clone();
            meridian_loop::Task::start(async move {
                let res = disks::unlock_and_mount_device(&object_path, passphrase.as_str()).await;
                sender.send(Message::DeviceMounted(wid, object_path, res));
            })
            .detach();
        }
    }

    pub(super) fn on_open_visible_columns(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::VisibleColumns);
        }
    }

    pub(super) fn on_toggle_column(key: &'static str) {
        let order: Vec<&str> = format::optional_columns()
            .iter()
            .map(|(key, _)| *key)
            .chain(["star"])
            .collect();
        crate::prefs::change_views(|v| {
            match v.visible_columns.iter().position(|shown| shown == key) {
                Some(at) => {
                    v.visible_columns.remove(at);
                }
                None => v.visible_columns.push(key.to_owned()),
            }
            v.visible_columns
                .sort_by_key(|shown| order.iter().position(|key| key == shown));
        });
    }

    pub(super) fn on_open_captions(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::Captions);
        }
    }

    pub(super) fn on_set_caption(line: usize, key: &'static str) {
        crate::prefs::change_views(|v| {
            v.captions.resize(3, "none".to_owned());
            if let Some(caption) = v.captions.get_mut(line) {
                key.clone_into(caption);
            }
        });
    }

    pub(super) fn on_open_select_pattern(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::SelectPattern {
                pattern: String::new(),
            });
        }
    }

    pub(super) fn on_select_pattern_input(&mut self, wid: WindowId, p: String) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::SelectPattern { pattern }) = &mut w.dialog
        {
            *pattern = p;
        }
    }

    pub(super) fn on_confirm_select_pattern(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::SelectPattern { pattern }) = w.dialog.take()
        {
            let pane = w.pane_mut();
            pane.clear_selection();
            let entries = pane.visible_entries();
            let matched: Vec<usize> = entries
                .iter()
                .enumerate()
                .filter(|(_, e)| crate::glob::matches(&pattern, &e.display_name))
                .map(|(i, _)| i)
                .collect();
            let first = matched
                .first()
                .and_then(|&i| entries.get(i))
                .map(|e| e.path.clone());
            let ctrl = Modifiers {
                control: true,
                ..Modifiers::default()
            };
            let selection = pane.selection_mut();
            for idx in matched {
                selection.press(idx, ctrl);
            }
            if let Some(path) = first {
                pane.cursor = Some(path);
                pane.stepped += 1;
            }
        }
        self.refresh_details_metadata(wid);
    }

    pub(super) fn on_dismiss_dialog(&mut self, wid: WindowId) {
        self.cancel_active_vfs_prompt(wid);
        if let Some(w) = self.win_mut(wid) {
            w.dialog = None;
        }
        if let Some(desktop) = &mut self.desktop
            && desktop.win == wid
        {
            desktop.preview_size = None;
        }
    }
}

pub(super) fn report_default_app_save<F>(sender: Sender<Message>, wid: WindowId, save: F)
where
    F: FnOnce() -> std::io::Result<()> + Send + 'static,
{
    meridian_loop::Task::start(async move {
        if let Ok(Err(err)) = meridian_loop::off_thread(save).await {
            sender.send(Message::ShowToast(wid, err.to_string()));
        }
    })
    .detach();
}
