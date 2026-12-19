//! File operations as the window shows them: started for a window, the questions they
//! ask, the indexes and folders that follow what they did, and what is said once they end.

use std::path::{Path, PathBuf};

use crate::tr;
use meridian_style::DIM;
use meridian_toolkit::notifications::{Notification, NotificationAction};
use meridian_toolkit::{
    Align, Answer, Font, Insets, Paint, Secret, Side, Spring, View, Widget, WidgetAccess,
    WidgetInput, WidgetLayout, WidgetLook, WidgetMotion, alert, button, column, empty, entry,
    expander_row, icon, icon_button, label, overlay, paint, password_entry, popover_card, progress,
    row, section, spinner, switch_row, themed_icon,
};

use crate::config::APP_ID;
use crate::dbus::transfers::TransferEvent;
use crate::file_utils::{self, FileEntry};
use crate::ops::job::{JobKind, JobSnapshot, JobStatus, Resolution, name};
use crate::ops::manager::{Ended, changed_folders};
use crate::ops::{ErrorChoice, JobEvent, JobId, JobManager, Question, Verb};
use crate::ui::SpiralApp;
use crate::ui::state::{Message, Reply, ToastAction, WindowId};

/// How long a job runs before its end is worth a toast in the folder it was for.
const SLOW: std::time::Duration = std::time::Duration::from_secs(3);
const RUNNING_NOTICE: &str = "operations";
const DONE_NOTICE: &str = "operations-done";
const JOBS_POPOVER_MIN_WIDTH: f32 = 320.0;
const JOBS_POPOVER_MAX_WIDTH: f32 = 360.0;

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
                            file_utils::inspect_path(&dst, false)
                                .zip(file_utils::inspect_path(&src, false))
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

    fn job_ended(&mut self, ended: &Ended) {
        follow_indexes(ended);
        let wid = self.job_window(ended.id);
        let landed = if ended.status == JobStatus::Done {
            ended.outcome.landed()
        } else {
            Vec::new()
        };
        // Mark arrived files for selection and reveal in every matching pane of the
        // window before kicking off folder reloads.
        if !landed.is_empty()
            && !matches!(ended.kind, JobKind::Trash { .. } | JobKind::Delete { .. })
            && let Some(wid) = wid
            && let Some(w) = self.win_mut(wid)
        {
            for tab in &mut w.tabs {
                for pane in &mut tab.panes {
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
        }
        self.reload_panes_in(&changed_folders(&ended.kind, &ended.outcome));
        let aborted_device_windows = self.advance_pending_device_actions(ended);
        // The folder is among what changed, and Properties may be showing it.
        if let JobKind::SetPermissions { folder, .. } = &ended.kind {
            let folder = folder.clone();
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
        if ended.status != JobStatus::Done || ended.was_undo {
            return;
        }
        // Trashing gets a toast, so Undo is one click away, and so does what lands in a
        // folder other than one on screen, with the way there; or on screen, when it
        // took long enough to have been forgotten.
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
        } else if let Some(folder) = ended.kind.destination() {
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

/// Window title for `asking` when shown as a standalone desktop window.
pub fn question_title(asking: &Asking) -> String {
    match &asking.question {
        Question::Conflict {
            destination, merge, ..
        } => {
            let dest_name = name(destination);
            if *merge {
                tr!("merge-folder-name", name = &dest_name)
            } else {
                tr!("replace-file-name", name = &dest_name)
            }
        }
        Question::Error { verb, file, .. } => match verb {
            Verb::Trashing => tr!("error-while-trashing-name", name = name(file)),
            Verb::Moving => tr!("error-while-moving-name", name = name(file)),
            Verb::Copying => tr!("error-while-copying-name", name = name(file)),
            Verb::Deleting => tr!("error-while-deleting-name", name = name(file)),
            Verb::Renaming => tr!("error-while-renaming-name", name = name(file)),
        },
        Question::PermanentDelete { file, .. } => {
            tr!("cannot-move-name-to-trash", name = name(file))
        }
        Question::IntoItself { is_move, .. } => {
            if *is_move {
                tr!("you-cannot-move-a-folder-into")
            } else {
                tr!("you-cannot-copy-a-folder-into")
            }
        }
        Question::Password { .. } => tr!("enter-password"),
    }
}

/// The question on screen, as an alert over the window.
pub fn question_view(asking: &Asking, clock_24h: bool) -> View<Message> {
    let reply = |reply: Reply| Message::Answer(reply);
    match &asking.question {
        Question::Conflict {
            destination, merge, ..
        } => conflict_view(asking, destination, *merge, clock_24h),
        Question::Error {
            verb,
            file,
            message,
            ..
        } => alert(match verb {
            Verb::Trashing => tr!("error-while-trashing-name", name = name(file)),
            Verb::Moving => tr!("error-while-moving-name", name = name(file)),
            Verb::Copying => tr!("error-while-copying-name", name = name(file)),
            Verb::Deleting => tr!("error-while-deleting-name", name = name(file)),
            Verb::Renaming => tr!("error-while-renaming-name", name = name(file)),
        })
        .body(message.clone())
        .answer(
            tr!("cancel"),
            Answer::Plain,
            reply(Reply::Error(ErrorChoice::Cancel)),
        )
        .answer(
            tr!("retry"),
            Answer::Plain,
            reply(Reply::Error(ErrorChoice::Retry)),
        )
        .answer(
            tr!("skip"),
            Answer::Suggested,
            reply(Reply::Error(ErrorChoice::Skip)),
        )
        .no_scrim()
        .into(),
        Question::PermanentDelete { file, more, .. } => {
            let body = if *more {
                tr!("this-location-does-not-support-trashing")
            } else {
                tr!("this-location-does-not-support-trashing-delete")
            };
            alert(tr!("cannot-move-name-to-trash", name = name(file)))
                .body(body)
                .answer(tr!("cancel"), Answer::Plain, reply(Reply::Delete(false)))
                .answer(
                    tr!("delete-permanently"),
                    Answer::Destructive,
                    reply(Reply::Delete(true)),
                )
                .no_scrim()
                .into()
        }
        Question::IntoItself { is_move, .. } => alert(if *is_move {
            tr!("you-cannot-move-a-folder-into")
        } else {
            tr!("you-cannot-copy-a-folder-into")
        })
        .body(tr!("the-destination-folder-is-inside-the"))
        .answer(tr!("ok"), Answer::Suggested, reply(Reply::Understood))
        .no_scrim()
        .into(),
        Question::Password {
            archive,
            exposed_to,
            ..
        } => {
            let field = password_entry(&asking.password)
                .revealable()
                .on_password_input(Message::QuestionPassword)
                .on_submit(reply(Reply::Password(true)))
                .autofocus();
            let protected = tr!("name-is-password-protected", name = name(archive));
            let body = match exposed_to {
                Some(program) => format!(
                    "{protected}\n\n{}",
                    tr!("program-takes-the-password-on-its", program = *program)
                ),
                None => protected,
            };
            alert(tr!("enter-password"))
                .body(body)
                .content(field)
                .answer(tr!("cancel"), Answer::Plain, reply(Reply::Password(false)))
                .answer(
                    tr!("extract"),
                    Answer::Suggested,
                    reply(Reply::Password(true)),
                )
                .no_scrim()
                .into()
        }
    }
}

fn conflict_view(
    asking: &Asking,
    destination: &Path,
    merge: bool,
    clock_24h: bool,
) -> View<Message> {
    let dest_name = name(destination);
    let dest_dir = destination.parent().map(name).unwrap_or_default();
    let (heading, body) = if merge {
        (
            tr!("merge-folder-name", name = &dest_name),
            tr!("merging-will-ask-for-confirmation-before"),
        )
    } else {
        (
            tr!("replace-file-name", name = &dest_name),
            tr!("another-file-with-the-same-name", folder = &dest_dir),
        )
    };
    let mut parts: Vec<View<Message>> = Vec::new();
    if let Some((original, incoming)) = &asking.files {
        let (first, second) = if merge {
            (tr!("original-folder"), tr!("merge-with"))
        } else {
            (tr!("original-file"), tr!("replace-with"))
        };
        parts.push(file_row(original, first, clock_24h));
        parts.push(file_row(incoming, second, clock_24h));
    }
    let renaming = asking
        .rename
        .as_ref()
        .map(|typed| typed.trim())
        .filter(|typed| !typed.is_empty() && *typed != dest_name);
    let expanded = asking.rename.is_some();
    let toggle_rename = if expanded {
        Message::QuestionName(None)
    } else {
        Message::QuestionName(Some(dest_name.clone()))
    };
    let rename_child: View<Message> = if let Some(typed) = &asking.rename {
        let mut field = entry(typed)
            .on_input(|text| Message::QuestionName(Some(text)))
            .autofocus()
            .expand_width();
        if let Some(new_name) = renaming {
            field = field.on_submit(Message::Answer(Reply::Conflict(Resolution::Rename(
                new_name.to_owned(),
            ))));
        }
        row![
            field,
            button(tr!("reset")).on_press(Message::QuestionName(Some(dest_name.clone())))
        ]
        .spacing(6.0)
        .margin(Insets::xy(12.0, 8.0))
        .into()
    } else {
        empty()
    };
    parts.push(
        section(String::new())
            .rows([
                View::from(
                    expander_row(tr!("select-a-new-name-for-the"), [rename_child])
                        .on_expand(expanded, toggle_rename),
                ),
                View::from(
                    switch_row(
                        tr!("apply-this-action-to-all-files"),
                        asking.apply_all && renaming.is_none(),
                        Message::QuestionApplyAll,
                    )
                    .enabled(renaming.is_none()),
                ),
            ])
            .into(),
    );
    let last = match renaming {
        Some(new_name) => (
            tr!("rename"),
            Reply::Conflict(Resolution::Rename(new_name.to_owned())),
        ),
        None if merge => (tr!("merge"), Reply::Conflict(Resolution::Replace)),
        None => (tr!("replace"), Reply::Conflict(Resolution::Replace)),
    };
    alert(heading)
        .body(body)
        .content(column(parts).spacing(12.0))
        .answer(
            tr!("cancel"),
            Answer::Plain,
            Message::Answer(Reply::Conflict(Resolution::Cancel)),
        )
        .answer(
            tr!("skip"),
            Answer::Plain,
            Message::Answer(Reply::Conflict(Resolution::Skip)),
        )
        .answer(last.0, Answer::Suggested, Message::Answer(last.1))
        .no_scrim()
        .into()
}

/// A file as the collision question shows it: its icon, `heading`, its size and when it
/// was last changed.
fn file_row(file: &FileEntry, heading: String, clock_24h: bool) -> View<Message> {
    let mut lines: Vec<View<Message>> = vec![
        label(heading)
            .font(Font::BODY.bold())
            .align(Align::Start, Align::Center)
            .into(),
    ];
    if !file.is_dir {
        lines.push(
            label(tr!("size-size", size = crate::prefs::size(file.size)))
                .opacity(DIM)
                .align(Align::Start, Align::Center)
                .into(),
        );
    }
    if let Some(modified) = &file.modified {
        lines.push(
            label(tr!(
                "last-modified-date",
                date = crate::prefs::date(modified, clock_24h)
            ))
            .opacity(DIM)
            .align(Align::Start, Align::Center)
            .into(),
        );
    }
    row![
        themed_icon(file.icon_names(), 48.0).align(Align::Center, Align::Center),
        column(lines)
            .spacing(2.0)
            .align(Align::Start, Align::Center),
    ]
    .spacing(12.0)
    .margin(Insets::default())
    .into()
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

fn pause_resume_button(job: &JobSnapshot) -> Option<View<Message>> {
    if !job.pausable {
        return None;
    }
    match job.status {
        JobStatus::Running => Some(
            icon_button("media-playback-pause-symbolic", tr!("pause"))
                .flat()
                .small()
                .on_press(Message::PauseJob(job.id))
                .into(),
        ),
        JobStatus::Paused => Some(
            icon_button("media-playback-start-symbolic", tr!("resume"))
                .flat()
                .small()
                .on_press(Message::ResumeJob(job.id))
                .into(),
        ),
        _ => None,
    }
}

fn jobs_rows(jobs: &JobManager) -> Vec<View<Message>> {
    jobs.jobs()
        .into_iter()
        .map(|job| {
            let id = job.id;
            let bar_paint = if job.status == JobStatus::Paused {
                Paint::Foreground(DIM)
            } else {
                paint::ACCENT
            };
            column![
                row![
                    label(job.description.clone())
                        .font(Font::HEADING)
                        .ellipsize()
                        .align(Align::Start, Align::Center)
                        .expand_width(),
                    ..pause_resume_button(&job),
                    ..(!job.is_finished()).then(|| {
                        icon_button("process-stop-symbolic", tr!("cancel"))
                            .flat()
                            .small()
                            .on_press(Message::CancelJob(id))
                    }),
                ]
                .spacing(8.0),
                progress(bar_paint, job.fraction as f32),
                label(job.detail)
                    .font(Font::SMALL)
                    .opacity(DIM)
                    .ellipsize()
                    .align(Align::Start, Align::Center)
                    .expand_width(),
            ]
            .spacing(6.0)
            .margin(Insets::all(6.0))
            .key(("job", id.0))
            .into()
        })
        .collect()
}

/// The list of file operations running or just ended, each with how far it is and a
/// way to stop it while it runs.
pub fn jobs_list(jobs: &JobManager) -> View<Message> {
    popover_card(
        column(jobs_rows(jobs))
            .spacing(8.0)
            .min_size(JOBS_POPOVER_MIN_WIDTH, 0.0)
            .max_width(JOBS_POPOVER_MAX_WIDTH),
    )
}

fn finished_job_line(job: &JobSnapshot) -> View<Message> {
    let badge: View<Message> = match job.status {
        JobStatus::Cancelled => icon("action-unavailable-symbolic", 16.0)
            .opacity(DIM)
            .align(Align::Start, Align::Center)
            .into(),
        JobStatus::Failed => icon("dialog-error-symbolic", 16.0)
            .foreground(paint::ERROR_TEXT)
            .align(Align::Start, Align::Center)
            .into(),
        _ => icon("object-select-symbolic", 16.0)
            .align(Align::Start, Align::Center)
            .into(),
    };
    let title = label(job.description.clone())
        .ellipsize()
        .align(Align::Start, Align::Center)
        .expand_width();
    let title = if job.status == JobStatus::Cancelled {
        title.opacity(DIM)
    } else {
        title
    };
    row![badge, title]
        .spacing(9.0)
        .key(("job-line", job.id.0))
        .into()
}

fn paused_job_line(job: &JobSnapshot) -> View<Message> {
    if job.fraction > 0.0 {
        let pct = (job.fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
        return column![
            row![
                label(job.description.clone())
                    .ellipsize()
                    .align(Align::Start, Align::Center)
                    .expand_width(),
                label(format!("{pct}% · {}", tr!("paused")))
                    .font(Font::SMALL)
                    .opacity(DIM)
                    .align(Align::End, Align::Center),
            ]
            .spacing(6.0),
            progress(Paint::Foreground(DIM), job.fraction as f32),
        ]
        .spacing(4.0)
        .key(("job-line", job.id.0))
        .into();
    }
    row![
        icon("media-playback-pause-symbolic", 16.0)
            .opacity(DIM)
            .align(Align::Start, Align::Center),
        label(job.description.clone())
            .ellipsize()
            .align(Align::Start, Align::Center)
            .expand_width(),
        label(tr!("paused"))
            .font(Font::SMALL)
            .opacity(DIM)
            .align(Align::End, Align::Center),
    ]
    .spacing(9.0)
    .key(("job-line", job.id.0))
    .into()
}

fn jobs_button_line(job: &JobSnapshot) -> View<Message> {
    if job.is_finished() {
        return finished_job_line(job);
    }
    if job.status == JobStatus::Paused {
        return paused_job_line(job);
    }
    if job.fraction > 0.0 {
        let pct = (job.fraction.clamp(0.0, 1.0) * 100.0).round() as u32;
        return column![
            row![
                label(job.description.clone())
                    .ellipsize()
                    .align(Align::Start, Align::Center)
                    .expand_width(),
                label(format!("{pct}%"))
                    .font(Font::SMALL)
                    .opacity(DIM)
                    .align(Align::End, Align::Center),
            ]
            .spacing(6.0),
            progress(paint::ACCENT, job.fraction as f32),
        ]
        .spacing(4.0)
        .key(("job-line", job.id.0))
        .into();
    }
    row![
        spinner().align(Align::Start, Align::Center),
        label(job.description.clone())
            .ellipsize()
            .align(Align::Start, Align::Center)
            .expand_width(),
    ]
    .spacing(9.0)
    .key(("job-line", job.id.0))
    .into()
}

/// What shows at the foot of the sidebar while file operations run or have just ended:
/// a line for each, opening [`jobs_list`].
pub fn jobs_button(jobs: &JobManager) -> Option<View<Message>> {
    let shown = jobs.jobs();
    if shown.is_empty() {
        return None;
    }
    let lines: Vec<View<Message>> = shown.iter().map(jobs_button_line).collect();
    Some(
        overlay![column(lines).spacing(6.0).margin(Insets::all(10.0))]
            .radius(10.0)
            .hover_background(paint::LIST_ROW_HOVER)
            .color_transition(Spring::QUICK)
            .accessible_name(tr!("show-file-operations"))
            .popover_on_press(Side::Top, jobs_list(jobs), None)
            .margin(Insets::all(8.0))
            .clip()
            .animate(Spring::SWIFT)
            .collapse_transition()
            .key("jobs-button")
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::job::JobSnapshot;
    use meridian_toolkit::surface::{Component, Surface, WindowOptions, window};
    use meridian_toolkit::testing::Driver;

    struct PopoverProbe {
        jobs: JobManager,
        measured: Option<f32>,
    }

    impl Component for PopoverProbe {
        type Message = Message;

        fn update(&mut self, message: Self::Message) {
            if let Message::WindowChanged { width, .. } = message {
                self.measured = Some(width);
            }
        }

        fn view(&self, _: &meridian_toolkit::Context) -> Vec<Surface<Self::Message>> {
            let content = jobs_list(&self.jobs).on_sized(|width, height| Message::WindowChanged {
                win: WindowId(0),
                width,
                height,
                maximized: false,
                active: false,
            });
            vec![window(
                "jobs-probe",
                WindowOptions::new(),
                meridian_toolkit::column![content].align(Align::Start, Align::Start),
            )]
        }
    }

    #[test]
    fn jobs_list_caps_width_for_long_filenames() {
        let mut jobs = JobManager::new();
        let long_name = "a".repeat(200);
        let id = jobs.start(JobKind::Transfer {
            pairs: vec![(
                PathBuf::from(format!("/nonexistent/{long_name}.bin")),
                PathBuf::from(format!("/nonexistent/dest/{long_name}.bin")),
            )],
            is_move: false,
        });
        jobs.on_progress(JobSnapshot {
            id,
            description: format!("Copying “{long_name}.bin” to “{long_name}”"),
            detail: format!("12.3 MB of 210.0 MB, 4 seconds left ({long_name})"),
            fraction: 0.4,
            status: JobStatus::Running,
            pausable: true,
        });

        let driver = Driver::with_size(1280.0, 720.0, |_| PopoverProbe {
            jobs,
            measured: None,
        });
        let width = driver
            .with(|probe| probe.measured)
            .expect("jobs_list laid out");
        assert!(
            width <= 380.0,
            "jobs popover width must stay capped, got {width}px"
        );
    }

    #[test]
    fn background_end_notice_covers_done_failure_and_cancellation() {
        let done =
            background_end_notice(JobId(1), JobStatus::Done, None, 0).expect("all done notice");
        assert_eq!(done.id, DONE_NOTICE);
        assert_eq!(done.category.as_deref(), Some("transfer.complete"));
        assert!(done.default_action.is_none());

        assert!(
            background_end_notice(JobId(2), JobStatus::Cancelled, None, 0).is_none(),
            "cancelled operation must not post all-done notice"
        );
        assert!(
            background_end_notice(JobId(3), JobStatus::Done, None, 1).is_none(),
            "more running operations suppress all-done notice"
        );

        let failed =
            background_end_notice(JobId(4), JobStatus::Failed, Some("Permission denied"), 1)
                .expect("failure notice");
        assert_eq!(failed.id, "operation-failed-4");
        assert_eq!(failed.body, "Permission denied");
        assert_eq!(failed.category.as_deref(), Some("transfer.error"));
        assert!(failed.default_action.is_none());
    }

    #[test]
    fn forget_finished_jobs_rearms_timer_when_finished_job_is_not_yet_due() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let _driver = Driver::new(move |sender| {
            let mut app = SpiralApp::headless(sender, crate::location::Location::Path(root));
            let id = app.jobs.start(JobKind::CreateFolder {
                parent: PathBuf::from("/nonexistent"),
                name: "early".into(),
            });
            app.job_event(JobEvent::Finished {
                snapshot: JobSnapshot {
                    id,
                    description: "Create".into(),
                    detail: String::new(),
                    fraction: 1.0,
                    status: JobStatus::Done,
                    pausable: false,
                },
                failure: None,
                outcome: crate::ops::Outcome::default(),
            });
            assert!(app.job_timer.is_some());

            // Simulate an early ForgetFinishedJobs firing before KEPT_DONE has elapsed.
            app.job_timer = None;
            app.forget_finished_jobs();
            assert!(
                app.job_timer.is_some(),
                "early ForgetFinishedJobs must re-arm job_timer instead of leaking finished jobs"
            );
            assert!(app.jobs.snapshot(id).is_some());
            app
        });
    }

    struct ButtonsProbe {
        jobs: JobManager,
        paused: Vec<JobId>,
        resumed: Vec<JobId>,
    }

    impl Component for ButtonsProbe {
        type Message = Message;

        fn update(&mut self, message: Self::Message) {
            match message {
                Message::PauseJob(id) => {
                    self.paused.push(id);
                    self.jobs.pause(id);
                }
                Message::ResumeJob(id) => {
                    self.resumed.push(id);
                    self.jobs.resume(id);
                }
                _ => {}
            }
        }

        fn view(&self, _: &meridian_toolkit::Context) -> Vec<Surface<Self::Message>> {
            let sidebar = jobs_button(&self.jobs).unwrap_or_else(empty);
            let content = meridian_toolkit::column![jobs_list(&self.jobs), sidebar].spacing(8.0);
            vec![window("jobs-buttons-probe", WindowOptions::new(), content)]
        }
    }

    #[test]
    fn jobs_list_shows_pause_and_resume_buttons_for_pausable_jobs_only() {
        let mut jobs = JobManager::new();
        let copy_id = jobs.start(JobKind::Transfer {
            pairs: vec![(
                PathBuf::from("/nonexistent/src.bin"),
                PathBuf::from("/nonexistent/dest"),
            )],
            is_move: false,
        });
        jobs.on_progress(JobSnapshot {
            id: copy_id,
            description: "Copying src.bin".into(),
            detail: "50 MB of 100 MB".into(),
            fraction: 0.5,
            status: JobStatus::Running,
            pausable: true,
        });
        let mut driver = Driver::with_size(640.0, 480.0, |_| ButtonsProbe {
            jobs,
            paused: Vec::new(),
            resumed: Vec::new(),
        });

        driver.press(&tr!("pause"));
        assert_eq!(driver.with(|p| p.paused.clone()), vec![copy_id]);
        assert!(driver.shows(&tr!("paused")));

        driver.press(&tr!("resume"));
        assert_eq!(driver.with(|p| p.resumed.clone()), vec![copy_id]);

        let mut archive_jobs = JobManager::new();
        let archive_id = archive_jobs.start(JobKind::Compress {
            files: vec![PathBuf::from("/nonexistent/a")],
            dest: PathBuf::from("/nonexistent"),
            file_name: "out.tar.gz".into(),
            password: None,
        });
        archive_jobs.on_progress(JobSnapshot {
            id: archive_id,
            description: "Compressing".into(),
            detail: String::new(),
            fraction: 0.25,
            status: JobStatus::Running,
            pausable: false,
        });
        let non_pausable = Driver::with_size(640.0, 480.0, |_| ButtonsProbe {
            jobs: archive_jobs,
            paused: Vec::new(),
            resumed: Vec::new(),
        });
        assert!(!non_pausable.shows(&tr!("pause")));
        assert!(!non_pausable.shows(&tr!("resume")));
    }
}
