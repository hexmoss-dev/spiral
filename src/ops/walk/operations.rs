use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Write;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::OFlags;

use crate::ops::job::name;
use crate::ops::question::{ErrorChoice, Question, Verb};
use crate::tr;

use super::fs_ops::{
    chmod_opened, close_checked, forget_trash_info, names_in, opened_folder, opened_parent,
    rename_noreplace, unique_image_name, unique_link_name, valid_entry_name,
};
use super::{Fail, Res, Run, describe};

/// Files a batch rename moved out of the way, each under its temporary name with where it
/// was. What is still here when the job ends is put back.
#[derive(Default)]
pub(super) struct Aside(pub(super) Vec<(PathBuf, PathBuf)>);

impl Aside {
    pub(super) fn put_back(&mut self) {
        for (temporary, old) in std::mem::take(&mut self.0) {
            if let Err(e) = rename_noreplace(&temporary, &old) {
                let fallback = crate::naming::unique_path(&old);
                if let Err(fallback_err) = rename_noreplace(&temporary, &fallback) {
                    tracing::warn!(
                        "cannot rename {} back to {} ({e}) or {}: {fallback_err}",
                        temporary.display(),
                        old.display(),
                        fallback.display(),
                    );
                }
            }
        }
    }
}

impl Run {
    pub(super) fn create_folder(&mut self, parent: &Path, folder: &str) -> Res<()> {
        valid_entry_name(folder).map_err(|e| Fail::Failed(describe(&e)))?;
        let dir = parent.join(folder);
        fs::create_dir(&dir).map_err(|e| Fail::Failed(describe(&e)))?;
        self.note_dest_dir(parent);
        self.outcome.created.push(dir);
        Ok(())
    }

    pub(super) fn new_folder_with(
        &mut self,
        parent: &Path,
        folder: &str,
        files: &[PathBuf],
    ) -> Res<()> {
        valid_entry_name(folder).map_err(|e| Fail::Failed(describe(&e)))?;
        let dir = parent.join(folder);
        fs::create_dir(&dir).map_err(|e| Fail::Failed(describe(&e)))?;
        self.note_dest_dir(parent);
        self.outcome.created.push(dir.clone());
        self.count(files)?;
        for src in files {
            if let Some(went) = self.transfer_one(src, &dir, &name(src), true)?
                && !went.deferred_move
            {
                self.outcome.moved.push((src.clone(), went.path));
            }
            if self.pacing.should_checkpoint_small() {
                self.flush_deferred_moves(0, None, Verb::Moving, &mut None, true, false)?;
            }
        }
        self.flush_deferred_moves(0, None, Verb::Moving, &mut None, true, false)?;
        Ok(())
    }

    pub(super) fn unfold(&mut self, folder: &Path, pairs: &[(PathBuf, PathBuf)]) -> Res<()> {
        let items: Vec<PathBuf> = pairs.iter().map(|(item, _)| item.clone()).collect();
        self.count(&items)?;
        for (item, to) in pairs {
            if let Some(went) = self.transfer_one(item, to, &name(item), true)?
                && !went.deferred_move
            {
                self.outcome.moved.push((item.clone(), went.path));
            }
            if self.pacing.should_checkpoint_small() {
                self.flush_deferred_moves(0, None, Verb::Moving, &mut None, true, false)?;
            }
        }
        self.flush_deferred_moves(0, None, Verb::Moving, &mut None, true, false)?;
        // Only an empty folder goes; one given something else since stays, with
        // that in it.
        let _ = fs::remove_dir(folder);
        Ok(())
    }

    pub(super) fn apply_permissions(
        &mut self,
        folder: &PathBuf,
        files: (u32, u32),
        folders: (u32, u32),
    ) -> Res<()> {
        self.count(std::slice::from_ref(folder))?;
        // A mode is set on an item whatever it weighs, so this one goes by items.
        self.bytes_total = 0;
        let mut failed = 0u32;
        self.set_permissions(folder, files, folders, &mut failed)?;
        if failed > 0 {
            return Err(Fail::Failed(tr!(
                "the-permissions-of-count-item-could",
                count = failed
            )));
        }
        Ok(())
    }

