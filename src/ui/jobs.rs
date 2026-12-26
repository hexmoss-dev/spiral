//! File operations as the window shows them: started for a window, the questions they
//! ask, the indexes and folders that follow what they did, and what is said once they end.

mod popovers;
mod questions;

use std::path::PathBuf;

use crate::tr;
use meridian_toolkit::Secret;
use meridian_toolkit::notifications::{Notification, NotificationAction};
#[cfg(test)]
use meridian_toolkit::{Align, WidgetLayout, empty};

use crate::config::APP_ID;
use crate::dbus::transfers::TransferEvent;
use crate::entry::{self, FileEntry};
#[cfg(test)]
use crate::ops::JobManager;
use crate::ops::job::{JobKind, JobStatus, Resolution};
use crate::ops::manager::{Ended, changed_folders};
use crate::ops::{JobEvent, JobId, Question};
use crate::ui::SpiralApp;
use crate::ui::state::{Message, Reply, ToastAction, WindowId};

pub use popovers::{jobs_button, jobs_list};
pub use questions::{question_title, question_view};

/// How long a job runs before its end is worth a toast in the folder it was for.
const SLOW: std::time::Duration = std::time::Duration::from_secs(3);
const RUNNING_NOTICE: &str = "operations";
const DONE_NOTICE: &str = "operations-done";

/// A question on screen, with what has been typed or ticked for it so far.
pub struct Asking {
    pub id: JobId,
    pub question: Question,
    /// The new name typed for a destination taken; None while that is not asked for.
    pub rename: Option<String>,
    pub apply_all: bool,
    pub password: Secret,
    /// What is at the destination taken and what goes there, as the question shows them.
    pub files: Option<(FileEntry, FileEntry)>,
}

impl Asking {
    fn new(id: JobId, question: Question) -> Self {
        Self {
            id,
            question,
            rename: None,
            apply_all: false,
            password: Secret::default(),
            files: None,
        }
    }
}

impl SpiralApp {
    fn report_transfer(&self, id: JobId) {
        if let Some(transfers) = &self.transfers
            && let Some(snapshot) = self.jobs.snapshot(id)
        {
            transfers.report(&snapshot, self.jobs.targets(id));
        }
    }

    /// Starts `kind` for the window `wid`, which its questions and its end are told in.
    pub(super) fn start_job(&mut self, wid: WindowId, kind: JobKind) -> JobId {
        let id = self.jobs.start(kind);
        self.job_windows.insert(id, wid);
        self.report_transfer(id);
        id
    }

    pub(super) fn undo(&mut self, wid: WindowId) {
        if let Some(w) = self.win_mut(wid) {
            w.toast = None;
        }
        if let Some(id) = self.jobs.undo() {
            self.job_windows.insert(id, wid);
            self.report_transfer(id);
        }
    }

    pub(super) fn redo(&mut self, wid: WindowId) {
        if let Some(id) = self.jobs.redo() {
            self.job_windows.insert(id, wid);
            self.report_transfer(id);
        }
    }

    /// The window a job's questions and end go to: the one it was started from while it
    /// is open, or else the active window. Never a new one, just to say it is done.
    fn job_window(&self, id: JobId) -> Option<WindowId> {
        self.job_windows
            .get(&id)
            .copied()
            .filter(|wid| self.win(*wid).is_some())
            .or_else(|| self.preferred_window())
    }

    /// The window the question on screen is over.
    pub(super) fn asking_window(&self) -> Option<WindowId> {
        self.asking
            .front()
            .and_then(|asking| self.job_window(asking.id))
    }

    pub(super) fn pause_job(&mut self, id: JobId) {
        if self.jobs.pause(id) {
            self.report_transfer(id);
        }
    }

    pub(super) fn resume_job(&mut self, id: JobId) {
        if self.jobs.resume(id) {
            self.report_transfer(id);
        }
    }

