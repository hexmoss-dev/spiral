use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};

use crate::ops::job::{Resolution, name};
use crate::ops::question::{ErrorChoice, Question, Verb};

use super::fs_ops::{
    into_itself, keep_metadata_fd, park_entry_at, read_dir_names, remove_tree_best_effort_at,
    rename_noreplace_at, renames_only, restore_parked_at, same_dir, unique_copy_name,
};
use super::{Fail, Res, Run};

pub(super) struct Anchored<'a> {
    pub(super) parent: BorrowedFd<'a>,
    pub(super) name: &'a OsStr,
    pub(super) path: &'a Path,
}

pub(super) struct TransferContext<'a> {
    pub(super) stat: &'a Stat,
    pub(super) taken: bool,
    pub(super) taken_is_dir: bool,
    pub(super) is_move: bool,
    pub(super) before: (u64, u64),
    pub(super) weight: (u64, u64),
}

pub(super) struct Transferred {
    pub(super) path: PathBuf,
    pub(super) replaced: bool,
    pub(super) merged_moves: Option<Vec<(PathBuf, PathBuf)>>,
    pub(super) deferred_move: bool,
}

pub(super) enum Attempt {
    Done(Option<Transferred>),
    Retry { reset_overwrite: bool },
    Fallthrough,
}

enum StepOutcome {
    Done(Option<Transferred>),
    Retry { reset_overwrite: bool },
    Overwrite,
    Rename(String),
}

impl From<Attempt> for StepOutcome {
    fn from(attempt: Attempt) -> Self {
        match attempt {
            Attempt::Done(res) => Self::Done(res),
            Attempt::Retry { reset_overwrite } => Self::Retry { reset_overwrite },
            Attempt::Fallthrough => Self::Retry {
                reset_overwrite: false,
            },
        }
    }
}

enum Step {
    Skip,
    Overwrite,
    Rename(String),
}

fn record_merged_child(
    merged_moves: &mut Option<Vec<(PathBuf, PathBuf)>>,
    child_src: PathBuf,
    went: Option<Transferred>,
) -> bool {
    let Some(child_went) = went else {
        return false;
    };
    if child_went.deferred_move {
        return true;
    }
    if let Some(moves) = merged_moves {
        if let Some(nested) = child_went.merged_moves {
            moves.extend(nested);
        } else {
            moves.push((child_src, child_went.path));
        }
    }
    true
}

impl Run {
    pub(super) fn transfer(&mut self, pairs: &[(PathBuf, PathBuf)], is_move: bool) -> Res<()> {
        // A move within one filesystem is a rename of each item, however much it holds,
        // so nothing is counted first: walking a large tree would take longer than the
        // move itself, and a rename is done whole or not at all.
        if is_move && renames_only(pairs) {
            self.files_total = pairs.len() as u64;
            self.start_clock();
        } else {
            let sources: Vec<PathBuf> = pairs.iter().map(|(src, _)| src.clone()).collect();
            self.count(&sources)?;
        }
        let mut warned = false;
        for (src, dest_dir) in pairs {
            self.check_pause_or_cancel()?;
            let same_parent = same_dir(src.parent(), dest_dir);
            if same_parent && is_move {
                continue;
            }
            if into_itself(src, dest_dir) {
                if !warned {
                    warned = true;
                    self.ask(|reply| Question::IntoItself { is_move, reply });
                }
                continue;
            }
            if self.create_dest_dirs
                && !self
                    .ensure_dest_dir(if is_move { Verb::Moving } else { Verb::Copying }, dest_dir)?
            {
                continue;
            }
            let dest_name = if same_parent {
                unique_copy_name(dest_dir, &name(src))
            } else {
                name(src)
            };
            if let Some(went) = self.transfer_one(src, dest_dir, &dest_name, is_move)?
                && !went.deferred_move
            {
                if is_move {
                    if let Some(merged) = went.merged_moves {
                        self.outcome.moved.extend(merged);
                        self.outcome.replaced.push(went.path);
                    } else {
                        self.outcome.moved.push((src.clone(), went.path));
                    }
                } else if went.replaced {
                    self.outcome.replaced.push(went.path);
                } else {
                    self.outcome.created.push(went.path);
                }
            }
            if is_move && self.pacing.should_checkpoint_small() {
                self.flush_deferred_moves(0, None, Verb::Moving, &mut None, true, false)?;
            }
        }
        if is_move {
            self.flush_deferred_moves(0, None, Verb::Moving, &mut None, true, false)?;
        }
        Ok(())
    }