    pub(super) fn save_image(&mut self, parent: &Path, image: &[u8], extension: &str) -> Res<()> {
        let file = parent.join(unique_image_name(parent, extension));
        let written = File::create_new(&file).and_then(|mut out| {
            out.write_all(image)?;
            close_checked(out)
        });
        if let Err(e) = written {
            let _ = fs::remove_file(&file);
            return Err(Fail::Failed(describe(&e)));
        }
        self.note_dest_dir(parent);
        self.outcome.created.push(file);
        Ok(())
    }

    pub(super) fn create_links(&mut self, files: &[PathBuf], dest: &Path) -> Res<()> {
        self.files_total = files.len() as u64;
        self.note_dest_dir(dest);
        for file in files {
            self.check()?;
            let link = dest.join(unique_link_name(dest, file));
            std::os::unix::fs::symlink(file, &link).map_err(|e| Fail::Failed(describe(&e)))?;
            self.outcome.created.push(link);
            self.files_done += 1;
            self.report(true);
        }
        Ok(())
    }

    pub(super) fn trash(&mut self, files: &[PathBuf]) -> Res<()> {
        let total = files.len();
        self.files_total = total as u64;
        // Asked once: from then on what the trash cannot take is deleted without asking
        // again, while everything else still goes to the trash. Those come at the end,
        // counted and shown as the delete they are rather than as trashed items.
        let mut to_delete = Vec::new();
        let mut delete_allowed = false;
        for (at, file) in files.iter().enumerate() {
            self.check()?;
            let more = at + 1 < total;
            loop {
                match crate::trash::put_file(file) {
                    Ok(went) => {
                        if let Some(parent) = file.parent() {
                            self.note_dest_dir(parent);
                        }
                        self.outcome.trashed.push((file.clone(), went));
                        break;
                    }
                    Err(meridian_files::trash::Error::SystemDrive(_)) => {
                        if !delete_allowed {
                            let file = file.clone();
                            let delete = self
                                .ask(|reply| Question::PermanentDelete { file, more, reply })
                                .unwrap_or(false);
                            if !delete {
                                return Err(Fail::Cancelled);
                            }
                        }
                        delete_allowed = true;
                        to_delete.push(file.clone());
                        break;
                    }
                    Err(
                        meridian_files::trash::Error::Io { source, .. }
                        | meridian_files::trash::Error::PutBack { source, .. },
                    ) => match self.ask_about(Verb::Trashing, file, &source) {
                        ErrorChoice::Skip => break,
                        ErrorChoice::Retry => {}
                        ErrorChoice::Cancel => return Err(Fail::Cancelled),
                    },
                }
            }
            self.files_done += 1;
            self.report(true);
        }
        if !to_delete.is_empty() {
            let gone = self.delete_all(&to_delete)?;
            self.outcome.deleted.extend(gone);
        }
        Ok(())
    }