    pub(super) fn job_event(&mut self, event: JobEvent) {
        match event {
            JobEvent::Progress(snapshot) => {
                let id = snapshot.id;
                self.jobs.on_progress(snapshot);
                self.report_transfer(id);
            }
            JobEvent::Asked(asked) => {
                if let Question::Conflict {
                    source,
                    destination,
                    ..
                } = &asked.question
                {
                    let (id, src, dst) = (asked.id, source.clone(), destination.clone());
                    let sender = self.sender.clone();
                    meridian_loop::Task::start(async move {
                        let files = blocking::unblock(move || {
                            entry::inspect_path(&dst, false).zip(entry::inspect_path(&src, false))
                        })
                        .await;
                        sender.send(Message::ConflictFilesLoaded(id, files.map(Box::new)));
                    })
                    .detach();
                }
                self.asking.push_back(Asking::new(asked.id, asked.question));
                if !self.quitting && self.desktop.is_none() && self.windows.is_empty() {
                    self.open_window(Self::default_start_location());
                }
            }
            JobEvent::Finished {
                snapshot,
                failure,
                outcome,
            } => {
                let id = snapshot.id;
                if let Some(transfers) = &self.transfers {
                    transfers.report(&snapshot, self.jobs.targets(id));
                }
                // A question it left unanswered goes with it.
                self.asking.retain(|asking| asking.id != id);
                if let Some(ended) = self.jobs.on_finished(snapshot, failure, outcome) {
                    self.job_ended(&ended);
                }
                self.schedule_forget_finished(self.jobs.next_forget_delay());
            }
        }
    }

    fn schedule_forget_finished(&mut self, delay: Option<std::time::Duration>) {
        self.job_timer = delay.map(|after| {
            self.sender.after(
                after.max(std::time::Duration::from_millis(1)),
                Message::ForgetFinishedJobs,
            )
        });
    }

    pub(super) fn forget_finished_jobs(&mut self) {
        let (removed, next_delay) = self.jobs.forget_finished();
        if let Some(transfers) = &self.transfers {
            for id in removed {
                transfers.remove(id);
            }
        }
        self.schedule_forget_finished(next_delay);
    }

    pub(super) fn on_transfer_event(&mut self, event: TransferEvent) {
        match event {
            TransferEvent::Shown(shown) => {
                if self.transfers_shown != shown {
                    self.transfers_shown = shown;
                    self.sync_running_notification();
                }
            }
            TransferEvent::Pause(id) => self.pause_job(id),
            TransferEvent::Resume(id) => self.resume_job(id),
            TransferEvent::Cancel(id) => self.jobs.cancel(id),
            TransferEvent::Open(token) => self.on_show_operations(token),
        }
    }

    pub(super) fn sync_running_notification(&mut self) {
        if self.desktop.is_some() {
            return;
        }
        let running = self.jobs.running();
        if !self.windows.is_empty() || self.quitting || running == 0 || self.transfers_shown {
            if self.running_notice_count.take().is_some() {
                self.withdraw_background_notification(RUNNING_NOTICE);
            }
            return;
        }
        if self.running_notice_count == Some(running) {
            return;
        }
        self.running_notice_count = Some(running);
        let notice = Notification::new(RUNNING_NOTICE, tr!("file-operations"))
            .body(tr!("file-operations-running", count = running))
            .icon(APP_ID)
            .category("transfer")
            .default_action("show-operations")
            .button(tr!("show-details"), "show-operations");
        self.send_background_notification(notice);
    }