    fn ensure_dest_dir(&mut self, verb: Verb, dest_dir: &Path) -> Res<bool> {
        while !dest_dir.exists() {
            match fs::create_dir_all(dest_dir) {
                Ok(()) => return Ok(true),
                Err(e) => match self.ask_about(verb, dest_dir, &e) {
                    ErrorChoice::Skip => return Ok(false),
                    ErrorChoice::Retry => {}
                    ErrorChoice::Cancel => return Err(Fail::Cancelled),
                },
            }
        }
        Ok(true)
    }

    /// Copies or moves `src` into `dest_dir` as `dest_name`: where it went, or None
    /// when it was passed over.
    pub(super) fn transfer_one(
        &mut self,
        src: &Path,
        dest_dir: &Path,
        dest_name: &str,
        is_move: bool,
    ) -> Res<Option<Transferred>> {
        let verb = if is_move { Verb::Moving } else { Verb::Copying };
        let Some((src_parent, src_name)) = self.parent_or_ask(verb, src)? else {
            return Ok(None);
        };
        let Some(dest_parent) = self.dir_or_ask(verb, dest_dir)? else {
            return Ok(None);
        };
        self.transfer_at(
            &Anchored {
                parent: src_parent.as_fd(),
                name: &src_name,
                path: src,
            },
            dest_parent.as_fd(),
            dest_dir,
            OsStr::new(dest_name),
            is_move,
            false,
        )
    }

    /// Copies or moves `src` into `dest_parent` as `dest_name`. Every step operates
    /// relative to open directory descriptors with `NOFOLLOW` so a symlink swapped in
    /// mid-transfer cannot escape either tree.
    fn transfer_at(
        &mut self,
        src: &Anchored<'_>,
        dest_parent: BorrowedFd<'_>,
        dest_dir: &Path,
        dest_name: &OsStr,
        is_move: bool,
        merging: bool,
    ) -> Res<Option<Transferred>> {
        let mut dest_name_os = dest_name.to_owned();
        let mut dest_path = dest_dir.join(&dest_name_os);
        let mut overwrite = false;
        let before = (self.files_done, self.bytes_done);
        loop {
            self.check_pause_or_cancel()?;
            let dest = Anchored {
                parent: dest_parent,
                name: &dest_name_os,
                path: &dest_path,
            };
            match self.transfer_step(src, &dest, is_move, overwrite, merging, before)? {
                StepOutcome::Done(res) => return Ok(res),
                StepOutcome::Retry { reset_overwrite } => overwrite &= !reset_overwrite,
                StepOutcome::Overwrite => overwrite = true,
                StepOutcome::Rename(new_name) => {
                    dest_name_os = OsString::from(new_name);
                    dest_path = dest_dir.join(&dest_name_os);
                }
            }
        }
    }

    fn conflict_outcome(
        &mut self,
        src: &Path,
        dest: &Path,
        merge: bool,
        before: (u64, u64),
        weight: (u64, u64),
    ) -> Res<StepOutcome> {
        Ok(match self.resolve_conflict(src, dest, merge)? {
            Step::Skip => {
                self.settle(before, weight);
                StepOutcome::Done(None)
            }
            Step::Overwrite => StepOutcome::Overwrite,
            Step::Rename(new_name) => StepOutcome::Rename(new_name),
        })
    }

