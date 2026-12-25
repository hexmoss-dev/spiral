//! The I/O of a job, on a thread of its own: counting, copying and moving trees, trash,
//! delete, rename, create, restore, permissions and links. Questions go to the window and
//! the thread waits for their answers; the indexes of tags, favorites and bookmarks are
//! the window's to update from what the job reports it did.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, Timespec, Timestamps};

use crate::tr;

use crate::ops::job::{JobId, JobKind, JobSnapshot, JobStatus, Outcome, Resolution, name};
use crate::ops::question::{Asked, ErrorChoice, Question, Verb};
use crate::ops::sync_pace;

/// How often progress is told at most: about fifteen times a second.
const REPORT_EVERY: Duration = Duration::from_millis(66);
/// What one copy step moves at most, between looks at whether the job was stopped.
const COPY_CHUNK: usize = 4 * 1024 * 1024;

pub enum Fail {
    Cancelled,
    Failed(String),
}

type Res<T> = Result<T, Fail>;

/// What a job tells the window.
#[derive(Debug)]
pub enum JobEvent {
    Progress(JobSnapshot),
    Asked(Asked),
    Finished {
        snapshot: JobSnapshot,
        /// What went wrong, for a job that failed.
        failure: Option<String>,
        outcome: Outcome,
    },
}

#[derive(Default)]
struct CancelState {
    paused: bool,
    cancelled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlState {
    Running,
    Paused,
    Cancelled,
}

/// Stops a job or holds it paused at the next checkpoint.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<(Mutex<CancelState>, Condvar)>);

impl CancelToken {
    pub fn cancel(&self) {
        let (lock, cvar) = &*self.0;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.cancelled = true;
        cvar.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        let (lock, _) = &*self.0;
        lock.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cancelled
    }

    pub fn pause(&self) {
        let (lock, cvar) = &*self.0;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.paused = true;
        cvar.notify_all();
    }

    pub fn resume(&self) {
        let (lock, cvar) = &*self.0;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.paused = false;
        cvar.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        let (lock, _) = &*self.0;
        let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.paused && !state.cancelled
    }

    fn state(&self) -> ControlState {
        let (lock, _) = &*self.0;
        let state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if state.cancelled {
            ControlState::Cancelled
        } else if state.paused {
            ControlState::Paused
        } else {
            ControlState::Running
        }
    }

    /// Blocks while paused until resumed or cancelled; returns `false` if cancelled.
    fn wait_until_resumed(&self) -> bool {
        let (lock, cvar) = &*self.0;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while state.paused && !state.cancelled {
            state = cvar.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        !state.cancelled
    }
}

/// The text of `error` as the system words it, in the user's language, without the
/// error number Rust adds.
pub fn describe(error: &io::Error) -> String {
    let text = error.to_string();
    match text.rsplit_once(" (os error ") {
        Some((said, _)) => said.to_owned(),
        None => text,
    }
}

/// Runs `kind` to its end, telling `tx` how it goes.
pub fn execute(
    id: JobId,
    kind: &JobKind,
    cancel: CancelToken,
    tx: async_channel::Sender<JobEvent>,
    create_dest_dirs: bool,
) {
    let mut run = Run::new(
        id,
        kind.description(),
        kind.is_pausable(),
        cancel,
        tx,
        create_dest_dirs,
    );
    run.report(true);
    let result = run.run(kind);
    let (status, failure) = match result {
        Ok(()) => (JobStatus::Done, None),
        Err(Fail::Cancelled) => (JobStatus::Cancelled, None),
        Err(Fail::Failed(message)) => (JobStatus::Failed, Some(message)),
    };
    let mut snapshot = run.snapshot(status);
    match status {
        JobStatus::Done => snapshot.fraction = 1.0,
        JobStatus::Cancelled => snapshot.detail = tr!("cancelled"),
        JobStatus::Failed => snapshot.detail = tr!("failed"),
        JobStatus::Running | JobStatus::Waiting | JobStatus::Paused => {}
    }
    // The window may be gone, and the job with it.
    let _ = run.tx.send_blocking(JobEvent::Finished {
        snapshot,
        failure,
        outcome: std::mem::take(&mut run.outcome),
    });
}

/// A job as it runs: how far it is, what it did, and what it was told to do for the rest.
pub(super) struct Run {
    id: JobId,
    description: String,
    pausable: bool,
    cancel: CancelToken,
    tx: async_channel::Sender<JobEvent>,
    pub(super) files_done: u64,
    pub(super) files_total: u64,
    pub(super) bytes_done: u64,
    pub(super) bytes_total: u64,
    /// Whether the counting pass ran: a move that is only renames skips it, and then the
    /// job is measured in items and a folder that turns out to need a walk after all is
    /// counted where it is met.
    counted: bool,
    /// What the counting pass found in each folder: (items, bytes), the folder itself
    /// among the items. A folder that moves by a rename is that much done at once.
    weights: HashMap<PathBuf, (u64, u64)>,
    pub(super) outcome: Outcome,
    apply_all: Option<Resolution>,
    /// When the work itself began, for speed and time left; moved on by the time a
    /// question was on screen or the job was paused.
    started: Instant,
    last_report: Option<Instant>,
    /// What it is doing, in place of how far it is, where that says more.
    detail: Option<String>,
    /// Whether `Transfer` creates missing destination folders (used when undoing or redoing
    /// a merged move whose source folder was removed).
    create_dest_dirs: bool,
    /// Reusable userspace scratch buffer when `copy_file_range` falls back to read/write.
    copy_buf: Vec<u8>,
    pacing: PacingState,
    #[cfg(test)]
    on_chunk: Option<Box<dyn FnMut(u64) + Send>>,
}

struct DeferredMove {
    src_path: PathBuf,
    dest_path: PathBuf,
    dest_dir: PathBuf,
}

struct PacingState {
    dev_cache: HashMap<u64, bool>,
    range_supported: bool,
    touched_dirs: HashMap<u64, PathBuf>,
    dirty_small_bytes: u64,
    dirty_small_files: u64,
    last_small_sync: Instant,
    deferred_moves: Vec<DeferredMove>,
    syncing_final: bool,
    #[cfg(test)]
    forced: Option<bool>,
    #[cfg(test)]
    force_cross_dev: bool,
    #[cfg(test)]
    syncfs_calls: u64,
    #[cfg(test)]
    range_waits: u64,
    #[cfg(test)]
    direct_syncs: u64,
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
    fn should_checkpoint_small(&self) -> bool {
        self.dirty_small_bytes >= sync_pace::SMALL_FILE_SYNC_BYTES
            || self.dirty_small_files >= sync_pace::SMALL_FILE_SYNC_FILES
            || (self.dirty_small_files > 0
                && self.last_small_sync.elapsed() >= sync_pace::SMALL_FILE_SYNC_INTERVAL)
    }

    fn reset_small_budget(&mut self) -> u64 {
        let flushed = self.dirty_small_bytes;
        self.dirty_small_bytes = 0;
        self.dirty_small_files = 0;
        self.last_small_sync = Instant::now();
        flushed
    }
}

impl Run {
    fn new(
        id: JobId,
        description: String,
        pausable: bool,
        cancel: CancelToken,
        tx: async_channel::Sender<JobEvent>,
        create_dest_dirs: bool,
    ) -> Self {
        Self {
            id,
            description,
            pausable,
            cancel,
            tx,
            files_done: 0,
            files_total: 0,
            bytes_done: 0,
            bytes_total: 0,
            counted: false,
            weights: HashMap::new(),
            outcome: Outcome::default(),
            apply_all: None,
            started: Instant::now(),
            last_report: None,
            detail: None,
            create_dest_dirs,
            copy_buf: Vec::new(),
            pacing: PacingState::default(),
            #[cfg(test)]
            on_chunk: None,
        }
    }

    /// Marks `dir` for end-of-job syncing when it sits on a removable filesystem.
    pub(super) fn note_dest_dir(&mut self, dir: &Path) {
        if let Ok(fd) = rustix::fs::open(
            dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            let _ = self.is_paced_dir(fd.as_fd(), dir);
        }
    }

