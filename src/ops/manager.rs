//! Runs jobs on threads of their own, keeps what the window shows of them, and holds the
//! one undo and the one redo, each worked out from what a job actually did.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::ops::job::{JobId, JobKind, JobSnapshot, JobStatus, Outcome, summarize_targets};
use crate::ops::walk::{self, CancelToken, JobEvent};

/// How long a finished job stays in the list, for it to be seen done.
pub const KEPT_DONE: Duration = Duration::from_secs(3);

/// Why a job runs: asked for, or undoing or redoing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Asked,
    Undo,
    Redo,
}

struct Entry {
    kind: JobKind,
    targets: Vec<PathBuf>,
    snapshot: JobSnapshot,
    cancel: CancelToken,
    role: Role,
    started: Instant,
    finished: Option<Instant>,
    resuming: bool,
}

/// How a job ended, for the window to tell and to follow.
#[derive(Debug)]
pub struct Ended {
    pub id: JobId,
    pub kind: JobKind,
    pub status: JobStatus,
    pub failure: Option<String>,
    pub outcome: Outcome,
    /// How long it ran.
    pub took: Duration,
    /// It undid or redid another, as asked by Undo or Redo.
    pub was_undo: bool,
    /// What it did can be undone now.
    pub undoable: bool,
}

pub struct JobManager {
    next_id: u64,
    jobs: Vec<(JobId, Entry)>,
    undo: Option<JobKind>,
    redo: Option<JobKind>,
    events_tx: async_channel::Sender<JobEvent>,
    events_rx: async_channel::Receiver<JobEvent>,
}

impl Default for JobManager {
    fn default() -> Self {
        Self::new()
    }
}

impl JobManager {
    pub fn new() -> Self {
        let (events_tx, events_rx) = async_channel::unbounded();
        Self {
            next_id: 1,
            jobs: Vec::new(),
            undo: None,
            redo: None,
            events_tx,
            events_rx,
        }
    }

    pub fn receiver(&self) -> async_channel::Receiver<JobEvent> {
        self.events_rx.clone()
    }

    /// Starts `kind`; what it does can be undone once it is done.
    pub fn start(&mut self, kind: JobKind) -> JobId {
        self.start_as(kind, Role::Asked)
    }

    fn start_as(&mut self, kind: JobKind, role: Role) -> JobId {
        let id = JobId(self.next_id);
        self.next_id += 1;
        let cancel = CancelToken::default();
        let snapshot = JobSnapshot {
            id,
            description: kind.description(),
            detail: String::new(),
            fraction: 0.0,
            status: JobStatus::Running,
            pausable: kind.is_pausable(),
        };
        let (worker_kind, worker_cancel, tx) =
            (kind.clone(), cancel.clone(), self.events_tx.clone());
        let create_dest_dirs = role != Role::Asked;
        let spawned = std::thread::Builder::new()
            .name(format!("spiral-job-{}", id.0))
            .spawn(move || walk::execute(id, &worker_kind, worker_cancel, tx, create_dest_dirs));
        if let Err(e) = spawned {
            tracing::warn!("cannot start a thread for a file operation: {e}");
            self.record_spawn_failure(id, kind, role, snapshot, cancel, &e);
            return id;
        }
        self.jobs.push((
            id,
            Entry {
                targets: summarize_targets(&kind.affected_paths()),
                kind,
                snapshot,
                cancel,
                role,
                started: Instant::now(),
                finished: None,
                resuming: false,
            },
        ));
        id
    }

    fn record_spawn_failure(
        &mut self,
        id: JobId,
        kind: JobKind,
        role: Role,
        mut snapshot: JobSnapshot,
        cancel: CancelToken,
        err: &std::io::Error,
    ) {
        snapshot.status = JobStatus::Failed;
        self.jobs.push((
            id,
            Entry {
                targets: summarize_targets(&kind.affected_paths()),
                kind,
                snapshot: snapshot.clone(),
                cancel,
                role,
                started: Instant::now(),
                finished: Some(Instant::now()),
                resuming: false,
            },
        ));
        let _ = self.events_tx.send_blocking(JobEvent::Finished {
            snapshot,
            failure: Some(err.to_string()),
            outcome: Outcome::default(),
        });
    }

    pub fn cancel(&self, id: JobId) {
        if let Some((_, entry)) = self.jobs.iter().find(|(job, _)| *job == id) {
            entry.cancel.cancel();
        }
    }

    pub fn pause(&mut self, id: JobId) -> bool {
        let Some((_, entry)) = self.jobs.iter_mut().find(|(job, _)| *job == id) else {
            return false;
        };
        if !entry.snapshot.pausable
            || entry.finished.is_some()
            || entry.snapshot.status != JobStatus::Running
        {
            return false;
        }
        entry.resuming = false;
        entry.cancel.pause();
        entry.snapshot.status = JobStatus::Paused;
        entry.snapshot.detail = crate::tr!("paused");
        true
    }

