use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rustix::fs::{Mode, OFlags};

use crate::ops::question::Verb;
use crate::ops::sync_pace;
use crate::tr;

use super::fs_ops::forget_trash_info;
use super::{Fail, Res, Run, describe};

pub(super) struct DeferredMove {
    pub(super) src_path: PathBuf,
    pub(super) dest_path: PathBuf,
    pub(super) dest_dir: PathBuf,
}

pub(super) struct PacingState {
    dev_cache: HashMap<u64, bool>,
    pub(super) range_supported: bool,
    touched_dirs: HashMap<u64, PathBuf>,
    pub(super) dirty_small_bytes: u64,
    pub(super) dirty_small_files: u64,
    last_small_sync: Instant,
    pub(super) deferred_moves: Vec<DeferredMove>,
    pub(super) syncing_final: bool,
    #[cfg(test)]
    pub(super) forced: Option<bool>,
    #[cfg(test)]
    pub(super) force_cross_dev: bool,
    #[cfg(test)]
    pub(super) syncfs_calls: u64,
    #[cfg(test)]
    pub(super) range_waits: u64,
    #[cfg(test)]
    pub(super) direct_syncs: u64,
}

impl Default for PacingState {
    fn default() -> Self {
        Self {
            dev_cache: HashMap::new(),
            range_supported: true,
            touched_dirs: HashMap::new(),
            dirty_small_bytes: 0,
            dirty_small_files: 0,
            last_small_sync: Instant::now(),
            deferred_moves: Vec::new(),
            syncing_final: false,
            #[cfg(test)]
            forced: None,
            #[cfg(test)]
            force_cross_dev: false,
            #[cfg(test)]
            syncfs_calls: 0,
            #[cfg(test)]
            range_waits: 0,
            #[cfg(test)]
            direct_syncs: 0,
        }
    }
}

impl PacingState {
    pub(super) fn should_checkpoint_small(&self) -> bool {
        self.dirty_small_bytes >= sync_pace::SMALL_FILE_SYNC_BYTES
            || self.dirty_small_files >= sync_pace::SMALL_FILE_SYNC_FILES
            || (self.dirty_small_files > 0
                && self.last_small_sync.elapsed() >= sync_pace::SMALL_FILE_SYNC_INTERVAL)
    }

    pub(super) fn reset_small_budget(&mut self) -> u64 {
        let flushed = self.dirty_small_bytes;
        self.dirty_small_bytes = 0;
        self.dirty_small_files = 0;
        self.last_small_sync = Instant::now();
        flushed
    }
}

pub(super) fn handle_range_write_outcome(
    outcome: io::Result<()>,
    range_supported: &mut bool,
) -> io::Result<()> {
    match outcome {
        Ok(()) => Ok(()),
        Err(err) if sync_pace::is_range_unsupported(&err) => {
            *range_supported = false;
            Ok(())
        }
        Err(err) => Err(err),
    }
}