    pub(super) fn restore(&mut self, pairs: &[(PathBuf, PathBuf)]) -> Res<()> {
        self.files_total = pairs.len() as u64;
        'pairs: for (item, original) in pairs {
            self.check()?;
            let Some(parent) = original.parent() else {
                continue;
            };
            while !parent.exists() {
                match fs::create_dir_all(parent) {
                    Ok(()) => break,
                    Err(e) => match self.ask_about(Verb::Moving, parent, &e) {
                        ErrorChoice::Skip => continue 'pairs,
                        ErrorChoice::Retry => {}
                        ErrorChoice::Cancel => return Err(Fail::Cancelled),
                    },
                }
            }
            // Where it lands: the original place, or beside it under another name when
            // something has taken that one since.
            if let Some(went) = self.transfer_one(item, parent, &name(original), true)?
                && !went.deferred_move
            {
                forget_trash_info(item);
                self.outcome.moved.push((item.clone(), went.path));
            }
            if self.pacing.should_checkpoint_small() {
                self.flush_deferred_moves(0, None, Verb::Moving, &mut None, true, true)?;
            }
        }
        self.flush_deferred_moves(0, None, Verb::Moving, &mut None, true, true)?;
        Ok(())
    }

    pub(super) fn empty_trash(&mut self, folders: Option<&[PathBuf]>) -> Res<()> {
        let roots = folders.map_or_else(crate::trash::folders, <[PathBuf]>::to_vec);
        let files: Vec<PathBuf> = roots
            .iter()
            .filter_map(|trash| fs::read_dir(trash.join("files")).ok())
            .flat_map(|read| read.flatten().map(|item| item.path()))
            .collect();
        if !files.is_empty() {
            let gone = self.delete_all(&files)?;
            self.outcome.deleted.extend(gone);
        }
        Ok(())
    }

    /// Deletes every one of `files` with all they hold, counted first so there is a
    /// total to show: those gone afterwards. Unlinking a file takes the same time whatever
    /// it holds, so this one goes by items, not bytes.
    pub(super) fn delete_all(&mut self, files: &[PathBuf]) -> Res<Vec<PathBuf>> {
        self.files_done = 0;
        self.bytes_done = 0;
        self.count(files)?;
        self.bytes_total = 0;
        let mut gone = Vec::new();
        for file in files {
            if let Some(parent) = file.parent() {
                self.note_dest_dir(parent);
            }
            self.delete_recursive(file)?;
            // Unless something inside it was passed over and it is still there.
            if fs::symlink_metadata(file).is_err() {
                forget_trash_info(file);
                gone.push(file.clone());
            }
        }
        Ok(gone)
    }

    /// Deletes what `file` holds, then `file`. Each item counts as one, deleted or passed
    /// over, so the total is reached at the end.
    fn delete_recursive(&mut self, file: &Path) -> Res<()> {
        let Some((parent, name)) = self.parent_or_ask(Verb::Deleting, file)? else {
            return Ok(());
        };
        self.delete_at(parent.as_fd(), &name, file)
    }

    /// Deletes `name` in the folder `parent` is open on, `path`, and what it holds. A
    /// folder is walked through the descriptor it was opened as, never through a link: one
    /// put in place of a folder on the way is deleted itself, not what it points to.
    fn delete_at(&mut self, parent: BorrowedFd<'_>, name: &OsStr, path: &Path) -> Res<()> {
        self.check()?;
        if let Some(dir) = opened_folder(parent, name) {
            for child in names_in(&dir) {
                self.delete_at(dir.as_fd(), &child, &path.join(&child))?;
            }
        }
        self.remove_at_or_ask(Verb::Deleting, parent, name, path)?;
        self.files_done += 1;
        self.report(false);
        Ok(())
    }

    /// Gives each file of `renames` its new name. A file whose name another of them takes
    /// steps aside first, under a name of its own, so names can be swapped and a run of
    /// numbers shifted along; one left there by a skip or a stop gets its old name back.
    pub(super) fn rename_all(&mut self, renames: &[(PathBuf, String)]) -> Res<()> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let single = renames.len() == 1;
        let run_seq = SEQ.fetch_add(1, Ordering::Relaxed);
        self.files_total = renames.len() as u64;
        let mut aside = Aside::default();
        let mut current = Vec::with_capacity(renames.len());
        for (at, (file, _)) in renames.iter().enumerate() {
            let taken = renames
                .iter()
                .enumerate()
                .any(|(other, (sibling, new_name))| {
                    other != at && sibling.parent().is_some_and(|p| p.join(new_name) == *file)
                });
            let stepped = taken
                .then(|| {
                    file.with_file_name(format!(
                        ".spiral-renaming-{}-{run_seq}-{at}",
                        std::process::id()
                    ))
                })
                .filter(|temporary| rename_noreplace(file, temporary).is_ok());
            if let Some(temporary) = &stepped {
                aside.0.push((temporary.clone(), file.clone()));
            }
            current.push(stepped.unwrap_or_else(|| file.clone()));
        }
        let result = (|| {
            for ((file, new_name), now) in renames.iter().zip(current) {
                let old = name(file);
                if let Err(e) = valid_entry_name(new_name) {
                    if single {
                        return Err(Fail::Failed(describe(&e)));
                    }
                    loop {
                        self.check()?;
                        match self.ask_about(Verb::Renaming, file, &e) {
                            ErrorChoice::Skip => {
                                self.files_done += 1;
                                self.report(true);
                                break;
                            }
                            ErrorChoice::Retry => {}
                            ErrorChoice::Cancel => return Err(Fail::Cancelled),
                        }
                    }
                    continue;
                }
                let target = file.with_file_name(new_name);
                // A rule that leaves a name as it is has nothing to do.
                if old == *new_name && now == *file {
                    self.files_done += 1;
                    self.report(true);
                    continue;
                }
                loop {
                    self.check()?;
                    match rename_noreplace(&now, &target) {
                        Ok(()) => {
                            if let Some(parent) = target.parent() {
                                self.note_dest_dir(parent);
                            }
                            aside.0.retain(|(temporary, _)| *temporary != now);
                            self.outcome.renamed.push((target.clone(), old.clone()));
                            break;
                        }
                        // One name was typed for one file, so its answer is the whole
                        // job's; a batch asks, so the rest of it can go on.
                        Err(e) if single => return Err(Fail::Failed(describe(&e))),
                        Err(e) => match self.ask_about(Verb::Renaming, file, &e) {
                            ErrorChoice::Skip => break,
                            ErrorChoice::Retry => {}
                            ErrorChoice::Cancel => return Err(Fail::Cancelled),
                        },
                    }
                }
                self.files_done += 1;
                self.report(true);
            }
            Ok(())
        })();
        aside.put_back();
        result
    }

    /// Sets the permissions of `dir`, then of what it holds, folders and files each by
    /// their `(value, mask)`. Links are left alone: changing a link's mode changes its
    /// target, which may be anywhere. What cannot be changed is counted in `failed` and
    /// passed over, since the same refusal tends to come for every file of a tree someone
    /// else owns.
    fn set_permissions(
        &mut self,
        dir: &Path,
        files: (u32, u32),
        folders: (u32, u32),
        failed: &mut u32,
    ) -> Res<()> {
        // The folder pointed at is changed even when it was pointed at through a link;
        // nothing under it is changed through one.
        let dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        let Ok((parent, name)) = opened_parent(&dir) else {
            *failed += 1;
            return Ok(());
        };
        self.set_permissions_at(parent.as_fd(), &name, &dir, (files, folders), failed)
    }

    /// Sets the modes of `name` in the folder `parent` is open on, `path`, and of what it
    /// holds. Each item is opened without following a link, and its mode set through that
    /// descriptor, so one put in place of a file or folder on the way is left as it is,
    /// as is what it points to.
    fn set_permissions_at(
        &mut self,
        parent: BorrowedFd<'_>,
        name: &OsStr,
        path: &Path,
        (files, folders): ((u32, u32), (u32, u32)),
        failed: &mut u32,
    ) -> Res<()> {
        self.check()?;
        let node = rustix::fs::openat(
            parent,
            name,
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        );
        let Some((node, stat)) = node
            .ok()
            .and_then(|node| rustix::fs::fstat(&node).ok().map(|stat| (node, stat)))
        else {
            *failed += 1;
            return Ok(());
        };
        let mode = stat.st_mode & 0o7777;
        let set = |(value, mask): (u32, u32)| chmod_opened(&node, (mode & !mask) | value);
        match rustix::fs::FileType::from_raw_mode(stat.st_mode) {
            rustix::fs::FileType::Symlink => {}
            rustix::fs::FileType::Directory => {
                // A folder whose owner is to lose the way into it is changed after what
                // it holds, which could not be reached once it is; one they are to be let
                // into, before.
                let open = ((mode & !folders.1) | folders.0) & 0o500 == 0o500;
                if open && set(folders).is_err() {
                    *failed += 1;
                }
                self.files_done += 1;
                self.report(false);
                let listed = rustix::fs::openat(
                    &node,
                    ".",
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    rustix::fs::Mode::empty(),
                );
                match listed {
                    Ok(listed) => {
                        for child in names_in(&listed) {
                            let at = path.join(&child);
                            self.set_permissions_at(
                                listed.as_fd(),
                                &child,
                                &at,
                                (files, folders),
                                failed,
                            )?;
                        }
                    }
                    Err(_) => *failed += 1,
                }
                if !open && set(folders).is_err() {
                    *failed += 1;
                }
                return Ok(());
            }
            _ => {
                if set(files).is_err() {
                    *failed += 1;
                }
            }
        }
        self.files_done += 1;
        self.report(false);
        Ok(())
    }
}