    pub fn resume(&mut self, id: JobId) -> bool {
        let Some((_, entry)) = self.jobs.iter_mut().find(|(job, _)| *job == id) else {
            return false;
        };
        if !entry.snapshot.pausable
            || entry.finished.is_some()
            || entry.snapshot.status != JobStatus::Paused
        {
            return false;
        }
        entry.resuming = true;
        entry.cancel.resume();
        entry.snapshot.status = JobStatus::Running;
        true
    }

    #[cfg(test)]
    pub fn is_paused(&self, id: JobId) -> bool {
        self.jobs
            .iter()
            .find(|(job, _)| *job == id)
            .is_some_and(|(_, entry)| entry.cancel.is_paused())
    }

    #[cfg(test)]
    pub fn is_cancelled(&self, id: JobId) -> bool {
        self.jobs
            .iter()
            .find(|(job, _)| *job == id)
            .is_some_and(|(_, entry)| entry.cancel.is_cancelled())
    }

    /// Stops every running job; what each was writing is removed, as on a stop by hand.
    pub fn cancel_all(&self) {
        for (_, entry) in &self.jobs {
            entry.cancel.cancel();
        }
    }

    pub fn on_progress(&mut self, mut snapshot: JobSnapshot) {
        let Some((_, entry)) = self.jobs.iter_mut().find(|(id, _)| *id == snapshot.id) else {
            return;
        };
        if entry.finished.is_some() {
            return;
        }
        if snapshot.status == JobStatus::Running && entry.cancel.is_paused() {
            snapshot.status = JobStatus::Paused;
            snapshot.detail.clone_from(&entry.snapshot.detail);
        } else if snapshot.status == JobStatus::Paused && entry.resuming {
            return;
        } else if snapshot.status == JobStatus::Running {
            entry.resuming = false;
        }
        entry.snapshot = snapshot;
    }

    /// A job ended: what the window has to know of it. Undo and redo follow what it did.
    pub fn on_finished(
        &mut self,
        snapshot: JobSnapshot,
        failure: Option<String>,
        outcome: Outcome,
    ) -> Option<Ended> {
        let id = snapshot.id;
        let status = snapshot.status;
        let (_, entry) = self.jobs.iter_mut().find(|(job_id, _)| *job_id == id)?;
        entry.snapshot = snapshot;
        entry.finished = Some(Instant::now());
        let (kind, role, took) = (entry.kind.clone(), entry.role, entry.started.elapsed());
        if status == JobStatus::Done {
            match role {
                Role::Asked | Role::Redo => {
                    self.undo = undo_for(&kind, &outcome);
                    self.redo = None;
                }
                // Redo reverses the undo, read from what the undo did: where a move put
                // things back, and what a restore landed as. Not when something else has
                // been done since.
                Role::Undo if self.undo.is_none() => self.redo = undo_for(&kind, &outcome),
                Role::Undo => {}
            }
        }
        Some(Ended {
            id,
            undoable: status == JobStatus::Done && role != Role::Undo && self.undo.is_some(),
            kind,
            status,
            failure,
            outcome,
            took,
            was_undo: role == Role::Undo,
        })
    }

    /// Takes away the jobs that finished longer than [`KEPT_DONE`] ago,
    /// returning their ids and the delay until the next finished job expires.
    pub fn forget_finished(&mut self) -> (Vec<JobId>, Option<Duration>) {
        self.forget_finished_at(Instant::now())
    }

    pub(crate) fn forget_finished_at(&mut self, now: Instant) -> (Vec<JobId>, Option<Duration>) {
        let mut removed = Vec::new();
        let mut next_delay: Option<Duration> = None;
        self.jobs.retain(|(id, entry)| {
            let Some(at) = entry.finished else {
                return true;
            };
            let elapsed = now.saturating_duration_since(at);
            if elapsed >= KEPT_DONE {
                removed.push(*id);
                false
            } else {
                let remaining = KEPT_DONE.saturating_sub(elapsed);
                next_delay = Some(next_delay.map_or(remaining, |cur| cur.min(remaining)));
                true
            }
        });
        (removed, next_delay)
    }

    /// Time remaining until the earliest finished job expires, if any.
    pub fn next_forget_delay(&self) -> Option<Duration> {
        let now = Instant::now();
        self.jobs
            .iter()
            .filter_map(|(_, entry)| entry.finished)
            .map(|at| KEPT_DONE.saturating_sub(now.saturating_duration_since(at)))
            .min()
    }

    pub fn snapshot(&self, id: JobId) -> Option<JobSnapshot> {
        self.jobs
            .iter()
            .find(|(job, _)| *job == id)
            .map(|(_, entry)| entry.snapshot.clone())
    }

    /// Summarized affected paths for `id`, bounded for session-bus reporting.
    pub fn targets(&self, id: JobId) -> &[PathBuf] {
        self.jobs
            .iter()
            .find(|(job, _)| *job == id)
            .map_or(&[], |(_, entry)| entry.targets.as_slice())
    }

    /// Running, waiting, or paused jobs reading from or writing to any path in `mounts`.
    pub fn active_jobs_on(&self, mounts: &[PathBuf]) -> Vec<JobSnapshot> {
        if mounts.is_empty() {
            return Vec::new();
        }
        self.jobs
            .iter()
            .filter(|(_, entry)| entry.finished.is_none() && entry.kind.touches_any_mount(mounts))
            .map(|(_, entry)| entry.snapshot.clone())
            .collect()
    }