    fn transfer_step(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        is_move: bool,
        overwrite: bool,
        merging: bool,
        before: (u64, u64),
    ) -> Res<StepOutcome> {
        let verb = if is_move { Verb::Moving } else { Verb::Copying };
        let stat = match rustix::fs::statat(src.parent, src.name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(e) => {
                return Ok(self
                    .ask_or_settle(verb, src.path, &e.into(), before, (1, 0))?
                    .into());
            }
        };
        let file_type = FileType::from_raw_mode(stat.st_mode);
        let is_dir = file_type == FileType::Directory;
        let mut weight = if is_dir {
            self.weights.get(src.path).copied().unwrap_or((1, 0))
        } else {
            (1, u64::try_from(stat.st_size).unwrap_or(0))
        };
        let taken = rustix::fs::statat(dest.parent, dest.name, AtFlags::SYMLINK_NOFOLLOW).ok();
        let taken_is_dir = taken
            .as_ref()
            .is_some_and(|t| FileType::from_raw_mode(t.st_mode) == FileType::Directory);
        if taken.is_some() && !overwrite && !(merging && is_dir && taken_is_dir) {
            return self.conflict_outcome(
                src.path,
                dest.path,
                is_dir && taken_is_dir,
                before,
                weight,
            );
        }
        if is_move && !(is_dir && taken_is_dir) {
            let renamed = self.try_rename_move_at(
                src,
                dest,
                &stat,
                taken.is_some(),
                is_dir,
                taken_is_dir,
                before,
                &mut weight,
            )?;
            if !matches!(renamed, Attempt::Fallthrough) {
                return Ok(renamed.into());
            }
        }
        let ctx = TransferContext {
            stat: &stat,
            taken: taken.is_some(),
            taken_is_dir,
            is_move,
            before,
            weight,
        };
        let outcome = if is_dir {
            self.transfer_dir_at(src, dest, &ctx)?
        } else {
            self.transfer_non_dir_at(src, dest, file_type, &ctx)?
        };
        Ok(outcome.into())
    }

    pub(super) fn ask_or_settle(
        &mut self,
        verb: Verb,
        path: &Path,
        err: &io::Error,
        before: (u64, u64),
        weight: (u64, u64),
    ) -> Res<Attempt> {
        match self.ask_about(verb, path, err) {
            ErrorChoice::Skip => {
                self.settle(before, weight);
                Ok(Attempt::Done(None))
            }
            ErrorChoice::Retry => Ok(Attempt::Retry {
                reset_overwrite: false,
            }),
            ErrorChoice::Cancel => Err(Fail::Cancelled),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "move state and device check needed before replacing destination"
    )]
    fn try_rename_move_at(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        src_stat: &Stat,
        taken: bool,
        is_dir: bool,
        taken_is_dir: bool,
        before: (u64, u64),
        weight: &mut (u64, u64),
    ) -> Res<Attempt> {
        // Avoid deleting an existing destination before confirming the move stays on one
        // filesystem; cross-device moves replace atomically after copying succeeds.
        let cross_dev = {
            #[cfg(test)]
            let forced = self.pacing.force_cross_dev;
            #[cfg(not(test))]
            let forced = false;
            forced
                || rustix::fs::fstat(dest.parent)
                    .is_ok_and(|dest_stat| dest_stat.st_dev != src_stat.st_dev)
        };
        if cross_dev {
            self.count_cross_device_dir(src, is_dir, weight)?;
            return Ok(Attempt::Fallthrough);
        }
        let (renamed, parked) = if taken && !is_dir && !taken_is_dir {
            let res = rustix::fs::renameat(src.parent, src.name, dest.parent, dest.name)
                .map_err(io::Error::from);
            (res, None)
        } else {
            let parked = match self.park_dest_or_ask(Verb::Moving, dest, taken, before, *weight)? {
                Ok(p) => p,
                Err(attempt) => return Ok(attempt),
            };
            let res = rename_noreplace_at(src.parent, src.name, dest.parent, dest.name);
            (res, parked)
        };
        match renamed {
            Ok(()) => {
                if let Some(parked) = parked {
                    remove_tree_best_effort_at(dest.parent, &parked);
                }
                let _ = self.is_paced_dir(dest.parent, dest.path.parent().unwrap_or(dest.path));
                self.settle(before, *weight);
                Ok(Attempt::Done(Some(Transferred {
                    path: dest.path.to_path_buf(),
                    replaced: taken,
                    merged_moves: None,
                    deferred_move: false,
                })))
            }
            Err(e) => {
                if let Some(parked) = parked {
                    restore_parked_at(dest.parent, &parked, dest.name);
                }
                if e.kind() == io::ErrorKind::CrossesDevices {
                    self.count_cross_device_dir(src, is_dir, weight)?;
                    Ok(Attempt::Fallthrough)
                } else if e.kind() == io::ErrorKind::AlreadyExists {
                    Ok(Attempt::Retry {
                        reset_overwrite: true,
                    })
                } else {
                    self.ask_or_settle(Verb::Moving, src.path, &e, before, *weight)
                }
            }
        }
    }

