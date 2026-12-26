//! File properties dialogs and permission updates for [`SpiralApp`].

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::entry::{self, FileEntry};
use crate::format;
use crate::launch;
use crate::location::Location;
use crate::ops::JobKind;
use crate::tr;
use crate::ui::SpiralApp;
use crate::ui::desktop;
use crate::ui::state::{DiskPage, Message, WindowDialog, WindowId, WindowKind};

impl SpiralApp {
    fn set_mode(&mut self, wid: WindowId, path: &Path, mode: u32) {
        let path = path.to_path_buf();
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            use std::os::unix::fs::PermissionsExt;
            let res = blocking::unblock(move || {
                let ok = match fs::set_permissions(&path, fs::Permissions::from_mode(mode)) {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::warn!(
                            "could not set the mode of {} to {mode:o}: {err}",
                            path.display()
                        );
                        false
                    }
                };
                (path, ok)
            })
            .await;
            sender.send(Message::ModeApplied(wid, res.0, mode, res.1));
        })
        .detach();
    }

    pub(super) fn on_mode_applied(&mut self, wid: WindowId, path: &Path, mode: u32, ok: bool) {
        if !ok {
            self.toast(wid, tr!("could-not-change-the-permissions"), None);
            return;
        }
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties {
                entry, mode: shown, ..
            }) = &mut w.dialog
            && entry.path == path
        {
            *shown = mode;
        }
        if crate::prefs::manage_appimages() && crate::appimage::is_in_applications_dir(path) {
            Self::sync_appimages_async();
        }
    }

    pub(super) fn on_folder_mode_refreshed(&mut self, folder: &Path, new_mode: u32) {
        for w in &mut self.windows {
            if let Some(WindowDialog::Properties { entry, mode, .. }) = &mut w.dialog
                && entry.path == folder
            {
                *mode = new_mode;
            }
        }
    }

    pub(super) fn open_multi_properties(&mut self, wid: WindowId, selected: Vec<FileEntry>) {
        self.props_generation += 1;
        let summary_gen = self.props_generation;
        let paths: Vec<(PathBuf, bool, u64)> = selected
            .iter()
            .map(|e| (e.path.clone(), e.is_dir, e.size))
            .collect();
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::MultiProperties {
                entries: selected,
                summary: None,
                summary_gen,
            });
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let (bytes, count) = blocking::unblock(move || {
                let mut total_bytes = 0u64;
                let mut total_items = 0usize;
                for (path, is_dir, size) in paths {
                    if is_dir {
                        let (b, c) = dir_size(&path);
                        total_bytes = total_bytes.saturating_add(b);
                        total_items = total_items.saturating_add(c);
                    } else {
                        total_bytes = total_bytes.saturating_add(size);
                        total_items = total_items.saturating_add(1);
                    }
                }
                (total_bytes, total_items)
            })
            .await;
            sender.send(Message::PropertiesSummaryReady(
                wid,
                summary_gen,
                bytes,
                count,
            ));
        })
        .detach();
    }

    fn spawn_single_properties_tasks(&self, wid: WindowId, summary_gen: u64, entry: FileEntry) {
        let sender = self.sender.clone();
        let path = entry.path.clone();
        if entry.is_dir {
            let (sizing, disk_sender) = (path.clone(), sender.clone());
            meridian_loop::Task::start(async move {
                let (bytes, count) = blocking::unblock(move || dir_size(&sizing)).await;
                sender.send(Message::PropertiesSummaryReady(
                    wid,
                    summary_gen,
                    bytes,
                    count,
                ));
            })
            .detach();
            meridian_loop::Task::start(async move {
                let on = path.clone();
                let facts = blocking::unblock(move || crate::disks::disk_facts(&on)).await;
                disk_sender.send(Message::PropertiesDiskReady(wid, path, facts));
            })
            .detach();
        } else {
            meridian_loop::Task::start(async move {
                let facts = crate::metadata::read(&entry).await;
                sender.send(Message::DetailsFactsReady {
                    win: wid,
                    path,
                    facts,
                });
            })
            .detach();
        }
    }

    pub(super) fn open_properties(&mut self, wid: WindowId, explicit: Option<Box<FileEntry>>) {
        if explicit.is_none()
            && let Some(selected) = self.win(wid).map(|w| {
                w.pane()
                    .selected_entries()
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            && selected.len() > 1
        {
            self.open_multi_properties(wid, selected);
            return;
        }
        let entry = explicit.map(|e| *e).or_else(|| {
            self.win(wid)?
                .pane()
                .selected_entries()
                .first()
                .copied()
                .cloned()
        });
        let Some(entry) = entry else {
            if let Some(path) = self
                .win(wid)
                .and_then(|w| w.pane().location.as_path().map(Path::to_path_buf))
            {
                self.open_properties_for_path(wid, path);
            }
            return;
        };
        self.open_single_properties(wid, entry);
    }

    pub(super) fn open_properties_for_path(&mut self, wid: WindowId, path: PathBuf) {
        self.props_open_gen += 1;
        let gen_id = self.props_open_gen;
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
        }
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            let entry = blocking::unblock(move || entry::inspect_path(&path, false)).await;
            sender.send(Message::PropertiesTargetLoaded(
                wid,
                gen_id,
                entry.map(Box::new),
            ));
        })
        .detach();
    }

    pub(super) fn open_single_properties(&mut self, wid: WindowId, mut entry: FileEntry) {
        self.thumbnails.attach_to(&mut entry);
        self.props_generation += 1;
        let summary_gen = self.props_generation;
        if let Some(w) = self.win_mut(wid) {
            w.context_menu = None;
            w.dialog = Some(WindowDialog::Properties {
                mode: entry.mode,
                entry: entry.clone(),
                page: 0,
                facts: None,
                dir_summary: None,
                enclosed: None,
                disk: entry.is_dir.then_some(DiskPage::Reading),
                summary_gen,
            });
        }
        self.spawn_single_properties_tasks(wid, summary_gen, entry);
    }

    pub(super) fn on_set_properties_page(&mut self, wid: WindowId, page: usize) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties { page: slot, .. }) = &mut w.dialog
        {
            *slot = page;
        }
    }

    pub(super) fn on_properties_disk_ready(
        &mut self,
        wid: WindowId,
        path: &Path,
        facts: Option<crate::disks::DiskFacts>,
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties { entry, disk, .. }) = &mut w.dialog
            && entry.path == path
        {
            *disk = Some(facts.map_or(DiskPage::Unknown, |facts| DiskPage::Read(Arc::new(facts))));
        }
    }

    pub(super) fn on_open_in_disks(device: &str) {
        let tool = crate::disks::DISK_TOOL;
        if let Some(program) = launch::find_program_in_path(tool)
            && let Err(e) = std::process::Command::new(program)
                .args(["--block-device", device])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        {
            tracing::warn!("cannot start {tool} for {device}: {e}");
        }
    }

    pub(super) fn on_properties_summary_ready(
        &mut self,
        wid: WindowId,
        generation: u64,
        bytes: u64,
        count: usize,
    ) {
        if let Some(w) = self.win_mut(wid) {
            match &mut w.dialog {
                Some(WindowDialog::Properties {
                    dir_summary,
                    summary_gen,
                    ..
                }) if *summary_gen == generation => {
                    *dir_summary = Some((bytes, count));
                }
                Some(WindowDialog::MultiProperties {
                    summary,
                    summary_gen,
                    ..
                }) if *summary_gen == generation => {
                    *summary = Some((bytes, count));
                }
                _ => {}
            }
        }
    }

    pub(super) fn on_reveal_from_properties(
        &mut self,
        wid: WindowId,
        dir: PathBuf,
        select: Option<PathBuf>,
    ) {
        let (is_desktop, pane_idx) = self.win(wid).map_or((false, 0), |w| {
            (w.kind == WindowKind::Desktop, w.tab().active_pane)
        });
        if let Some(w) = self.win_mut(wid) {
            w.dialog = None;
        }
        if is_desktop {
            desktop::open_in_files(&Location::Path(dir));
        } else if let Some(target) = select {
            self.handle(Message::NavigateChoosing(
                wid,
                pane_idx,
                Location::Path(dir),
                target,
            ));
        } else {
            self.navigate_pane(wid, pane_idx, Location::Path(dir));
        }
    }

    pub(super) fn on_toggle_executable_bit(&mut self, wid: WindowId, path: PathBuf) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            use std::os::unix::fs::PermissionsExt;
            let outcome = blocking::unblock(move || {
                let meta = fs::metadata(&path).ok()?;
                let mode = meta.permissions().mode();
                let next = if (mode & 0o111) != 0 {
                    mode & !0o111
                } else {
                    mode | ((mode & 0o444) >> 2) | 0o100
                };
                let ok = match fs::set_permissions(&path, fs::Permissions::from_mode(next)) {
                    Ok(()) => true,
                    Err(err) => {
                        tracing::warn!(
                            "could not set the mode of {} to {next:o}: {err}",
                            path.display()
                        );
                        false
                    }
                };
                Some((path, next, ok))
            })
            .await;
            if let Some((path, next, ok)) = outcome {
                sender.send(Message::ModeApplied(wid, path, next, ok));
            }
        })
        .detach();
    }

    pub(super) fn on_set_access_level(&mut self, wid: WindowId, shift: u32, level: usize) {
        if let Some(w) = self.win(wid)
            && let Some(WindowDialog::Properties { entry, mode, .. }) = &w.dialog
        {
            let next = format::with_access_level(*mode, shift, level, entry.is_dir);
            let path = entry.path.clone();
            self.set_mode(wid, &path, next);
        }
    }

    pub(super) fn on_open_enclosed_access(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties { enclosed, .. }) = &mut w.dialog
        {
            *enclosed = Some([[0; 3]; 2]);
        }
    }

    pub(super) fn on_set_enclosed_access(
        &mut self,
        wid: WindowId,
        folders: bool,
        class: usize,
        choice: usize,
    ) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties {
                enclosed: Some(picked),
                ..
            }) = &mut w.dialog
        {
            picked[usize::from(folders)][class] = choice;
        }
    }

    pub(super) fn on_dismiss_enclosed_access(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid)
            && let Some(WindowDialog::Properties { enclosed, .. }) = &mut w.dialog
        {
            *enclosed = None;
        }
    }

    pub(super) fn on_confirm_enclosed_access(&mut self, wid: WindowId) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        let Some(WindowDialog::Properties {
            entry, enclosed, ..
        }) = &mut w.dialog
        else {
            return;
        };
        let Some([files, folders]) = enclosed.take() else {
            return;
        };
        // (value, mask) over the three classes, owner first; a class
        // left at 0 is left as it is.
        let bits = |picked: [usize; 3], levels: &[u32], mask: u32| {
            picked
                .into_iter()
                .zip([6, 3, 0])
                .filter(|(choice, _)| *choice > 0)
                .fold((0, 0), |(value, all), (choice, shift)| {
                    (value | levels[choice - 1] << shift, all | mask << shift)
                })
        };
        // A file keeps its execute bits; the levels speak of reading
        // and writing only.
        let files = bits(files, &format::FILE_LEVELS, 6);
        let folders = bits(folders, &format::DIR_LEVELS, 7);
        if files.1 != 0 || folders.1 != 0 {
            let folder = entry.path.clone();
            self.start_job(
                wid,
                JobKind::SetPermissions {
                    folder,
                    files,
                    folders,
                },
            );
        }
    }
}

fn dir_size(dir: &Path) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(read) = fs::read_dir(&d) else {
            continue;
        };
        for item in read.flatten() {
            count += 1;
            let p = item.path();
            if let Ok(meta) = fs::symlink_metadata(&p) {
                if meta.is_dir() {
                    stack.push(p);
                } else {
                    bytes = bytes.saturating_add(meta.len());
                }
            }
        }
    }
    (bytes, count)
}
