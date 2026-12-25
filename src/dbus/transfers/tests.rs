use super::*;
use crate::config::{APP_ID, DESKTOP_APP_ID};

fn snapshot(id: u64, fraction: f64, status: JobStatus) -> JobSnapshot {
    JobSnapshot {
        id: JobId(id),
        description: "Copying “archive.tar” to “Backup”".into(),
        detail: "50 MB of 100 MB".into(),
        fraction,
        status,
        pausable: true,
    }
}

#[test]
fn report_payload_maps_progress_states_and_desktop_flags() {
    let preparing =
        TransferReport::from_snapshot(&snapshot(1, 0.0, JobStatus::Running), &[], true, APP_ID);
    assert_eq!(preparing.progress, -1.0);
    assert_eq!(preparing.state, TransferState::Running);
    assert!(preparing.cancellable);
    assert!(preparing.can_open);
    assert_eq!(preparing.app_id, APP_ID);

    let waiting = TransferReport::from_snapshot(
        &snapshot(2, 0.4, JobStatus::Waiting),
        &[],
        false,
        DESKTOP_APP_ID,
    );
    let props = waiting.to_properties();
    assert_eq!(props.get("state"), Some(&Value::from("waiting")));
    assert_eq!(props.get("progress"), Some(&Value::from(0.4)));
    assert_eq!(props.get("can-open"), Some(&Value::from(false)));
    assert_eq!(props.get("cancellable"), Some(&Value::from(true)));
    assert_eq!(props.get("app-id"), Some(&Value::from(DESKTOP_APP_ID)));
    assert!(!props.contains_key("targets"));

    let done = TransferReport::from_snapshot(&snapshot(3, 0.9, JobStatus::Done), &[], true, APP_ID);
    assert_eq!(done.progress, 1.0);
    assert!(!done.cancellable);
    assert_eq!(done.state.as_str(), "done");
}

#[test]
fn tracker_coalesces_progress_within_interval_and_flushes_state_changes_immediately() {
    let mut tracker = ReportTracker::default();
    let t0 = Instant::now();
    let first =
        TransferReport::from_snapshot(&snapshot(1, 0.1, JobStatus::Running), &[], true, APP_ID);
    assert!(tracker.record(first, t0).is_some());
    assert!(tracker.next_flush_delay(t0).is_none());

    let t1 = t0 + Duration::from_millis(50);
    let mid =
        TransferReport::from_snapshot(&snapshot(1, 0.3, JobStatus::Running), &[], true, APP_ID);
    assert!(tracker.record(mid, t1).is_none());
    let delay = tracker
        .next_flush_delay(t1)
        .expect("dirty entry schedules flush");
    assert_eq!(delay, Duration::from_millis(100));

    let t2 = t0 + Duration::from_millis(150);
    let flushed = tracker.take_due(t2);
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].progress, 0.3);
    assert!(tracker.next_flush_delay(t2).is_none());

    // State transitions bypass the progress throttle immediately.
    let t3 = t2 + Duration::from_millis(20);
    let waiting =
        TransferReport::from_snapshot(&snapshot(1, 0.3, JobStatus::Waiting), &[], true, APP_ID);
    let immediate = tracker
        .record(waiting, t3)
        .expect("state transition flushes immediately");
    assert_eq!(immediate.state, TransferState::Waiting);

    // Removing clears the entry and suppresses any queued report.
    assert!(tracker.remove(JobId(1)));
    assert!(!tracker.remove(JobId(1)));
}

#[test]
fn tracker_republishes_active_entries_when_shell_restarts() {
    let mut tracker = ReportTracker::default();
    let t0 = Instant::now();
    tracker.record(
        TransferReport::from_snapshot(&snapshot(7, 0.5, JobStatus::Running), &[], true, APP_ID),
        t0,
    );
    tracker.record(
        TransferReport::from_snapshot(&snapshot(8, 1.0, JobStatus::Done), &[], true, APP_ID),
        t0,
    );
    let republished = tracker.republish_all(t0 + Duration::from_millis(10));
    assert_eq!(republished.len(), 1);
    assert_eq!(republished[0].id, JobId(7));
    assert!(
        tracker
            .next_flush_delay(t0 + Duration::from_millis(10))
            .is_none()
    );
}

#[test]
fn client_skips_dbus_rpcs_without_shell_owner_and_republishes_active_only_on_appear() {
    use std::sync::{Arc, Mutex};

    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    zbus::block_on(async {
        let (event_tx, event_rx) = async_channel::unbounded();
        let mut state = ClientState {
            rpc: TransfersRpc::Fake {
                calls: Arc::clone(&calls),
                shown: true,
            },
            event_tx,
            tracker: ReportTracker::default(),
            shell_owner: None,
            last_shown: false,
        };

        // While shell_owner is None, Report and Remove update tracker without any D-Bus RPCs.
        let running = TransferReport::from_snapshot(
            &snapshot(10, 0.25, JobStatus::Running),
            &[],
            true,
            APP_ID,
        );
        let done =
            TransferReport::from_snapshot(&snapshot(11, 1.0, JobStatus::Done), &[], true, APP_ID);
        let removed = TransferReport::from_snapshot(
            &snapshot(12, 0.5, JobStatus::Running),
            &[],
            true,
            APP_ID,
        );
        state.handle_command(Command::Report(running)).await;
        state.handle_command(Command::Report(done)).await;
        state.handle_command(Command::Report(removed)).await;
        state.handle_command(Command::Remove(JobId(12))).await;
        assert!(
            calls.lock().unwrap().is_empty(),
            "no D-Bus RPCs should fire while shell_owner is None"
        );

        // Once the shell appears, only non-finished entries are republished.
        state.handle_owner_change(":1.1".to_owned()).await;
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            &["Report:10:running".to_owned()]
        );
        assert_eq!(event_rx.try_recv().ok(), Some(TransferEvent::Shown(true)));

        // Subsequent removal reaches the shell.
        state.handle_command(Command::Remove(JobId(10))).await;
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            &["Report:10:running".to_owned(), "Remove:10".to_owned()]
        );
    });
}

