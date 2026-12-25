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
    let done = background_end_notice(JobId(1), JobStatus::Done, None, 0).expect("all done notice");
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

    let failed = background_end_notice(JobId(4), JobStatus::Failed, Some("Permission denied"), 1)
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