    fn count_cross_device_dir(
        &mut self,
        src: &Anchored<'_>,
        is_dir: bool,
        weight: &mut (u64, u64),
    ) -> Res<()> {
        if is_dir && !self.counted && !self.weights.contains_key(src.path) {
            let (mut items, mut bytes) = (0, 0);
            self.count_at(src.parent, src.name, src.path, &mut items, &mut bytes)?;
            self.files_total += items.saturating_sub(1);
            *weight = (items, 0);
        }
        Ok(())
    }

    fn park_dest_or_ask(
        &mut self,
        verb: Verb,
        dest: &Anchored<'_>,
        taken: bool,
        before: (u64, u64),
        weight: (u64, u64),
    ) -> Res<Result<Option<OsString>, Attempt>> {
        if !taken {
            return Ok(Ok(None));
        }
        match park_entry_at(dest.parent, dest.name) {
            Ok(p) => Ok(Ok(Some(p))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Ok(None)),
            Err(e) => Ok(Err(self.ask_or_settle(verb, dest.path, &e, before, weight)?)),
        }
    }

    fn open_dest_dir_at(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        verb: Verb,
        ctx: &TransferContext<'_>,
    ) -> Res<Result<OwnedFd, Attempt>> {
        if !ctx.taken_is_dir {
            let parked =
                match self.park_dest_or_ask(verb, dest, ctx.taken, ctx.before, ctx.weight)? {
                    Ok(p) => p,
                    Err(attempt) => return Ok(Err(attempt)),
                };
            match rustix::fs::mkdirat(dest.parent, dest.name, Mode::from_raw_mode(0o700)) {
                Ok(()) => {
                    if let Some(parked) = parked {
                        remove_tree_best_effort_at(dest.parent, &parked);
                    }
                }
                Err(e) => {
                    if let Some(parked) = parked {
                        restore_parked_at(dest.parent, &parked, dest.name);
                    }
                    if e == rustix::io::Errno::EXIST {
                        return Ok(Err(Attempt::Retry {
                            reset_overwrite: true,
                        }));
                    }
                    return Ok(Err(self.ask_or_settle(
                        verb,
                        src.path,
                        &e.into(),
                        ctx.before,
                        ctx.weight,
                    )?));
                }
            }
        }
        match rustix::fs::openat(
            dest.parent,
            dest.name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(dir) => Ok(Ok(dir)),
            Err(e) => Ok(Err(self.ask_or_settle(
                verb,
                dest.path,
                &e.into(),
                ctx.before,
                ctx.weight,
            )?)),
        }
    }

