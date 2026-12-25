use meridian_style::DIM;
use meridian_toolkit::{
    Align, Font, Insets, Paint, Side, Spring, View, Widget, WidgetAccess, WidgetInput,
    WidgetLayout, WidgetLook, WidgetMotion, column, icon, icon_button, label, overlay, paint,
    popover_card, progress, row, spinner,
};

use crate::ops::JobManager;
use crate::ops::job::{JobSnapshot, JobStatus};
use crate::tr;
use crate::ui::state::Message;

const JOBS_POPOVER_MIN_WIDTH: f32 = 320.0;
const JOBS_POPOVER_MAX_WIDTH: f32 = 360.0;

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