    pub(super) fn send_background_notification(&mut self, notice: Notification) {
        let Some(notifier) = self.notifier.clone() else {
            return;
        };
        self.pending_bg_notifies += 1;
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            if let Err(err) = notifier.send(&notice).await {
                tracing::debug!("notification send skipped: {err}");
            }
            sender.send(Message::BackgroundNotifyDone);
        })
        .detach();
    }

    pub(super) fn withdraw_background_notification(&mut self, id: &'static str) {
        let Some(notifier) = self.notifier.clone() else {
            return;
        };
        self.pending_bg_notifies += 1;
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            if let Err(err) = notifier.withdraw(id).await {
                tracing::debug!("notification withdraw skipped: {err}");
            }
            sender.send(Message::BackgroundNotifyDone);
        })
        .detach();
    }

    pub(super) fn finish_if_idle(&mut self) {
        if self.desktop.is_none()
            && self.windows.is_empty()
            && self.jobs.running() == 0
            && self.pending_bg_notifies == 0
            && self.pending_device_actions.is_empty()
            && self.busy_devices.is_empty()
        {
            self.request_quit();
        }
    }

    pub(super) fn on_background_notify_done(&mut self) {
        self.pending_bg_notifies = self.pending_bg_notifies.saturating_sub(1);
        self.finish_if_idle();
    }

    pub(super) fn on_show_operations(&mut self, token: Option<String>) {
        if self.desktop.is_some() {
            return;
        }
        let wid = self
            .preferred_window()
            .unwrap_or_else(|| self.open_window(Self::default_start_location()));
        if let Some(tok) = token {
            self.sender.activate_window(("spiral-win", wid.0), tok);
        }
    }

    pub(super) fn on_notification_action(&mut self, action: NotificationAction) {
        match action.action.as_str() {
            "show-operations" => self.on_show_operations(action.activation_token),
            "new-window" => {
                let wid = self.open_window(Self::default_start_location());
                if let Some(tok) = action.activation_token {
                    self.sender.activate_window(("spiral-win", wid.0), tok);
                }
            }
            _ => {}
        }
    }

    fn on_background_job_ended(&mut self, ended: &Ended) {
        if self.quitting {
            if self.jobs.running() == 0 {
                self.quit_timer = None;
                self.request_quit();
            }
            return;
        }
        let failure = (ended.status == JobStatus::Failed)
            .then_some(ended.failure.as_deref())
            .flatten();
        let remaining = self.jobs.running();
        if let Some(notice) = background_end_notice(ended.id, ended.status, failure, remaining) {
            self.send_background_notification(notice);
        }
        self.sync_running_notification();
        if remaining == 0 {
            self.finish_if_idle();
        }
    }

    fn mark_landed_in_panes(&mut self, wid: WindowId, landed: &[PathBuf]) {
        let Some(w) = self.win_mut(wid) else {
            return;
        };
        for pane in w.tabs.iter_mut().flat_map(|tab| tab.panes.iter_mut()) {
            let Some(dir) = pane.location.as_path() else {
                continue;
            };
            let here: Vec<PathBuf> = landed
                .iter()
                .filter(|p| p.parent() == Some(dir))
                .cloned()
                .collect();
            if !here.is_empty() {
                pane.show_once_read(here);
            }
        }
    }

    fn refresh_folder_mode_async(&self, folder: PathBuf) {
        let sender = self.sender.clone();
        meridian_loop::Task::start(async move {
            use std::os::unix::fs::PermissionsExt;
            let mode = blocking::unblock(move || {
                std::fs::metadata(&folder)
                    .ok()
                    .map(|meta| (folder, meta.permissions().mode()))
            })
            .await;
            if let Some((folder, mode)) = mode {
                sender.send(Message::FolderModeRefreshed(folder, mode));
            }
        })
        .detach();
    }

    fn toast_job_done(&mut self, wid: WindowId, ended: &Ended, landed: Vec<PathBuf>) {
        if matches!(ended.kind, JobKind::Trash { .. }) {
            let out = &ended.outcome;
            let message = if !out.trashed.is_empty() {
                JobKind::Trash {
                    files: out.trashed.iter().map(|(file, _)| file.clone()).collect(),
                }
                .done_message()
            } else if !out.deleted.is_empty() {
                JobKind::Delete {
                    files: out.deleted.clone(),
                }
                .done_message()
            } else {
                tr!("nothing-was-trashed-or-deleted")
            };
            let action = ended.undoable.then_some(ToastAction::Undo);
            self.toast(wid, message, action);
            return;
        }
        let Some(folder) = ended.kind.destination() else {
            return;
        };
        let shown_on_screen = self.win(wid).is_some_and(|w| {
            let tab = w.tab();
            if w.narrow {
                tab.pane().location.as_path() == Some(folder)
            } else {
                tab.panes
                    .iter()
                    .any(|p| p.location.as_path() == Some(folder))
            }
        });
        let elsewhere = !shown_on_screen;
        if elsewhere || ended.took >= SLOW {
            let action = elsewhere.then(|| ToastAction::Show(folder.to_owned(), landed));
            self.toast(wid, ended.kind.done_message(), action);
        }
    }

    fn job_ended(&mut self, ended: &Ended) {
        follow_indexes(ended);
        let wid = self.job_window(ended.id);
        let landed = if ended.status == JobStatus::Done {
            ended.outcome.landed()
        } else {
            Vec::new()
        };
        if !landed.is_empty()
            && !matches!(ended.kind, JobKind::Trash { .. } | JobKind::Delete { .. })
            && let Some(wid) = wid
        {
            self.mark_landed_in_panes(wid, &landed);
        }
        let changed = changed_folders(&ended.kind, &ended.outcome);
        if crate::prefs::manage_appimages()
            && changed
                .iter()
                .any(|dir| crate::appimage::is_applications_dir(dir))
        {
            Self::sync_appimages_async();
        }
        self.reload_panes_in(&changed);
        let aborted_device_windows = self.advance_pending_device_actions(ended);
        if let JobKind::SetPermissions { folder, .. } = &ended.kind {
            self.refresh_folder_mode_async(folder.clone());
        }
        self.job_windows.remove(&ended.id);
        if self.desktop.is_none() && self.windows.is_empty() {
            self.on_background_job_ended(ended);
            return;
        }
        let Some(wid) = wid else {
            return;
        };
        if ended.status == JobStatus::Failed
            && let Some(failure) = &ended.failure
        {
            if !aborted_device_windows.contains(&wid) {
                self.toast(wid, failure.clone(), None);
            }
            return;
        }
        if ended.status == JobStatus::Done && !ended.was_undo {
            self.toast_job_done(wid, ended, landed);
        }
    }

    /// The answer to the question on screen, which then goes.
    pub(super) fn answer(&mut self, reply: Reply) {
        if !self
            .asking
            .front()
            .is_some_and(|asking| fits(&asking.question, &reply))
        {
            return;
        }
        let Some(asking) = self.asking.pop_front() else {
            return;
        };
        let all = asking.apply_all;
        // A job stopped meanwhile has dropped its end of the reply.
        match (asking.question, reply) {
            (Question::Conflict { reply, .. }, Reply::Conflict(resolution)) => {
                let all = all && matches!(resolution, Resolution::Skip | Resolution::Replace);
                let _ = reply.send((resolution, all));
            }
            (Question::Error { reply, .. }, Reply::Error(choice)) => {
                let _ = reply.send(choice);
            }
            (Question::PermanentDelete { reply, .. }, Reply::Delete(delete)) => {
                let _ = reply.send(delete);
            }
            (Question::IntoItself { reply, .. }, Reply::Understood) => {
                let _ = reply.send(());
            }
            (Question::Password { reply, .. }, Reply::Password(given)) => {
                let _ = reply.send(given.then_some(asking.password));
            }
            _ => {}
        }
    }

    pub(super) fn edit_question(&mut self, edit: impl FnOnce(&mut Asking)) {
        if let Some(asking) = self.asking.front_mut() {
            edit(asking);
        }
    }
}