    fn transfer_dir_at(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        ctx: &TransferContext<'_>,
    ) -> Res<Attempt> {
        let verb = if ctx.is_move {
            Verb::Moving
        } else {
            Verb::Copying
        };
        let src_dir = match rustix::fs::openat(
            src.parent,
            src.name,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(dir) => dir,
            Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                return Ok(Attempt::Retry {
                    reset_overwrite: false,
                });
            }
            Err(e) => {
                return self.ask_or_settle(verb, src.path, &e.into(), ctx.before, ctx.weight);
            }
        };
        let children = match read_dir_names(&src_dir) {
            Ok(children) => children,
            Err(e) => {
                return self.ask_or_settle(verb, src.path, &e, ctx.before, ctx.weight);
            }
        };
        let dest_dir_fd = match self.open_dest_dir_at(src, dest, verb, ctx)? {
            Ok(dir) => dir,
            Err(attempt) => return Ok(attempt),
        };
        self.files_done += 1;
        self.report(false);
        let deferred_base = self.pacing.deferred_moves.len();
        let mut all_moved = true;
        let mut merged_moves = (ctx.is_move && ctx.taken_is_dir).then(Vec::new);
        for child in children {
            let child_src = src.path.join(&child);
            let went = self.transfer_at(
                &Anchored {
                    parent: src_dir.as_fd(),
                    name: &child,
                    path: &child_src,
                },
                dest_dir_fd.as_fd(),
                dest.path,
                &child,
                ctx.is_move,
                ctx.taken_is_dir,
            )?;
            all_moved &= record_merged_child(&mut merged_moves, child_src, went);
            if ctx.is_move && self.pacing.should_checkpoint_small() {
                all_moved &= self.flush_deferred_moves(
                    deferred_base,
                    Some(dest_dir_fd.as_fd()),
                    verb,
                    &mut merged_moves,
                    false,
                    false,
                )?;
            }
        }
        if ctx.is_move {
            all_moved &= self.flush_deferred_moves(
                deferred_base,
                Some(dest_dir_fd.as_fd()),
                verb,
                &mut merged_moves,
                false,
                false,
            )?;
        }
        keep_metadata_fd(ctx.stat, dest_dir_fd.as_fd());
        self.finish_dir_transfer(src, dest, verb, ctx, all_moved, merged_moves)
    }

    fn finish_dir_transfer(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        verb: Verb,
        ctx: &TransferContext<'_>,
        all_moved: bool,
        merged_moves: Option<Vec<(PathBuf, PathBuf)>>,
    ) -> Res<Attempt> {
        if ctx.is_move {
            let removed_src =
                all_moved && self.remove_at_or_ask(verb, src.parent, src.name, src.path)?;
            if let Some(moves) = merged_moves {
                if moves.is_empty() {
                    return Ok(Attempt::Done(None));
                }
                return Ok(Attempt::Done(Some(Transferred {
                    path: dest.path.to_path_buf(),
                    replaced: true,
                    merged_moves: Some(moves),
                    deferred_move: false,
                })));
            }
            if !removed_src {
                return Ok(Attempt::Done(None));
            }
        }
        Ok(Attempt::Done(Some(Transferred {
            path: dest.path.to_path_buf(),
            replaced: ctx.taken,
            merged_moves: None,
            deferred_move: false,
        })))
    }

    fn resolve_conflict(&mut self, src: &Path, dest: &Path, merge: bool) -> Res<Step> {
        let resolution = if let Some(remembered) = self.apply_all.clone() {
            remembered
        } else {
            let (source, destination) = (src.to_owned(), dest.to_owned());
            let (resolution, all) = self
                .ask(|reply| Question::Conflict {
                    source,
                    destination,
                    merge,
                    reply,
                })
                .unwrap_or((Resolution::Cancel, false));
            if all && matches!(resolution, Resolution::Skip | Resolution::Replace) {
                self.apply_all = Some(resolution.clone());
            }
            resolution
        };
        Ok(match resolution {
            Resolution::Skip => Step::Skip,
            Resolution::Replace => Step::Overwrite,
            Resolution::Rename(new_name) => Step::Rename(new_name),
            Resolution::Cancel => return Err(Fail::Cancelled),
        })
    }
}
