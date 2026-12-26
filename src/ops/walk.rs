//! The I/O of a job, on a thread of its own: counting, copying and moving trees, trash,
//! delete, rename, create, restore, permissions and links. Questions go to the window and
//! the thread waits for their answers; the indexes of tags, favorites and bookmarks are
//! the window's to update from what the job reports it did.

mod file_copy;
mod fs_ops;
mod operations;
mod pacing;
mod transfer;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
#[cfg(test)]
use std::fs::{self, File};
use std::io;
#[cfg(test)]
use std::io::Write;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

#[cfg(test)]
use std::sync::atomic::Ordering;

use rustix::fs::{AtFlags, FileType, Mode, OFlags};

use crate::ops::job::{JobId, JobKind, JobSnapshot, JobStatus, Outcome, Resolution};
use crate::ops::question::{Asked, ErrorChoice, Question, Verb};
#[cfg(test)]
use crate::ops::sync_pace;
use crate::tr;

#[cfg(test)]
use file_copy::ReplaceTarget;
#[cfg(test)]
use fs_ops::{close_checked, close_raw_checked, into_itself, same_dir};
use fs_ops::{create_file, names_in, opened_folder, opened_parent, remove_at, valid_entry_name};
#[cfg(test)]
use operations::Aside;
use pacing::PacingState;
#[cfg(test)]
use pacing::handle_range_write_outcome;

pub use fs_ops::image_extension;
pub(crate) use fs_ops::{remove_tree_writable, rename_noreplace};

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
            JobKind::EmptyTrash { folders } => self.empty_trash(folders.as_deref())?,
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
}

#[cfg(test)]
mod tests;