    pub fn can_undo(&self) -> bool {
        self.undo.is_some()
    }

    pub fn can_redo(&self) -> bool {
        self.redo.is_some()
    }

    /// Starts the job that reverses the last one done: its id.
    pub fn undo(&mut self) -> Option<JobId> {
        let kind = self.undo.take()?;
        self.redo = None;
        Some(self.start_as(kind, Role::Undo))
    }

    pub fn redo(&mut self) -> Option<JobId> {
        let kind = self.redo.take()?;
        self.undo = None;
        Some(self.start_as(kind, Role::Redo))
    }

    /// The jobs to show, running ones and those just finished, oldest first.
    pub fn jobs(&self) -> Vec<JobSnapshot> {
        self.jobs.iter().map(|(_, e)| e.snapshot.clone()).collect()
    }

    pub fn running(&self) -> usize {
        self.jobs
            .iter()
            .filter(|(_, e)| e.finished.is_none())
            .count()
    }

    /// How far the running jobs are together, while any run.
    pub fn overall_progress(&self) -> Option<f64> {
        let running: Vec<f64> = self
            .jobs
            .iter()
            .filter(|(_, e)| e.finished.is_none())
            .map(|(_, e)| e.snapshot.fraction)
            .collect();
        #[expect(clippy::cast_precision_loss, reason = "a handful of jobs")]
        (!running.is_empty()).then(|| running.iter().sum::<f64>() / running.len() as f64)
    }
}

/// The job that reverses `kind`, worked out from what it did.
fn undo_for(kind: &JobKind, out: &Outcome) -> Option<JobKind> {
    let back_to_parents = |moved: &[(PathBuf, PathBuf)]| -> Vec<(PathBuf, PathBuf)> {
        moved
            .iter()
            .filter_map(|(src, dest)| Some((dest.clone(), src.parent()?.to_owned())))
            .collect()
    };
    match kind {
        JobKind::Transfer { is_move: false, .. }
        | JobKind::CreateFolder { .. }
        | JobKind::CreateFile { .. }
        | JobKind::SaveImage { .. }
        | JobKind::Extract { .. }
        | JobKind::Link { .. }
        | JobKind::Compress { .. } => (!out.created.is_empty()).then(|| JobKind::Delete {
            files: out.created.clone(),
        }),
        JobKind::Transfer { is_move: true, .. } => {
            let pairs = back_to_parents(&out.moved);
            (!pairs.is_empty()).then_some(JobKind::Transfer {
                pairs,
                is_move: true,
            })
        }
        JobKind::Trash { .. } => {
            let pairs: Vec<(PathBuf, PathBuf)> = out
                .trashed
                .iter()
                .map(|(original, went)| (went.clone(), original.clone()))
                .collect();
            (!pairs.is_empty()).then_some(JobKind::Restore { pairs })
        }
        JobKind::Rename { .. } => (!out.renamed.is_empty()).then(|| JobKind::Rename {
            renames: out.renamed.clone(),
        }),
        JobKind::Restore { .. } => {
            let files: Vec<PathBuf> = out.moved.iter().map(|(_, landed)| landed.clone()).collect();
            (!files.is_empty()).then_some(JobKind::Trash { files })
        }
        JobKind::NewFolderWith { .. } => Some(JobKind::Unfold {
            folder: out.created.first()?.clone(),
            pairs: back_to_parents(&out.moved),
        }),
        JobKind::Unfold { folder, .. } => {
            let files: Vec<PathBuf> = out.moved.iter().map(|(_, dest)| dest.clone()).collect();
            (!files.is_empty()).then_some(JobKind::NewFolderWith {
                parent: folder.parent()?.to_owned(),
                name: crate::ops::job::name(folder),
                files,
            })
        }
        JobKind::Delete { .. } | JobKind::EmptyTrash { .. } | JobKind::SetPermissions { .. } => {
            None
        }
    }
}

/// The folders whose listing `kind` changed, by what it did.
pub fn changed_folders(kind: &JobKind, out: &Outcome) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    let mut parent_of = |path: &std::path::Path| {
        if let Some(parent) = path.parent() {
            folders.push(parent.to_owned());
        }
    };
    for (from, to) in out.relocated().iter().chain(&out.trashed) {
        parent_of(from);
        parent_of(to);
    }
    for path in out.created.iter().chain(&out.replaced).chain(&out.deleted) {
        parent_of(path);
    }
    match kind {
        JobKind::Delete { files } => files.iter().for_each(|f| parent_of(f)),
        JobKind::EmptyTrash {
            folders: Some(roots),
        } => roots
            .iter()
            .for_each(|root| folders.push(root.join("files"))),
        JobKind::Unfold { folder, .. } => parent_of(folder),
        JobKind::SetPermissions { folder, .. } => {
            parent_of(folder);
            folders.push(folder.clone());
        }
        _ => {}
    }
    folders.sort();
    folders.dedup();
    folders
}

#[cfg(test)]
mod tests;