#[test]
fn parse_signal_authenticates_shell_owner_and_decodes_cancel_and_open() {
    let cancel = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Cancel")
        .unwrap()
        .sender(":1.50")
        .unwrap()
        .build(&("42",))
        .unwrap();
    assert_eq!(
        parse_signal(&cancel, Some(":1.50")),
        Some(TransferEvent::Cancel(JobId(42)))
    );
    assert_eq!(parse_signal(&cancel, Some(":1.99")), None);
    assert_eq!(parse_signal(&cancel, None), None);

    let open = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Open")
        .unwrap()
        .sender(":1.50")
        .unwrap()
        .build(&("42", "tok-abc"))
        .unwrap();
    assert_eq!(
        parse_signal(&open, Some(":1.50")),
        Some(TransferEvent::Open(Some("tok-abc".into())))
    );

    let open_empty = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Open")
        .unwrap()
        .sender(":1.50")
        .unwrap()
        .build(&("42", ""))
        .unwrap();
    assert_eq!(
        parse_signal(&open_empty, Some(":1.50")),
        Some(TransferEvent::Open(None))
    );
}

#[test]
fn flush_resolves_immediately_when_client_channel_closes() {
    let (client, rx) = TransfersClient::for_test(true, APP_ID);
    drop(rx);
    let started = Instant::now();
    zbus::block_on(client.flush());
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "closed client must not wait for FLUSH_TIMEOUT"
    );
}

#[test]
fn report_encodes_paused_state_pausable_flag_and_republishes_paused_entries() {
    let mut paused_snap = snapshot(20, 0.5, JobStatus::Paused);
    paused_snap.pausable = true;
    let report = TransferReport::from_snapshot(&paused_snap, &[], true, APP_ID);
    assert_eq!(report.state, TransferState::Paused);
    assert!(report.pausable);
    assert!(report.cancellable);
    let props = report.to_properties();
    assert_eq!(props.get("state"), Some(&Value::from("paused")));
    assert_eq!(props.get("pausable"), Some(&Value::from(true)));

    let mut non_pausable = snapshot(21, 0.3, JobStatus::Running);
    non_pausable.pausable = false;
    let non_pausable_report = TransferReport::from_snapshot(&non_pausable, &[], true, APP_ID);
    assert!(!non_pausable_report.pausable);
    assert_eq!(
        non_pausable_report.to_properties().get("pausable"),
        Some(&Value::from(false))
    );

    let mut finished = snapshot(22, 1.0, JobStatus::Done);
    finished.pausable = true;
    let finished_report = TransferReport::from_snapshot(&finished, &[], true, APP_ID);
    assert!(!finished_report.pausable);

    let mut tracker = ReportTracker::default();
    let t0 = Instant::now();
    tracker.record(report, t0);
    tracker.record(finished_report, t0);
    let republished = tracker.republish_all(t0 + Duration::from_millis(10));
    assert_eq!(republished.len(), 1);
    assert_eq!(republished[0].id, JobId(20));
    assert_eq!(republished[0].state, TransferState::Paused);
}

#[test]
fn report_encodes_bounded_file_uri_targets_preserving_non_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let raw_path = PathBuf::from(OsStr::from_bytes(b"/run/media/ada/USB\xffDisk"));
    let mut inputs = vec![
        PathBuf::from("relative/ignored"),
        PathBuf::from("/run/media/ada/My USB"),
        PathBuf::from("/run/media/ada/My USB"),
        raw_path.clone(),
        PathBuf::from(format!("/{}", "a".repeat(MAX_TARGET_BYTES + 10))),
    ];
    for idx in 0..20 {
        inputs.push(PathBuf::from(format!("/mnt/extra-{idx}")));
    }
    let report = TransferReport::from_snapshot(
        &snapshot(30, 0.5, JobStatus::Running),
        &inputs,
        true,
        APP_ID,
    );
    assert_eq!(report.targets.len(), MAX_REPORTED_TARGETS);
    assert_eq!(report.targets[0], "file:///run/media/ada/My%20USB");
    assert_eq!(
        meridian_desktop::exec::path_of_uri(&report.targets[1]),
        Some(raw_path)
    );

    let props = report.to_properties();
    let targets_val = props.get("targets").expect("targets property present");
    let decoded = Vec::<String>::try_from(targets_val.clone()).expect("as D-Bus array");
    assert_eq!(decoded, report.targets);
}

#[test]
fn parse_signal_authenticates_shell_owner_and_decodes_pause_and_resume() {
    let pause = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Pause")
        .unwrap()
        .sender(":1.50")
        .unwrap()
        .build(&("7",))
        .unwrap();
    assert_eq!(
        parse_signal(&pause, Some(":1.50")),
        Some(TransferEvent::Pause(JobId(7)))
    );
    assert_eq!(parse_signal(&pause, Some(":1.99")), None);
    assert_eq!(parse_signal(&pause, None), None);

    let resume = zbus::Message::signal(OBJECT_PATH, INTERFACE, "Resume")
        .unwrap()
        .sender(":1.50")
        .unwrap()
        .build(&("7",))
        .unwrap();
    assert_eq!(
        parse_signal(&resume, Some(":1.50")),
        Some(TransferEvent::Resume(JobId(7)))
    );
    assert_eq!(parse_signal(&resume, Some(":1.99")), None);
    assert_eq!(parse_signal(&resume, None), None);
}