impl Run {
    /// Marks `dir` for end-of-job syncing when it sits on a removable filesystem.
    pub(in crate::ops) fn note_dest_dir(&mut self, dir: &Path) {
        if let Ok(fd) = rustix::fs::open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            let _ = self.is_paced_dir(fd.as_fd(), dir);
        }
    }

    pub(super) fn is_paced_dir(&mut self, fd: BorrowedFd<'_>, dir_path: &Path) -> bool {
        #[cfg(test)]
        if let Some(forced) = self.pacing.forced {
            if forced && let Ok(stat) = rustix::fs::fstat(fd) {
                self.pacing
                    .touched_dirs
                    .entry(stat.st_dev)
                    .or_insert_with(|| dir_path.to_path_buf());
            }
            return forced;
        }
        let Some((dev, paced)) = sync_pace::classify_dir_fd(fd, &mut self.pacing.dev_cache) else {
            return false;
        };
        if paced {
            self.pacing
                .touched_dirs
                .entry(dev)
                .or_insert_with(|| dir_path.to_path_buf());
        }
        paced
    }

    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "records syncfs_calls under cfg(test)")
    )]
    fn sync_fd(&mut self, fd: BorrowedFd<'_>) -> io::Result<()> {
        sync_pace::sync_fs_fd(fd)?;
        #[cfg(test)]
        {
            self.pacing.syncfs_calls += 1;
        }
        Ok(())
    }

    #[cfg_attr(
        not(test),
        expect(clippy::unused_self, reason = "records syncfs_calls under cfg(test)")
    )]
    fn sync_dir_path(&mut self, dir: &Path) -> io::Result<()> {
        sync_pace::sync_path(dir)?;
        #[cfg(test)]
        {
            self.pacing.syncfs_calls += 1;
        }
        Ok(())
    }

    fn wait_file_range(&mut self, out: &File, offset: u64, len: u64) -> io::Result<()> {
        if self.pacing.range_supported {
            match sync_pace::sync_file_range_wait(out.as_fd(), offset, len) {
                Ok(()) => {
                    sync_pace::drop_clean_cache(out.as_fd(), offset, len);
                    #[cfg(test)]
                    {
                        self.pacing.range_waits += 1;
                    }
                    return Ok(());
                }
                Err(err) if sync_pace::is_range_unsupported(&err) => {
                    self.pacing.range_supported = false;
                }
                Err(err) => return Err(err),
            }
        }
        rustix::fs::fdatasync(out).map_err(io::Error::from)?;
        #[cfg(test)]
        {
            self.pacing.range_waits += 1;
        }
        Ok(())
    }

    fn kick_file_range_write(&mut self, out: &File, offset: u64, len: u64) -> io::Result<()> {
        if !self.pacing.range_supported {
            return Ok(());
        }
        handle_range_write_outcome(
            sync_pace::sync_file_range_write(out.as_fd(), offset, len),
            &mut self.pacing.range_supported,
        )
    }

    pub(super) fn pace_chunk(
        &mut self,
        out: &File,
        chunk_start: u64,
        done: u64,
        synced: &mut u64,
        bytes_before: u64,
    ) -> io::Result<()> {
        self.kick_file_range_write(out, chunk_start, done - chunk_start)?;
        let step = sync_pace::REMOVABLE_CHUNK as u64;
        while done.saturating_sub(*synced) >= sync_pace::WRITEBACK_WINDOW {
            self.wait_file_range(out, *synced, step)?;
            *synced += step;
            self.credit(bytes_before + *synced);
            self.report(false);
        }
        Ok(())
    }

    pub(super) fn finish_paced_tail(
        &mut self,
        out: &File,
        done: u64,
        synced: u64,
        bytes_before: u64,
        paced: bool,
    ) -> io::Result<()> {
        if !paced || done <= synced {
            return Ok(());
        }
        if done >= sync_pace::REMOVABLE_CHUNK as u64 {
            self.wait_file_range(out, synced, done - synced)?;
            self.credit(bytes_before + done);
            self.report(false);
        } else {
            self.kick_file_range_write(out, 0, done)?;
        }
        Ok(())
    }

    pub(super) fn checkpoint_small_copies(
        &mut self,
        dest_parent: BorrowedFd<'_>,
    ) -> io::Result<()> {
        self.sync_fd(dest_parent)?;
        let flushed = self.pacing.reset_small_budget();
        if self.counted && flushed > 0 {
            self.bytes_done = self.bytes_done.saturating_add(flushed);
        }
        self.report(false);
        Ok(())
    }

    fn sync_deferred_dirs(&mut self, from: usize, dest_fd: Option<BorrowedFd<'_>>) -> Res<()> {
        if let Some(fd) = dest_fd {
            return self.sync_fd(fd).map_err(|e| Fail::Failed(describe(&e)));
        }
        let mut dirs: Vec<PathBuf> = self.pacing.deferred_moves[from..]
            .iter()
            .map(|item| item.dest_dir.clone())
            .collect();
        dirs.sort();
        dirs.dedup();
        for dir in dirs {
            self.sync_dir_path(&dir)
                .map_err(|e| Fail::Failed(describe(&e)))?;
        }
        Ok(())
    }

    pub(super) fn flush_deferred_moves(
        &mut self,
        from: usize,
        dest_fd: Option<BorrowedFd<'_>>,
        verb: Verb,
        merged_moves: &mut Option<Vec<(PathBuf, PathBuf)>>,
        record_top_level: bool,
        forget_trash: bool,
    ) -> Res<bool> {
        if self.pacing.deferred_moves.len() <= from {
            return Ok(true);
        }
        self.sync_deferred_dirs(from, dest_fd)?;
        let flushed = self.pacing.reset_small_budget();
        if self.counted && flushed > 0 {
            self.bytes_done = self.bytes_done.saturating_add(flushed);
        }
        let batch: Vec<DeferredMove> = self.pacing.deferred_moves.drain(from..).collect();
        let mut all_unlinked = true;
        for item in batch {
            let Some((parent, file_name)) = self.parent_or_ask(verb, &item.src_path)? else {
                all_unlinked = false;
                continue;
            };
            if !self.remove_at_or_ask(verb, parent.as_fd(), &file_name, &item.src_path)? {
                all_unlinked = false;
                continue;
            }
            if forget_trash {
                forget_trash_info(&item.src_path);
            }
            if let Some(moves) = merged_moves {
                moves.push((item.src_path, item.dest_path));
            } else if record_top_level {
                self.outcome.moved.push((item.src_path, item.dest_path));
            }
        }
        self.report(false);
        Ok(all_unlinked)
    }

    pub(super) fn finalize_removable_mounts(&mut self) -> Res<()> {
        if self.pacing.touched_dirs.is_empty() {
            return Ok(());
        }
        let dirs: Vec<PathBuf> = self.pacing.touched_dirs.values().cloned().collect();
        self.pacing.syncing_final = true;
        self.set_detail(Some(tr!("syncing-to-drive")));
        for dir in dirs {
            self.sync_dir_path(&dir)
                .map_err(|e| Fail::Failed(describe(&e)))?;
        }
        let flushed = self.pacing.reset_small_budget();
        if self.counted && flushed > 0 {
            self.bytes_done = self.bytes_done.saturating_add(flushed);
        }
        self.pacing.syncing_final = false;
        self.detail = None;
        Ok(())
    }
}