/// Whether `reply` answers `question`.
fn fits(question: &Question, reply: &Reply) -> bool {
    matches!(
        (question, reply),
        (Question::Conflict { .. }, Reply::Conflict(_))
            | (Question::Error { .. }, Reply::Error(_))
            | (Question::PermanentDelete { .. }, Reply::Delete(_))
            | (Question::IntoItself { .. }, Reply::Understood)
            | (Question::Password { .. }, Reply::Password(_))
    )
}

/// The indexes of tags, favorites, folder icons, bookmarks and hidden places follow what a job did to
/// the files they name.
fn follow_indexes(ended: &Ended) {
    let out = &ended.outcome;
    for (original, _) in &out.trashed {
        crate::tags::trashed(original);
        crate::starred::trashed(original);
        crate::custom_icon::trashed(original);
    }
    for gone in &out.deleted {
        crate::tags::forget_all(gone);
        crate::starred::forget_all(gone);
        crate::custom_icon::forget_all(gone);
    }
    if let JobKind::Restore { pairs } = &ended.kind {
        for (item, landed) in &out.moved {
            if let Some((_, original)) = pairs.iter().find(|(trashed, _)| trashed == item) {
                crate::tags::restored(original, landed);
                crate::starred::restored(original, landed);
                crate::custom_icon::restored(original, landed);
            }
        }
        return;
    }
    for (from, to) in out.relocated() {
        crate::tags::relocate(&from, &to);
        crate::starred::relocate(&from, &to);
        crate::custom_icon::relocate(&from, &to);
        crate::bookmarks::relocate(&from, &to);
        crate::prefs::relocate_hidden_places(&from, &to);
    }
}

fn background_end_notice(
    id: JobId,
    status: JobStatus,
    failure: Option<&str>,
    remaining: usize,
) -> Option<Notification> {
    if let Some(message) = failure {
        return Some(
            Notification::new(
                format!("operation-failed-{}", id.0),
                tr!("file-operation-failed"),
            )
            .body(message.to_owned())
            .icon(APP_ID)
            .category("transfer.error"),
        );
    }
    if remaining == 0 && status != JobStatus::Cancelled {
        return Some(
            Notification::new(DONE_NOTICE, tr!("file-operations"))
                .body(tr!("all-file-operations-done"))
                .icon(APP_ID)
                .category("transfer.complete"),
        );
    }
    None
}

#[cfg(test)]
mod tests;