    fn is_paced_dir(&mut self, fd: BorrowedFd<'_>, dir_path: &Path) -> bool {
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

    fn pace_chunk(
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

    fn checkpoint_small_copies(&mut self, dest_parent: BorrowedFd<'_>) -> io::Result<()> {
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

    fn flush_deferred_moves(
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

    fn finalize_removable_mounts(&mut self) -> Res<()> {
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

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub(super) fn check(&self) -> Res<()> {
        if self.is_cancelled() {
            Err(Fail::Cancelled)
        } else {
            Ok(())
        }
    }

    pub(super) fn check_pause_or_cancel(&mut self) -> Res<()> {
        if !self.pausable {
            return self.check();
        }
        match self.cancel.state() {
            ControlState::Cancelled => return Err(Fail::Cancelled),
            ControlState::Running => return Ok(()),
            ControlState::Paused => {}
        }
        let since = Instant::now();
        let paused = self.snapshot(JobStatus::Paused);
        self.last_report = Some(since);
        let _ = self.tx.send_blocking(JobEvent::Progress(paused));
        if !self.cancel.wait_until_resumed() {
            return Err(Fail::Cancelled);
        }
        self.started += since.elapsed();
        self.report(true);
        Ok(())
    }

    /// Counting is over; the clock for speed and time left starts now.
    pub(super) fn start_clock(&mut self) {
        self.started = Instant::now();
        self.report(true);
    }

    pub(super) fn set_detail(&mut self, detail: Option<String>) {
        self.detail = detail;
        self.report(true);
    }

    fn paused_detail(&self, bytes_total: u64, files_total: u64) -> String {
        if bytes_total > 0 {
            let done = tr!(
                "done-of-total",
                done = crate::prefs::size(self.bytes_done),
                total = crate::prefs::size(bytes_total)
            );
            format!("{done} · {}", tr!("paused"))
        } else if self.files_done > 0 && files_total > 0 {
            let done = tr!(
                "done-of-total-file",
                done = self.files_done,
                total = files_total
            );
            format!("{done} · {}", tr!("paused"))
        } else {
            tr!("paused")
        }
    }

    fn detail_for(&self, status: JobStatus, bytes_total: u64, files_total: u64) -> String {
        if status == JobStatus::Paused {
            return self.paused_detail(bytes_total, files_total);
        }
        if let Some(detail) = &self.detail {
            return detail.clone();
        }
        if bytes_total == 0 {
            return tr!(
                "done-of-total-file",
                done = self.files_done,
                total = files_total
            );
        }
        let done = self.bytes_done;
        let elapsed = self.started.elapsed().as_secs_f64();
        let detail = tr!(
            "done-of-total",
            done = crate::prefs::size(done),
            total = crate::prefs::size(bytes_total)
        );
        // A rate needs a second of history before it means anything.
        if done == 0 || done >= bytes_total || elapsed < 1.0 {
            return detail;
        }
        #[expect(clippy::cast_precision_loss, reason = "a rate to show")]
        let rate = done as f64 / elapsed;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "seconds left, rounded up, from a positive rate"
        )]
        let left = ((bytes_total - done) as f64 / rate).ceil() as u64;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a positive rate in bytes"
        )]
        let rate = rate as u64;
        tr!(
            "done-time-left-rate-s",
            done = detail,
            time = crate::ops::job::time_left(left),
            rate = crate::prefs::size(rate)
        )
    }

    fn snapshot(&self, status: JobStatus) -> JobSnapshot {
        // Whatever the counting pass missed, an item that grew while it waited or a size
        // the filesystem does not give, is part of the total by the time it is gone past.
        // A job counted in items keeps to items, however many bytes went by on the way.
        let bytes_total = match self.bytes_total {
            0 => 0,
            total => total.max(self.bytes_done),
        };
        let files_total = self.files_total.max(self.files_done);
        #[expect(clippy::cast_precision_loss, reason = "a share for a progress bar")]
        let fraction = if bytes_total > 0 {
            self.bytes_done as f64 / bytes_total as f64
        } else if files_total > 0 {
            self.files_done as f64 / files_total as f64
        } else {
            0.0
        };
        let fraction = if self.pacing.syncing_final && status == JobStatus::Running {
            fraction.clamp(0.0, 0.99)
        } else {
            fraction.clamp(0.0, 1.0)
        };
        let detail = self.detail_for(status, bytes_total, files_total);
        JobSnapshot {
            id: self.id,
            description: self.description.clone(),
            detail,
            fraction,
            status,
            pausable: self.pausable,
        }
    }

    /// Tells how far it is, at most about fifteen times a second unless `force`d.
    pub(super) fn report(&mut self, force: bool) {
        let now = Instant::now();
        if !force
            && self
                .last_report
                .is_some_and(|last| now - last < REPORT_EVERY)
        {
            return;
        }
        self.last_report = Some(now);
        let snapshot = self.snapshot(JobStatus::Running);
        let _ = self.tx.send_blocking(JobEvent::Progress(snapshot));
    }

    /// Progress of the counting pass that comes before a transfer or a delete.
    fn report_counting(&mut self, files: u64) {
        let now = Instant::now();
        if self
            .last_report
            .is_some_and(|last| now - last < REPORT_EVERY)
        {
            return;
        }
        self.last_report = Some(now);
        let mut snapshot = self.snapshot(JobStatus::Running);
        snapshot.detail = tr!("preparing-count-file", count = files);
        let _ = self.tx.send_blocking(JobEvent::Progress(snapshot));
    }

    /// Asks the window `make`'s question and waits for the answer: None once the job is
    /// stopped or the question is dropped. The clock stops meanwhile: an operation someone
    /// left a question of open over lunch would otherwise have a rate of nothing and hours
    /// left for the rest of its run.
    pub(super) fn ask<T>(&mut self, make: impl FnOnce(mpsc::Sender<T>) -> Question) -> Option<T> {
        let (reply, answer) = mpsc::channel();
        let mut waiting = self.snapshot(JobStatus::Waiting);
        waiting.detail = tr!("waiting-for-your-answer");
        let _ = self.tx.send_blocking(JobEvent::Progress(waiting));
        let asked = Asked {
            id: self.id,
            question: make(reply),
        };
        if self.tx.send_blocking(JobEvent::Asked(asked)).is_err() {
            return None;
        }
        let since = Instant::now();
        let answered = loop {
            match answer.recv_timeout(Duration::from_millis(100)) {
                Ok(answer) => break Some(answer),
                Err(mpsc::RecvTimeoutError::Timeout) if !self.is_cancelled() => {}
                Err(_) => break None,
            }
        };
        self.started += since.elapsed();
        self.report(true);
        answered
    }

    /// What to do about `error` while `verb` was being done to `file`.
    fn ask_about(&mut self, verb: Verb, file: &Path, error: &io::Error) -> ErrorChoice {
        let (file, message) = (file.to_owned(), describe(error));
        self.ask(|reply| Question::Error {
            verb,
            file,
            message,
            reply,
        })
        .unwrap_or(ErrorChoice::Cancel)
    }

    fn run(&mut self, kind: &JobKind) -> Res<()> {
        match kind {
            JobKind::Transfer { pairs, is_move } => self.transfer(pairs, *is_move)?,
            JobKind::Trash { files } => self.trash(files)?,
            JobKind::Delete { files } => {
                let gone = self.delete_all(files)?;
                self.outcome.deleted.extend(gone);
            }
            JobKind::Rename { renames } => self.rename_all(renames)?,
            JobKind::CreateFolder { parent, name } => self.create_folder(parent, name)?,
            JobKind::NewFolderWith {
                parent,
                name: folder,
                files,
            } => self.new_folder_with(parent, folder, files)?,
            JobKind::Unfold { folder, pairs } => self.unfold(folder, pairs)?,
            JobKind::SetPermissions {
                folder,
                files,
                folders,
            } => self.apply_permissions(folder, *files, *folders)?,
            JobKind::CreateFile {
                parent,
                name,
                template,
            } => {
                valid_entry_name(name).map_err(|e| Fail::Failed(describe(&e)))?;
                let file = parent.join(name);
                create_file(&file, template.as_deref()).map_err(|e| Fail::Failed(describe(&e)))?;
                self.note_dest_dir(parent);
                self.outcome.created.push(file);
            }
            JobKind::SaveImage {
                parent,
                image,
                extension,
            } => self.save_image(parent, image, extension)?,
            JobKind::Extract { archives, dest } => {
                self.files_total = archives.len() as u64;
                super::archive::extract(self, archives, dest)?;
            }
            JobKind::Compress {
                files,
                dest,
                file_name,
                password,
            } => super::archive::compress(self, files, dest, file_name, password.as_ref())?,
            JobKind::Link { files, dest } => self.create_links(files, dest)?,
            JobKind::Restore { pairs } => self.restore(pairs)?,
        }
        self.finalize_removable_mounts()?;
        self.report(true);
        Ok(())
    }

    fn create_folder(&mut self, parent: &Path, folder: &str) -> Res<()> {
        valid_entry_name(folder).map_err(|e| Fail::Failed(describe(&e)))?;
        let dir = parent.join(folder);
        fs::create_dir(&dir).map_err(|e| Fail::Failed(describe(&e)))?;
        self.note_dest_dir(parent);
        self.outcome.created.push(dir);
        Ok(())
    }

    fn new_folder_with(&mut self, parent: &Path, folder: &str, files: &[PathBuf]) -> Res<()> {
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

    fn unfold(&mut self, folder: &Path, pairs: &[(PathBuf, PathBuf)]) -> Res<()> {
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

    fn apply_permissions(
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

    fn save_image(&mut self, parent: &Path, image: &[u8], extension: &str) -> Res<()> {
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

    fn create_links(&mut self, files: &[PathBuf], dest: &Path) -> Res<()> {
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

    fn transfer(&mut self, pairs: &[(PathBuf, PathBuf)], is_move: bool) -> Res<()> {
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

    fn trash(&mut self, files: &[PathBuf]) -> Res<()> {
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

    fn restore(&mut self, pairs: &[(PathBuf, PathBuf)]) -> Res<()> {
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

    /// The first counting pass: total files and bytes, so progress means something.
    /// What cannot be read is left out.
    fn count(&mut self, files: &[PathBuf]) -> Res<()> {
        let (mut items, mut bytes) = (0, 0);
        for file in files {
            self.check_pause_or_cancel()?;
            self.count_one(file, &mut items, &mut bytes)?;
        }
        self.files_total = items;
        self.bytes_total = bytes;
        self.counted = true;
        self.start_clock();
        Ok(())
    }

    fn count_one(&mut self, file: &Path, items: &mut u64, bytes: &mut u64) -> Res<()> {
        let Ok((parent, name)) = opened_parent(file) else {
            return Ok(());
        };
        self.count_at(parent.as_fd(), &name, file, items, bytes)
    }

    fn count_at(
        &mut self,
        parent: BorrowedFd<'_>,
        name: &OsStr,
        file: &Path,
        items: &mut u64,
        bytes: &mut u64,
    ) -> Res<()> {
        let Ok(stat) = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) else {
            return Ok(());
        };
        *items += 1;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
            *bytes += u64::try_from(stat.st_size).unwrap_or(0);
            return Ok(());
        }
        let Some(dir) = opened_folder(parent, name) else {
            return Ok(());
        };
        let before = (*items - 1, *bytes);
        for child in names_in(&dir) {
            self.check_pause_or_cancel()?;
            self.count_at(dir.as_fd(), &child, &file.join(&child), items, bytes)?;
            self.report_counting(*items);
        }
        self.weights
            .insert(file.to_owned(), (*items - before.0, *bytes - before.1));
        Ok(())
    }

    /// Sets the job `files_before` + `files` items and `bytes_before` + `bytes` on.
    fn settle(&mut self, (files_before, bytes_before): (u64, u64), (files, bytes): (u64, u64)) {
        self.files_done = files_before + files;
        self.credit(bytes_before + bytes);
        self.report(false);
    }

    /// A job that counted nothing is measured in items, and keeps no tally of bytes: they
    /// would have no total to be part of.
    fn credit(&mut self, bytes: u64) {
        if self.counted {
            self.bytes_done = bytes;
        }
    }

    /// Copies or moves `src` into `dest_dir` as `dest_name`: where it went, or None
    /// when it was passed over.
    fn transfer_one(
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

    fn ask_or_settle(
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

    fn transfer_non_dir_at(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        file_type: FileType,
        ctx: &TransferContext<'_>,
    ) -> Res<Attempt> {
        let verb = if ctx.is_move {
            Verb::Moving
        } else {
            Verb::Copying
        };
        let dest_dir_path = dest.path.parent().unwrap_or(dest.path);
        let paced = self.is_paced_dir(dest.parent, dest_dir_path);
        let replace = ReplaceTarget::from_taken(ctx.taken, ctx.taken_is_dir);
        let copied = if file_type == FileType::Symlink {
            copy_symlink_at(src.parent, src.name, dest.parent, dest.name, replace).map(|()| 0u64)
        } else if file_type == FileType::RegularFile {
            self.copy_file_at(
                src.parent,
                src.name,
                dest.parent,
                dest.name,
                ctx.stat,
                replace,
                ctx.before.1,
                paced,
                ctx.is_move,
            )
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                tr!("only-files-folders-and-links-can"),
            ))
        };
        match copied {
            Ok(copied_bytes) => self.finish_non_dir_copy(
                src,
                dest,
                file_type,
                ctx,
                verb,
                dest_dir_path,
                paced,
                copied_bytes,
            ),
            Err(_) if self.is_cancelled() => Err(Fail::Cancelled),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(Attempt::Retry {
                reset_overwrite: true,
            }),
            Err(e) => {
                self.credit(ctx.before.1);
                self.ask_or_settle(verb, src.path, &e, ctx.before, ctx.weight)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "completes a copied or moved entry using anchored descriptors and pacing flags"
    )]
    fn finish_non_dir_copy(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        file_type: FileType,
        ctx: &TransferContext<'_>,
        verb: Verb,
        dest_dir_path: &Path,
        paced: bool,
        copied_bytes: u64,
    ) -> Res<Attempt> {
        let small_paced = paced
            && file_type == FileType::RegularFile
            && copied_bytes < sync_pace::MOVE_DIRECT_SYNC_MIN;
        if small_paced {
            self.files_done = ctx.before.0 + ctx.weight.0;
            self.pacing.dirty_small_bytes =
                self.pacing.dirty_small_bytes.saturating_add(ctx.weight.1);
            self.pacing.dirty_small_files += 1;
            if ctx.is_move {
                self.pacing.deferred_moves.push(DeferredMove {
                    src_path: src.path.to_path_buf(),
                    dest_path: dest.path.to_path_buf(),
                    dest_dir: dest_dir_path.to_path_buf(),
                });
                return Ok(Attempt::Done(Some(Transferred {
                    path: dest.path.to_path_buf(),
                    replaced: ctx.taken,
                    merged_moves: None,
                    deferred_move: true,
                })));
            }
            if self.pacing.should_checkpoint_small() {
                self.checkpoint_small_copies(dest.parent)
                    .map_err(|e| Fail::Failed(describe(&e)))?;
            } else {
                self.report(false);
            }
        } else {
            self.settle(ctx.before, ctx.weight);
            if ctx.is_move && !self.remove_at_or_ask(verb, src.parent, src.name, src.path)? {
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

    /// Copies the regular file `src_name` in `src_parent` to `dest_name` in `dest_parent`
    /// using `NOFOLLOW` descriptors. Replacements are staged beside the destination and
    /// swapped in once complete so a failure leaves the existing destination intact.
    #[expect(
        clippy::too_many_arguments,
        reason = "anchored source and destination descriptors plus progress and pacing flags"
    )]
    fn copy_file_at(
        &mut self,
        src_parent: BorrowedFd<'_>,
        src_name: &OsStr,
        dest_parent: BorrowedFd<'_>,
        dest_name: &OsStr,
        stat: &Stat,
        replace: ReplaceTarget,
        bytes_before: u64,
        paced: bool,
        is_move: bool,
    ) -> io::Result<u64> {
        let input_fd = rustix::fs::openat(
            src_parent,
            src_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let input_stat = rustix::fs::fstat(&input_fd)?;
        if FileType::from_raw_mode(input_stat.st_mode) != FileType::RegularFile {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                tr!("only-files-folders-and-links-can"),
            ));
        }
        let mut input = File::from(input_fd);
        let target_name = if replace == ReplaceTarget::Fresh {
            dest_name.to_owned()
        } else {
            unique_temp_name(".spiral-copy")
        };
        let out_fd = rustix::fs::openat(
            dest_parent,
            &target_name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?;
        let mut out = File::from(out_fd);
        let written = (|| {
            let copied = self.copy_contents(&mut input, &mut out, bytes_before, paced)?;
            apply_copied_metadata(&input, &out, &input_stat)?;
            let _ = stat;
            if paced && is_move && copied >= sync_pace::MOVE_DIRECT_SYNC_MIN {
                rustix::fs::fdatasync(&out).map_err(io::Error::from)?;
                #[cfg(test)]
                {
                    self.pacing.direct_syncs += 1;
                }
            }
            close_checked(out)?;
            if replace != ReplaceTarget::Fresh {
                commit_temp_at(dest_parent, &target_name, dest_name, replace)?;
            }
            Ok(copied)
        })();
        if written.is_err() {
            let _ = rustix::fs::unlinkat(dest_parent, &target_name, AtFlags::empty());
        }
        written
    }

    /// Copies what `input` holds into `out`, in the kernel where it can (a clone on a
    /// filesystem that shares blocks, or a copy on the server for a network share), else
    /// through a buffer here.
    fn copy_contents(
        &mut self,
        input: &mut File,
        out: &mut File,
        bytes_before: u64,
        paced: bool,
    ) -> io::Result<u64> {
        let mut done = 0u64;
        let mut synced = 0u64;
        let mut in_kernel = true;
        let chunk_size = if paced {
            sync_pace::REMOVABLE_CHUNK
        } else {
            COPY_CHUNK
        };
        loop {
            if self.check_pause_or_cancel().is_err() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let moved = self.copy_chunk(input, out, &mut in_kernel, done, chunk_size)?;
            if moved == 0 {
                self.finish_paced_tail(out, done, synced, bytes_before, paced)?;
                return Ok(done);
            }
            let chunk_start = done;
            done += moved as u64;
            if paced {
                self.pace_chunk(out, chunk_start, done, &mut synced, bytes_before)?;
            } else {
                self.credit(bytes_before + done);
                self.report(false);
            }
            #[cfg(test)]
            if let Some(hook) = self.on_chunk.as_mut() {
                hook(done);
            }
        }
    }

    fn copy_chunk(
        &mut self,
        input: &mut File,
        out: &mut File,
        in_kernel: &mut bool,
        done: u64,
        chunk_size: usize,
    ) -> io::Result<usize> {
        loop {
            if *in_kernel {
                match rustix::fs::copy_file_range(&*input, None, &*out, None, chunk_size) {
                    Ok(0) if done == 0 => {
                        // Some pseudo-filesystems report 0 bytes from copy_file_range even
                        // when read() yields data; probe once through the buffer path.
                        *in_kernel = false;
                        continue;
                    }
                    Ok(moved) => return Ok(moved),
                    Err(rustix::io::Errno::INTR) => continue,
                    // Nothing has been copied yet where these come: the filesystems
                    // cannot do it between them, and the buffer takes over.
                    Err(
                        rustix::io::Errno::XDEV
                        | rustix::io::Errno::NOSYS
                        | rustix::io::Errno::INVAL
                        | rustix::io::Errno::OPNOTSUPP
                        | rustix::io::Errno::PERM,
                    ) if done == 0 => {
                        *in_kernel = false;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            if self.copy_buf.is_empty() {
                self.copy_buf.resize(1024 * 1024, 0);
            }
            let read = input.read(&mut self.copy_buf)?;
            out.write_all(&self.copy_buf[..read])?;
            return Ok(read);
        }
    }

    fn finish_paced_tail(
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

    /// Deletes every one of `files` with all they hold, counted first so there is a
    /// total to show: those gone afterwards. Unlinking a file takes the same time whatever
    /// it holds, so this one goes by items, not bytes.
    fn delete_all(&mut self, files: &[PathBuf]) -> Res<Vec<PathBuf>> {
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

    /// The folder `path` is in, open, and its name there, asking what to do when the
    /// folder cannot be opened: none when the answer was to pass it over.
    fn parent_or_ask(&mut self, verb: Verb, path: &Path) -> Res<Option<(OwnedFd, OsString)>> {
        loop {
            match opened_parent(path) {
                Ok(opened) => return Ok(Some(opened)),
                Err(e) => match self.ask_about(verb, path, &e) {
                    ErrorChoice::Skip => return Ok(None),
                    ErrorChoice::Retry => {}
                    ErrorChoice::Cancel => return Err(Fail::Cancelled),
                },
            }
        }
    }

    fn dir_or_ask(&mut self, verb: Verb, dir: &Path) -> Res<Option<OwnedFd>> {
        loop {
            match rustix::fs::open(
                dir,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                Ok(opened) => return Ok(Some(opened)),
                Err(e) => match self.ask_about(verb, dir, &io::Error::from(e)) {
                    ErrorChoice::Skip => return Ok(None),
                    ErrorChoice::Retry => {}
                    ErrorChoice::Cancel => return Err(Fail::Cancelled),
                },
            }
        }
    }

    /// Removes `name` in the folder `parent` is open on, `path`, a file, a link or an
    /// empty folder, asking what to do when it cannot be: false when the answer was to
    /// pass it over. One already gone counts as removed.
    fn remove_at_or_ask(
        &mut self,
        verb: Verb,
        parent: BorrowedFd<'_>,
        name: &OsStr,
        path: &Path,
    ) -> Res<bool> {
        loop {
            match remove_at(parent, name) {
                Ok(()) => return Ok(true),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
                Err(e) => match self.ask_about(verb, path, &e) {
                    ErrorChoice::Skip => return Ok(false),
                    ErrorChoice::Retry => {}
                    ErrorChoice::Cancel => return Err(Fail::Cancelled),
                },
            }
        }
    }

    /// Gives each file of `renames` its new name. A file whose name another of them takes
    /// steps aside first, under a name of its own, so names can be swapped and a run of
    /// numbers shifted along; one left there by a skip or a stop gets its old name back.
    fn rename_all(&mut self, renames: &[(PathBuf, String)]) -> Res<()> {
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

struct Anchored<'a> {
    parent: BorrowedFd<'a>,
    name: &'a OsStr,
    path: &'a Path,
}

struct TransferContext<'a> {
    stat: &'a Stat,
    taken: bool,
    taken_is_dir: bool,
    is_move: bool,
    before: (u64, u64),
    weight: (u64, u64),
}

struct Transferred {
    path: PathBuf,
    replaced: bool,
    merged_moves: Option<Vec<(PathBuf, PathBuf)>>,
    deferred_move: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplaceTarget {
    Fresh,
    OverFile,
    OverDir,
}

impl ReplaceTarget {
    const fn from_taken(taken: bool, taken_is_dir: bool) -> Self {
        if !taken {
            Self::Fresh
        } else if taken_is_dir {
            Self::OverDir
        } else {
            Self::OverFile
        }
    }
}

fn handle_range_write_outcome(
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

fn apply_copied_metadata(input: &File, out: &File, input_stat: &Stat) -> io::Result<()> {
    // Copy user xattrs while the output fd is still writable (0o600), before
    // applying a possibly read-only source mode.
    copy_xattrs(input, out);
    match rustix::fs::fchmod(out, Mode::from_raw_mode(input_stat.st_mode & 0o7777)) {
        Ok(())
        | Err(
            rustix::io::Errno::PERM
            | rustix::io::Errno::OPNOTSUPP
            | rustix::io::Errno::NOSYS
            | rustix::io::Errno::INVAL,
        ) => {}
        Err(err) => return Err(err.into()),
    }
    let _ = rustix::fs::futimens(out, &timestamps_of(input_stat));
    Ok(())
}

enum Attempt {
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

/// Files a batch rename moved out of the way, each under its temporary name with where it
/// was. What is still here when the job ends is put back.
#[derive(Default)]
struct Aside(Vec<(PathBuf, PathBuf)>);

impl Aside {
    fn put_back(&mut self) {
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

/// The folder `path` is in, open, and `path`'s name there: where a walk that follows no
/// link starts. The folder itself is where the user pointed, through a link or not.
fn opened_parent(path: &Path) -> io::Result<(OwnedFd, OsString)> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no name to open"))?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let dir = rustix::fs::open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    Ok((dir, name.to_owned()))
}

/// The folder `name` in the folder `parent` is open on, open to be listed, when it is a
/// folder: a link in its place is not followed.
fn opened_folder(parent: BorrowedFd<'_>, name: &OsStr) -> Option<OwnedFd> {
    rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .ok()
}

fn valid_entry_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid file name",
        ));
    }
    Ok(())
}

fn same_dir(a: Option<&Path>, b: &Path) -> bool {
    let Some(a) = a else {
        return false;
    };
    if a == b {
        return true;
    }
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
        _ => false,
    }
}

fn into_itself(src: &Path, dest_dir: &Path) -> bool {
    if dest_dir.starts_with(src) {
        return true;
    }
    if fs::symlink_metadata(src).is_ok_and(|meta| meta.is_dir())
        && let (Ok(canon_src), Ok(canon_dest)) = (fs::canonicalize(src), fs::canonicalize(dest_dir))
    {
        return canon_dest.starts_with(&canon_src);
    }
    false
}

/// The names in the folder `dir` is open on.
fn names_in(dir: &OwnedFd) -> Vec<OsString> {
    read_dir_names(dir).unwrap_or_default()
}

fn read_dir_names(dir: &OwnedFd) -> io::Result<Vec<OsString>> {
    let listing = rustix::fs::Dir::read_from(dir).map_err(io::Error::from)?;
    let mut out = Vec::new();
    for entry in listing {
        let entry = entry.map_err(io::Error::from)?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes()).to_owned();
        if name != "." && name != ".." {
            out.push(name);
        }
    }
    Ok(out)
}

/// Removes `name` in the folder `parent` is open on: a file, a link, or an empty folder.
fn remove_at(parent: BorrowedFd<'_>, name: &OsStr) -> io::Result<()> {
    use rustix::fs::AtFlags;
    match rustix::fs::unlinkat(parent, name, AtFlags::empty()) {
        // Some file systems say a folder is not theirs to unlink, as POSIX allows.
        Err(rustix::io::Errno::ISDIR | rustix::io::Errno::PERM)
            if rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|stat| {
                rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Directory
            }) =>
        {
            rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR)
        }
        removed => removed,
    }
    .map_err(io::Error::from)
}

/// Sets the mode of what `node`, opened as a path alone, is. A descriptor opened so has
/// no `fchmod`; its entry under /proc names the file it is and nothing else.
fn chmod_opened(node: &OwnedFd, mode: u32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    rustix::fs::chmod(
        format!("/proc/self/fd/{}", node.as_raw_fd()),
        rustix::fs::Mode::from_raw_mode(mode),
    )
    .map_err(io::Error::from)
}

/// Renames `from` to `to` where nothing is at `to`; one that is there is an error, never
/// replaced. A filesystem that cannot say so in the rename itself is asked first.
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rename_noreplace_at(
        rustix::fs::CWD,
        from.as_os_str(),
        rustix::fs::CWD,
        to.as_os_str(),
    )
}

fn rename_noreplace_at(
    from_dir: BorrowedFd<'_>,
    from_name: &OsStr,
    to_dir: BorrowedFd<'_>,
    to_name: &OsStr,
) -> io::Result<()> {
    use rustix::fs::{RenameFlags, renameat, renameat_with};
    match renameat_with(from_dir, from_name, to_dir, to_name, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::OPNOTSUPP) => {
            if rustix::fs::statat(to_dir, to_name, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
                Err(io::Error::from(io::ErrorKind::AlreadyExists))
            } else {
                renameat(from_dir, from_name, to_dir, to_name).map_err(io::Error::from)
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// Whether every pair would move by a rename: each source on the same filesystem as the
/// folder it goes to. Where that cannot be told, it is a transfer that has to be counted.
fn renames_only(pairs: &[(PathBuf, PathBuf)]) -> bool {
    let device = |path: &Path| fs::symlink_metadata(path).ok().map(|meta| meta.dev());
    pairs
        .iter()
        .all(|(src, dest_dir)| device(src).is_some() && device(src) == device(dest_dir))
}

fn unique_temp_name(prefix: &str) -> OsString {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    OsString::from(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

fn park_entry_at(parent: BorrowedFd<'_>, name: &OsStr) -> io::Result<OsString> {
    for _ in 0..64 {
        let parked = unique_temp_name(".spiral-replace");
        match rename_noreplace_at(parent, name, parent, &parked) {
            Ok(()) => return Ok(parked),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate temporary name",
    ))
}

fn restore_parked_at(parent: BorrowedFd<'_>, parked: &OsStr, dest_name: &OsStr) {
    if let Err(err) = rename_noreplace_at(parent, parked, parent, dest_name) {
        tracing::warn!(
            "cannot restore replaced entry {:?} to {:?}: {err}",
            parked,
            dest_name
        );
    }
}

fn remove_tree_best_effort_at(parent: BorrowedFd<'_>, name: &OsStr) {
    if let Some(dir) = opened_folder(parent, name) {
        for child in names_in(&dir) {
            remove_tree_best_effort_at(dir.as_fd(), &child);
        }
    }
    let _ = remove_at(parent, name);
}

fn commit_temp_at(
    dest_parent: BorrowedFd<'_>,
    temp: &OsStr,
    dest_name: &OsStr,
    replace: ReplaceTarget,
) -> io::Result<()> {
    match replace {
        ReplaceTarget::Fresh => Ok(()),
        ReplaceTarget::OverFile => {
            rustix::fs::renameat(dest_parent, temp, dest_parent, dest_name).map_err(io::Error::from)
        }
        ReplaceTarget::OverDir => {
            let parked = match park_entry_at(dest_parent, dest_name) {
                Ok(p) => Some(p),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            match rename_noreplace_at(dest_parent, temp, dest_parent, dest_name) {
                Ok(()) => {
                    if let Some(p) = parked {
                        remove_tree_best_effort_at(dest_parent, &p);
                    }
                    Ok(())
                }
                Err(e) => {
                    if let Some(p) = parked {
                        restore_parked_at(dest_parent, &p, dest_name);
                    }
                    Err(e)
                }
            }
        }
    }
}

/// Copies the symlink `src_name` in `src_parent` to `dest_name` in `dest_parent`
/// without following links at either end.
fn copy_symlink_at(
    src_parent: BorrowedFd<'_>,
    src_name: &OsStr,
    dest_parent: BorrowedFd<'_>,
    dest_name: &OsStr,
    replace: ReplaceTarget,
) -> io::Result<()> {
    let target = rustix::fs::readlinkat(src_parent, src_name, Vec::new())?;
    let target = OsStr::from_bytes(target.as_bytes());
    if replace == ReplaceTarget::Fresh {
        rustix::fs::symlinkat(target, dest_parent, dest_name).map_err(io::Error::from)
    } else {
        let temp = unique_temp_name(".spiral-link");
        rustix::fs::symlinkat(target, dest_parent, &temp)?;
        if let Err(err) = commit_temp_at(dest_parent, &temp, dest_name, replace) {
            let _ = rustix::fs::unlinkat(dest_parent, &temp, AtFlags::empty());
            return Err(err);
        }
        Ok(())
    }
}

fn timestamps_of(stat: &Stat) -> Timestamps {
    Timestamps {
        last_access: Timespec {
            tv_sec: stat.st_atime,
            tv_nsec: i64::try_from(stat.st_atime_nsec).unwrap_or(0),
        },
        last_modification: Timespec {
            tv_sec: stat.st_mtime,
            tv_nsec: i64::try_from(stat.st_mtime_nsec).unwrap_or(0),
        },
    }
}

/// Applies the mode and timestamps of `stat` directly to an open directory descriptor.
fn keep_metadata_fd(stat: &Stat, dir: BorrowedFd<'_>) {
    let _ = rustix::fs::fchmod(dir, Mode::from_raw_mode(stat.st_mode & 0o7777));
    let _ = rustix::fs::futimens(dir, &timestamps_of(stat));
}

/// The user's extended attributes of `from` given to `to`: tags, and where a download
/// came from. Those of the system's namespaces are not the user's to copy.
fn copy_xattrs(from: &File, to: &File) {
    let Some(names) = list_xattr_names(from) else {
        return;
    };
    let mut value = vec![0u8; 4096];
    for attr in names.split(|b| *b == 0).filter(|n| n.starts_with(b"user.")) {
        let Ok(attr) =
            std::ffi::CStr::from_bytes_with_nul(&[attr, b"\0"].concat()).map(ToOwned::to_owned)
        else {
            continue;
        };
        if let Some(read) = get_xattr_value(from, &attr, &mut value) {
            let _ =
                rustix::fs::fsetxattr(to, &attr, &value[..read], rustix::fs::XattrFlags::empty());
        }
    }
}

fn list_xattr_names(from: &File) -> Option<Vec<u8>> {
    let mut names = vec![0u8; 4096];
    match rustix::fs::flistxattr(from, &mut names) {
        Ok(len) => {
            names.truncate(len);
            Some(names)
        }
        Err(rustix::io::Errno::RANGE) => {
            let needed = rustix::fs::flistxattr(from, &mut [0u8; 0][..]).ok()?;
            let mut grown = vec![0u8; needed];
            let len = rustix::fs::flistxattr(from, &mut grown).ok()?;
            grown.truncate(len);
            Some(grown)
        }
        Err(_) => None,
    }
}

fn get_xattr_value(from: &File, attr: &std::ffi::CStr, buf: &mut Vec<u8>) -> Option<usize> {
    match rustix::fs::fgetxattr(from, attr, buf.as_mut_slice()) {
        Ok(read) => Some(read),
        Err(rustix::io::Errno::RANGE) => {
            let needed = rustix::fs::fgetxattr(from, attr, &mut [0u8; 0][..]).ok()?;
            buf.resize(needed, 0);
            rustix::fs::fgetxattr(from, attr, buf.as_mut_slice()).ok()
        }
        Err(_) => None,
    }
}

/// Closes an owned file descriptor and surfaces any `close(2)` error (such as
/// FUSE `flush` failures on remote mounts) that `File::drop` would discard.
#[expect(
    unsafe_code,
    reason = "explicit close(2) surfaces flush errors that File::drop discards"
)]
fn close_checked(file: File) -> io::Result<()> {
    use std::os::fd::IntoRawFd;
    // SAFETY: `into_raw_fd` transfers exclusive ownership of the open descriptor
    // to `close_raw_checked`, which closes it once.
    unsafe { close_raw_checked(file.into_raw_fd()) }
}

/// Closes `fd` once and returns any OS error without retrying on `EINTR`.
///
/// # Safety
/// `fd` must either be an invalid descriptor or an exclusively owned open
/// descriptor that will not be used again after this call.
#[expect(
    unsafe_code,
    reason = "close(2) is only reached through libc to preserve flush errors"
)]
unsafe fn close_raw_checked(fd: std::os::fd::RawFd) -> io::Result<()> {
    // SAFETY: caller upholds exclusive ownership of `fd`. On Linux `close(2)`
    // releases the descriptor even on `EINTR`, so retrying risks closing a reused fd.
    let rc = unsafe { libc::close(fd) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// An empty file at `file`, or one with what `template` holds. Templates are documents
/// to start from, so what the copy leaves is a file of its own: none of the source's times
/// or permissions follow it.
fn create_file(file: &Path, template: Option<&Path>) -> io::Result<()> {
    let mut out = File::create_new(file)?;
    let written = (|| {
        if let Some(template) = template {
            let mut input = File::open(template)?;
            io::copy(&mut input, &mut out)?;
        }
        close_checked(out)
    })();
    if written.is_err() {
        let _ = fs::remove_file(file);
    }
    written
}

/// Removes the trash's note of where `item`, now out of the trash, came from.
fn forget_trash_info(item: &Path) {
    let (Some(files), Some(item_name)) = (item.parent(), item.file_name()) else {
        return;
    };
    if files.file_name().is_none_or(|n| n != "files") {
        return;
    }
    if let Some(trash) = files.parent().filter(|trash| is_trash(trash)) {
        let mut info = item_name.to_os_string();
        info.push(".trashinfo");
        let _ = fs::remove_file(trash.join("info").join(info));
    }
}

/// Whether `dir` is a trash as the trash specification names them: the home trash, a
/// volume's `.Trash-UID`, or the user's folder in a volume's shared `.Trash`.
fn is_trash(dir: &Path) -> bool {
    let uid = rustix::process::getuid().as_raw().to_string();
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name == "Trash"
        || name.strip_prefix(".Trash-") == Some(uid.as_str())
        || (name == uid
            && dir
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n == ".Trash"))
}

/// Whether anything, a dangling link included, is at `path`.
fn taken(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The first of `candidates` for the numbers 1, 2, … that nothing in `dir` has.
fn first_free(dir: &Path, candidate: impl Fn(u32) -> String) -> String {
    for n in 1u32.. {
        let name = candidate(n);
        if !taken(&dir.join(&name)) {
            return name;
        }
    }
    candidate(1)
}

/// Name for a link to `file` in `dir`: the file's own name elsewhere, “Link to x”
/// beside it, then numbered until one is free.
fn unique_link_name(dir: &Path, file: &Path) -> String {
    let base = name(file);
    let beside = file.parent() == Some(dir);
    if !beside && !taken(&dir.join(&base)) {
        return base;
    }
    // Translators: name of a symbolic link, as in “Link to report.pdf”.
    let link_to = tr!("link-to-name", name = &base);
    first_free(dir, |n| {
        if n == 1 {
            link_to.clone()
        } else {
            format!("{link_to} ({n})")
        }
    })
}

/// “Pasted Image.png”, then numbered, the first one free in `dir`.
fn unique_image_name(dir: &Path, extension: &str) -> String {
    // Translators: file name given to an image pasted from the clipboard.
    let base = tr!("pasted-image");
    first_free(dir, |n| {
        if n == 1 {
            format!("{base}.{extension}")
        } else {
            format!("{base} ({n}).{extension}")
        }
    })
}

/// The extension a file of the picture type `mime` is named with, as
/// `jpg` for `image/jpeg`.
pub fn image_extension(mime: &str) -> String {
    let subtype = mime.split_once('/').map_or(mime, |(_, subtype)| subtype);
    let subtype = subtype.strip_prefix("x-").unwrap_or(subtype);
    match subtype {
        "jpeg" | "pjpeg" => "jpg".to_owned(),
        "svg+xml" => "svg".to_owned(),
        "tiff" => "tif".to_owned(),
        "icon" | "vnd.microsoft.icon" => "ico".to_owned(),
        other => other.to_owned(),
    }
}

/// “x.txt” -> “x (copy).txt”, “x (copy 2).txt”, …, the first one free in `dir`.
fn unique_copy_name(dir: &Path, original: &str) -> String {
    let (stem, ext) = match original.rfind('.').filter(|&i| i > 0) {
        Some(i) => (&original[..i], &original[i..]),
        None => (original, ""),
    };
    // Translators: goes into duplicate names, as in “report (copy).pdf”.
    let copy = tr!("copy");
    first_free(dir, |n| {
        if n == 1 {
            format!("{stem} ({copy}){ext}")
        } else {
            format!("{stem} ({copy} {n}){ext}")
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What keeps a walk from being led elsewhere: a folder put in place of by a link is
    /// not opened, and removing it removes the link.
    #[test]
    fn a_link_in_place_of_a_folder_is_not_walked_into_and_is_removed_itself() {
        let s = tempfile::tempdir().unwrap();
        let target = s.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("kept"), "kept").unwrap();
        std::os::unix::fs::symlink(&target, s.path().join("link")).unwrap();
        fs::create_dir(s.path().join("folder")).unwrap();
        let (parent, _) = opened_parent(&s.path().join("link")).unwrap();
        assert!(opened_folder(parent.as_fd(), OsStr::new("link")).is_none());
        let folder = opened_folder(parent.as_fd(), OsStr::new("folder")).unwrap();
        assert_eq!(names_in(&folder), Vec::<OsString>::new());
        remove_at(parent.as_fd(), OsStr::new("link")).unwrap();
        remove_at(parent.as_fd(), OsStr::new("folder")).unwrap();
        assert!(target.join("kept").exists());
        assert!(!s.path().join("folder").exists());
    }

    #[test]
    fn copying_a_tree_preserves_symlinks_without_following_targets() {
        let root = tempfile::tempdir().unwrap();
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();

        let src = root.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("plain.txt"), "hello").unwrap();
        std::os::unix::fs::symlink(&outside, src.join("dir_link")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), src.join("file_link")).unwrap();

        let dest_parent = root.path().join("dest");
        fs::create_dir(&dest_parent).unwrap();

        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(1),
            String::new(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        let copied = run
            .transfer_one(&src, &dest_parent, "src", false)
            .ok()
            .flatten()
            .unwrap()
            .path;

        assert_eq!(
            fs::read_to_string(copied.join("plain.txt")).unwrap(),
            "hello"
        );
        assert!(
            fs::symlink_metadata(copied.join("dir_link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(copied.join("dir_link")).unwrap(), outside);
        assert!(
            fs::symlink_metadata(copied.join("file_link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(copied.join("file_link")).unwrap(),
            outside.join("secret.txt")
        );
    }

    #[test]
    fn copy_file_at_refuses_to_follow_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        let secret = root.path().join("secret.txt");
        fs::write(&secret, "secret").unwrap();
        let link = root.path().join("link.txt");
        std::os::unix::fs::symlink(&secret, &link).unwrap();

        let dest_dir = root.path().join("dest");
        fs::create_dir(&dest_dir).unwrap();

        let (src_parent, src_name) = opened_parent(&link).unwrap();
        let dest_fd = rustix::fs::open(
            &dest_dir,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        let stat =
            rustix::fs::statat(src_parent.as_fd(), &src_name, AtFlags::SYMLINK_NOFOLLOW).unwrap();
        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(2),
            String::new(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        let err = run
            .copy_file_at(
                src_parent.as_fd(),
                &src_name,
                dest_fd.as_fd(),
                OsStr::new("out.txt"),
                &stat,
                ReplaceTarget::Fresh,
                0,
                false,
                false,
            )
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP));
        assert!(!dest_dir.join("out.txt").exists());
    }

    #[test]
    fn overwriting_a_directory_with_a_file_replaces_it_cleanly() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("note.txt");
        fs::write(&src, "replacement").unwrap();

        let dest_dir = root.path().join("dest");
        let existing_dir = dest_dir.join("note.txt");
        fs::create_dir_all(existing_dir.join("nested")).unwrap();
        fs::write(existing_dir.join("nested").join("old.txt"), "old").unwrap();

        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(3),
            String::new(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        run.apply_all = Some(Resolution::Replace);
        let written = run
            .transfer_one(&src, &dest_dir, "note.txt", false)
            .ok()
            .flatten()
            .unwrap()
            .path;
        assert!(written.is_file());
        assert_eq!(fs::read_to_string(&written).unwrap(), "replacement");
    }

    #[test]
    fn copying_a_read_only_file_preserves_user_xattrs() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("readonly.txt");
        fs::write(&src, "content").unwrap();
        if rustix::fs::setxattr(
            &src,
            "user.spiral.test",
            b"tagged",
            rustix::fs::XattrFlags::empty(),
        )
        .is_err()
        {
            return;
        }
        fs::set_permissions(&src, fs::Permissions::from_mode(0o444)).unwrap();
        let dest_dir = root.path().join("dest");
        fs::create_dir(&dest_dir).unwrap();

        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(4),
            String::new(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        let copied = run
            .transfer_one(&src, &dest_dir, "readonly.txt", false)
            .ok()
            .flatten()
            .unwrap()
            .path;
        let mut buf = [0u8; 32];
        let len = rustix::fs::getxattr(&copied, "user.spiral.test", &mut buf).unwrap();
        assert_eq!(&buf[..len], b"tagged");
    }

    #[test]
    fn symlink_destination_inside_source_is_detected_and_same_dir_symlink_matches() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("tree");
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let link_into = root.path().join("link-into");
        std::os::unix::fs::symlink(&sub, &link_into).unwrap();
        let link_parent = root.path().join("link-root");
        std::os::unix::fs::symlink(root.path(), &link_parent).unwrap();

        assert!(into_itself(&dir, &link_into));
        assert!(same_dir(dir.parent(), &link_parent));
    }

    #[test]
    fn invalid_entry_names_are_rejected_for_create_and_rename() {
        assert!(valid_entry_name("ok.txt").is_ok());
        for bad in ["", ".", "..", "a/b", "../x", "a\0b"] {
            assert!(valid_entry_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn close_checked_succeeds_on_valid_file_and_close_raw_checked_surfaces_ebadf() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("checked.txt");
        let mut file = File::create_new(&path).unwrap();
        file.write_all(b"payload").unwrap();
        close_checked(file).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "payload");

        #[expect(unsafe_code, reason = "tests close_raw_checked with invalid fd -1")]
        // SAFETY: `-1` is a guaranteed invalid file descriptor and cannot collide with live fds.
        let err = unsafe { close_raw_checked(-1) }.unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EBADF));
    }

    #[test]
    fn link_job_stops_when_cancelled() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("target.txt");
        let dest = root.path().join("dest");
        fs::write(&src, "hello").unwrap();
        fs::create_dir(&dest).unwrap();

        let cancel = CancelToken::default();
        cancel.cancel();
        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(JobId(5), String::new(), false, cancel, tx, false);
        let res = run.run(&JobKind::Link {
            files: vec![src],
            dest: dest.clone(),
        });
        assert!(matches!(res, Err(Fail::Cancelled)));
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn aside_put_back_falls_back_to_unique_name_when_original_taken() {
        let root = tempfile::tempdir().unwrap();
        let temp = root.path().join(".spiral-renaming-1-0-0");
        let old = root.path().join("photo.jpg");
        fs::write(&temp, "original-bytes").unwrap();
        fs::write(&old, "colliding-bytes").unwrap();

        let mut aside = Aside(vec![(temp.clone(), old.clone())]);
        aside.put_back();

        assert!(
            !temp.exists(),
            "stepped-aside file must not be abandoned under a hidden temporary name"
        );
        assert_eq!(fs::read_to_string(&old).unwrap(), "colliding-bytes");
        let restored: Vec<PathBuf> = fs::read_dir(root.path())
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p != &old)
            .collect();
        assert_eq!(restored.len(), 1);
        assert_eq!(fs::read_to_string(&restored[0]).unwrap(), "original-bytes");
    }

    #[test]
    fn restore_surfaces_parent_creation_failure_and_retries_creating_parent() {
        let root = tempfile::tempdir().unwrap();
        let item = root.path().join("trashed.txt");
        let blocker = root.path().join("not-a-dir");
        fs::write(&item, "payload").unwrap();
        fs::write(&blocker, "blocking file").unwrap();
        let original = blocker.join("sub/restored.txt");

        let blocker_to_clear = blocker.clone();
        let (tx, rx) = async_channel::unbounded();
        let responder = std::thread::spawn(move || {
            let mut asked_for_parent = false;
            while let Ok(ev) = rx.recv_blocking() {
                if let JobEvent::Asked(asked) = ev
                    && let Question::Error {
                        verb: Verb::Moving,
                        file,
                        reply,
                        ..
                    } = asked.question
                {
                    asked_for_parent = file == blocker_to_clear.join("sub");
                    // Remove the blocking file before retrying so create_dir_all succeeds.
                    fs::remove_file(&blocker_to_clear).unwrap();
                    let _ = reply.send(ErrorChoice::Retry);
                    break;
                }
            }
            asked_for_parent
        });

        let mut run = Run::new(
            JobId(6),
            String::new(),
            false,
            CancelToken::default(),
            tx,
            false,
        );
        assert!(run.restore(&[(item.clone(), original.clone())]).is_ok());
        drop(run);
        assert!(
            responder.join().unwrap(),
            "restore must prompt about parent directory creation error"
        );
        assert_eq!(fs::read_to_string(&original).unwrap(), "payload");
    }

    #[test]
    fn copy_contents_reuses_single_buffer_across_multiple_files() {
        let root = tempfile::tempdir().unwrap();
        let expected = fs::read("/proc/self/comm").unwrap();
        assert_ne!(expected, Vec::<u8>::new());

        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(7),
            String::new(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        assert_eq!(run.copy_buf, Vec::<u8>::new());

        let first = root.path().join("first");
        let mut src1 = File::open("/proc/self/comm").unwrap();
        let mut dst1 = File::create(&first).unwrap();
        run.copy_contents(&mut src1, &mut dst1, 0, false).unwrap();
        assert_eq!(fs::read(&first).unwrap(), expected);
        assert_eq!(run.copy_buf.len(), 1024 * 1024);
        let buf_ptr = run.copy_buf.as_ptr();

        let second = root.path().join("second");
        let mut src2 = File::open("/proc/self/comm").unwrap();
        let mut dst2 = File::create(&second).unwrap();
        run.copy_contents(&mut src2, &mut dst2, expected.len() as u64, false)
            .unwrap();
        assert_eq!(fs::read(&second).unwrap(), expected);
        assert_eq!(
            run.copy_buf.as_ptr(),
            buf_ptr,
            "second fallback copy must reuse the existing 1 MiB buffer"
        );
    }

    fn wait_for_status(rx: &async_channel::Receiver<JobEvent>, wanted: JobStatus) -> JobSnapshot {
        loop {
            match rx.recv_blocking().unwrap() {
                JobEvent::Progress(snap) if snap.status == wanted => return snap,
                JobEvent::Progress(_) => {}
                other => panic!("unexpected event while waiting for {wanted:?}: {other:?}"),
            }
        }
    }

    struct PausedCopyRun {
        cancel: CancelToken,
        rx: async_channel::Receiver<JobEvent>,
        worker: std::thread::JoinHandle<(Res<()>, Duration)>,
    }

    fn spawn_pause_after_first_chunk(id: JobId, src: PathBuf, dest_dir: PathBuf) -> PausedCopyRun {
        let cancel = CancelToken::default();
        let pause_token = cancel.clone();
        let paused_once = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = async_channel::unbounded();
        let worker_cancel = cancel.clone();
        let worker = std::thread::spawn(move || {
            let mut run = Run::new(id, "Copying file".into(), true, worker_cancel, tx, false);
            run.on_chunk = Some(Box::new(move |_| {
                if !paused_once.swap(true, Ordering::SeqCst) {
                    pause_token.pause();
                }
            }));
            let res = run.transfer(&[(src, dest_dir)], false);
            (res, run.started.elapsed())
        });
        PausedCopyRun { cancel, rx, worker }
    }

    #[test]
    fn multi_chunk_copy_pauses_blocks_progress_resumes_identically_and_excludes_pause_from_clock() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("payload.bin");
        let dest_dir = root.path().join("dest");
        fs::create_dir(&dest_dir).unwrap();

        let payload: Vec<u8> = (0..(COPY_CHUNK * 3))
            .map(|i| ((i.wrapping_mul(31) ^ (i >> 8)) & 0xff) as u8)
            .collect();
        fs::write(&src, &payload).unwrap();

        let run = spawn_pause_after_first_chunk(JobId(10), src, dest_dir.clone());
        let paused = wait_for_status(&run.rx, JobStatus::Paused);
        assert!(paused.pausable);
        assert!(paused.fraction > 0.0 && paused.fraction < 1.0);
        assert!(paused.detail.contains(&tr!("paused")));
        assert!(!paused.detail.contains("/s"));

        let dest_file = dest_dir.join("payload.bin");
        assert_eq!(fs::metadata(&dest_file).unwrap().len(), COPY_CHUNK as u64);

        let pause_sleep = Duration::from_millis(250);
        std::thread::sleep(pause_sleep);
        assert!(run.rx.try_recv().is_err());
        assert_eq!(fs::metadata(&dest_file).unwrap().len(), COPY_CHUNK as u64);

        run.cancel.resume();
        assert!(wait_for_status(&run.rx, JobStatus::Running).pausable);
        let (res, effective_elapsed) = run.worker.join().unwrap();
        assert!(res.is_ok());
        assert_eq!(fs::read(&dest_file).unwrap(), payload);
        assert!(effective_elapsed < pause_sleep);
    }

    #[test]
    fn cancelling_a_paused_copy_wakes_immediately_and_removes_partial_file() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("big.bin");
        let dest_dir = root.path().join("dest");
        fs::create_dir(&dest_dir).unwrap();
        fs::write(&src, vec![0xABu8; COPY_CHUNK * 3]).unwrap();

        let run = spawn_pause_after_first_chunk(JobId(11), src, dest_dir.clone());
        let _ = wait_for_status(&run.rx, JobStatus::Paused);
        assert!(dest_dir.join("big.bin").exists());

        let cancel_at = Instant::now();
        run.cancel.cancel();
        let (res, _) = run.worker.join().unwrap();
        assert!(matches!(res, Err(Fail::Cancelled)));
        assert!(cancel_at.elapsed() < Duration::from_millis(500));
        assert_eq!(fs::read_dir(&dest_dir).unwrap().count(), 0);
    }

    #[test]
    fn paced_large_copy_credits_after_range_waits_and_emits_syncing_phase() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("iso.bin");
        let dest_dir = root.path().join("usb");
        fs::create_dir(&dest_dir).unwrap();
        let payload = vec![0x3Cu8; sync_pace::REMOVABLE_CHUNK * 3];
        fs::write(&src, &payload).unwrap();

        let (tx, rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(20),
            "Copying iso.bin".into(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        run.pacing.forced = Some(true);
        let mut chunk_bytes = Vec::new();
        run.on_chunk = Some(Box::new({
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen_ref = std::sync::Arc::clone(&seen);
            chunk_bytes.push(seen);
            move |done| seen_ref.lock().unwrap().push(done)
        }));
        let kind = JobKind::Transfer {
            pairs: vec![(src, dest_dir.clone())],
            is_move: false,
        };
        assert!(run.run(&kind).is_ok());
        assert!(run.pacing.range_waits >= 2, "expected sliding-window waits");
        assert_eq!(run.pacing.syncfs_calls, 1, "expected end-of-job syncfs");
        assert_eq!(run.pacing.direct_syncs, 0);
        assert_eq!(
            chunk_bytes[0].lock().unwrap().as_slice(),
            &[
                sync_pace::REMOVABLE_CHUNK as u64,
                (sync_pace::REMOVABLE_CHUNK * 2) as u64,
                (sync_pace::REMOVABLE_CHUNK * 3) as u64,
            ]
        );
        assert_eq!(fs::read(dest_dir.join("iso.bin")).unwrap(), payload);

        let mut saw_syncing = false;
        while let Ok(ev) = rx.try_recv() {
            if let JobEvent::Progress(snap) = ev
                && snap.detail == tr!("syncing-to-drive")
            {
                saw_syncing = true;
                assert!(snap.fraction <= 0.99, "syncing phase must not show 100%");
            }
        }
        assert!(saw_syncing, "removable transfer must emit syncing phase");
    }

    #[test]
    fn unpaced_copy_skips_range_waits_and_syncing_phase() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("local.bin");
        let dest_dir = root.path().join("local-dest");
        fs::create_dir(&dest_dir).unwrap();
        fs::write(&src, vec![0x11u8; sync_pace::REMOVABLE_CHUNK * 2]).unwrap();

        let (tx, rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(21),
            "Copying local.bin".into(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        run.pacing.forced = Some(false);
        let kind = JobKind::Transfer {
            pairs: vec![(src, dest_dir)],
            is_move: false,
        };
        assert!(run.run(&kind).is_ok());
        assert_eq!(run.pacing.range_waits, 0);
        assert_eq!(run.pacing.syncfs_calls, 0);
        while let Ok(ev) = rx.try_recv() {
            if let JobEvent::Progress(snap) = ev {
                assert_ne!(snap.detail, tr!("syncing-to-drive"));
            }
        }
    }

    #[test]
    fn paced_cross_device_move_uses_fdatasync_for_large_and_batched_syncfs_for_small_files() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = root.path().join("src-tree");
        let dest_dir = root.path().join("usb");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dest_dir).unwrap();

        let big_src = root.path().join("movie.bin");
        let big_payload = vec![0x7Au8; sync_pace::MOVE_DIRECT_SYNC_MIN as usize];
        fs::write(&big_src, &big_payload).unwrap();
        for idx in 0..5 {
            fs::write(
                src_dir.join(format!("note-{idx}.txt")),
                format!("note {idx}"),
            )
            .unwrap();
        }

        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(22),
            "Moving to USB".into(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        run.pacing.forced = Some(true);
        run.pacing.force_cross_dev = true;
        let kind = JobKind::Transfer {
            pairs: vec![
                (big_src.clone(), dest_dir.clone()),
                (src_dir.clone(), dest_dir.clone()),
            ],
            is_move: true,
        };
        assert!(run.run(&kind).is_ok());
        assert!(!big_src.exists(), "large source removed after fdatasync");
        assert!(
            !src_dir.exists(),
            "small-file source folder removed after syncfs"
        );
        assert_eq!(fs::read(dest_dir.join("movie.bin")).unwrap(), big_payload);
        for idx in 0..5 {
            assert_eq!(
                fs::read_to_string(dest_dir.join(format!("src-tree/note-{idx}.txt"))).unwrap(),
                format!("note {idx}")
            );
        }
        assert_eq!(run.pacing.direct_syncs, 1, "large move uses fdatasync");
        assert!(
            run.pacing.syncfs_calls >= 2,
            "small-file dir move uses batched syncfs before unlink plus finalization"
        );
        assert_eq!(run.outcome.moved.len(), 2);
    }

    #[test]
    fn paced_small_file_batch_checkpoints_on_count_and_top_level_small_move_syncs_before_unlink() {
        let root = tempfile::tempdir().unwrap();
        let src_dir = root.path().join("many");
        let dest_dir = root.path().join("usb");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dest_dir).unwrap();
        for idx in 0..(sync_pace::SMALL_FILE_SYNC_FILES + 4) {
            fs::write(src_dir.join(format!("f{idx:03}.txt")), "tiny").unwrap();
        }

        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(23),
            "Copying small files".into(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        run.pacing.forced = Some(true);
        let kind = JobKind::Transfer {
            pairs: vec![(src_dir, dest_dir.clone())],
            is_move: false,
        };
        assert!(run.run(&kind).is_ok());
        assert!(
            run.pacing.syncfs_calls >= 2,
            "exceeding small-file count threshold must checkpoint mid-batch plus finalize"
        );

        let top_src = root.path().join("solo.txt");
        fs::write(&top_src, "hello").unwrap();
        let (tx2, _rx2) = async_channel::unbounded();
        let mut move_run = Run::new(
            JobId(24),
            "Moving solo.txt".into(),
            true,
            CancelToken::default(),
            tx2,
            false,
        );
        move_run.pacing.forced = Some(true);
        move_run.pacing.force_cross_dev = true;
        let move_kind = JobKind::Transfer {
            pairs: vec![(top_src.clone(), dest_dir.clone())],
            is_move: true,
        };
        assert!(move_run.run(&move_kind).is_ok());
        assert!(!top_src.exists());
        assert_eq!(
            fs::read_to_string(dest_dir.join("solo.txt")).unwrap(),
            "hello"
        );
        assert_eq!(move_run.outcome.moved.len(), 1);
        assert!(move_run.pacing.syncfs_calls >= 2);
    }

    #[test]
    fn finish_paced_tail_clears_range_supported_when_range_write_is_unsupported() {
        let (_read_end, write_end) = rustix::pipe::pipe().unwrap();
        let pipe_file = File::from(write_end);
        let (tx, _rx) = async_channel::unbounded();
        let mut run = Run::new(
            JobId(25),
            "Copying small.txt".into(),
            true,
            CancelToken::default(),
            tx,
            false,
        );
        assert!(run.pacing.range_supported);
        run.finish_paced_tail(&pipe_file, 4096, 0, 0, true).unwrap();
        assert!(
            !run.pacing.range_supported,
            "ESPIPE from sync_file_range_write on small tail must disable range_supported"
        );

        let mut supported = true;
        let err = handle_range_write_outcome(
            Err(io::Error::from_raw_os_error(libc::EIO)),
            &mut supported,
        )
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EIO));
        assert!(
            supported,
            "real I/O errors must propagate without clearing support flag"
        );
    }
}
