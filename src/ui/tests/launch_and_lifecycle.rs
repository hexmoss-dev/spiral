use super::super::*;
use super::{driven, driven_as, test_luks_device};
use crate::dbus::file_manager1::FileManager1Request;
use meridian_toolkit::OpenTarget;

#[test]
fn second_launch_arguments_open_another_window() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid1) = driven(dir.path(), &[]);

    driver.send(Message::OpenArguments(Vec::new()));
    assert_eq!(
        driver.with(|app| app.windows.len()),
        2,
        "bare relaunch must open a second window"
    );

    driver.send(Message::OpenArguments(vec!["--new-window".into()]));
    assert_eq!(
        driver.with(|app| app.windows.len()),
        3,
        "--new-window must open another window"
    );
    let wid3 = driver.with(|app| app.windows[2].id);
    assert_ne!(wid1, wid3);
}

#[test]
fn desktop_entry_defines_new_window_action() {
    let entry = fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/org.hexmoss.Spiral.desktop"
    ))
    .expect("read spiral desktop entry");
    assert!(
        entry.contains("Actions=new-window;"),
        "desktop entry should declare new-window action"
    );
    assert!(
        entry.contains("[Desktop Action new-window]") && entry.contains("Exec=spiral --new-window"),
        "desktop entry should define [Desktop Action new-window]"
    );
}

#[test]
fn open_targets_respects_tabs_new_window_select_and_quit_modes() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    let file_a = a.join("one.txt");
    let file_b = b.join("two.txt");
    fs::create_dir(&a).unwrap();
    fs::create_dir(&b).unwrap();
    fs::write(&file_a, "1").unwrap();
    fs::write(&file_b, "2").unwrap();

    let (mut driver, _wid1) = driven(dir.path(), &[]);

    // Multiple folders without flags open as tabs in one new window.
    driver.send(Message::OpenArguments(vec![
        a.display().to_string(),
        b.display().to_string(),
    ]));
    driver.send(Message::OpenTargets(vec![
        OpenTarget::Path(a.clone()),
        OpenTarget::Path(b.clone()),
    ]));
    assert_eq!(driver.with(|app| app.windows.len()), 2);
    assert_eq!(driver.with(|app| app.windows[1].tabs.len()), 2);

    // --new-window opens each target in its own window.
    driver.send(Message::OpenArguments(vec![
        "--new-window".into(),
        a.display().to_string(),
        b.display().to_string(),
    ]));
    driver.send(Message::OpenTargets(vec![
        OpenTarget::Path(a.clone()),
        OpenTarget::Path(b.clone()),
    ]));
    assert_eq!(driver.with(|app| app.windows.len()), 4);

    // --select groups files by parent folder and opens one window per parent.
    driver.send(Message::OpenArguments(vec![
        "--select".into(),
        file_a.display().to_string(),
        file_b.display().to_string(),
    ]));
    driver.send(Message::OpenTargets(vec![
        OpenTarget::Path(file_a.clone()),
        OpenTarget::Path(file_b.clone()),
    ]));
    assert_eq!(driver.with(|app| app.windows.len()), 6);

    // --quit with a trailing path skips the following OpenTargets batch.
    driver.send(Message::OpenArguments(vec![
        "--quit".into(),
        a.display().to_string(),
    ]));
    driver.send(Message::OpenTargets(vec![OpenTarget::Path(a)]));
    assert_eq!(driver.with(|app| app.windows.len()), 0);
}

#[test]
fn job_question_with_no_windows_opens_fresh_window() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::CloseWindow(wid));
    assert!(driver.with(|app| app.windows.is_empty()));

    let (reply_tx, _reply_rx) = std::sync::mpsc::channel();
    driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
        crate::ops::JobEvent::Asked(crate::ops::Asked {
            id: JobId(99),
            question: crate::ops::Question::IntoItself {
                is_move: false,
                reply: reply_tx,
            },
        }),
    )))));
    assert_eq!(
        driver.with(|app| app.windows.len()),
        1,
        "a job question with no open windows must open a fresh window"
    );
    assert!(driver.with(|app| app.asking_window().is_some()));
}

#[test]
fn closing_last_window_persists_running_jobs_and_quits_when_idle() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();
    let src = src_dir.join("file.txt");
    fs::write(&src, "source").unwrap();
    fs::write(dst_dir.join("file.txt"), "existing").unwrap();

    let (mut driver, wid) = driven(dir.path(), &[]);
    // Closing last window with no active jobs requests exit immediately.
    driver.send(Message::CloseWindow(wid));
    assert!(driver.with(|app| app.quit_requested));

    // Open a fresh window and start a copy that pauses on destination conflict.
    driver.send(Message::OpenArguments(Vec::new()));
    let wid = driver.with(|app| app.windows[0].id);
    driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
    assert_eq!(driver.with(|app| app.jobs.running()), 1);
    let job_id = driver.with(|app| app.jobs.jobs()[0].id);

    // Closing the last window while the job runs must keep Spiral alive and post notice.
    driver.send(Message::CloseWindow(wid));
    assert!(driver.with(|app| app.windows.is_empty()));
    assert!(driver.with(|app| !app.quit_requested));
    assert_eq!(driver.with(|app| app.running_notice_count), Some(1));

    // Reopening withdraws the running notice and opens a normal main window
    // (progress is visible at the foot of the sidebar without a modal sheet).
    driver.send(Message::OpenArguments(Vec::new()));
    assert_eq!(driver.with(|app| app.windows.len()), 1);
    assert_eq!(driver.with(|app| app.running_notice_count), None);
    assert!(driver.with(|app| app.windows[0].dialog.is_none()));

    // Close again and verify ShowOperations reopens a normal window without a modal dialog.
    let wid2 = driver.with(|app| app.windows[0].id);
    driver.send(Message::CloseWindow(wid2));
    assert_eq!(driver.with(|app| app.running_notice_count), Some(1));
    driver.send(Message::ShowOperations);
    assert_eq!(driver.with(|app| app.windows.len()), 1);
    assert!(driver.with(|app| app.windows[0].dialog.is_none()));

    // Close again, finish the job in the background, and verify Spiral requests exit.
    let wid3 = driver.with(|app| app.windows[0].id);
    driver.send(Message::CloseWindow(wid3));
    assert_eq!(driver.with(|app| app.running_notice_count), Some(1));
    driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
        crate::ops::JobEvent::Finished {
            snapshot: crate::ops::JobSnapshot {
                id: job_id,
                description: "Copying".into(),
                detail: String::new(),
                fraction: 1.0,
                status: crate::ops::JobStatus::Done,
                pausable: true,
            },
            failure: None,
            outcome: crate::ops::Outcome::default(),
        },
    )))));
    assert_eq!(driver.with(|app| app.running_notice_count), None);
    assert!(driver.with(|app| app.quit_requested));
}

#[test]
fn quit_waits_for_cancelled_jobs_before_exiting() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();
    let src = src_dir.join("file.txt");
    fs::write(&src, "source").unwrap();
    fs::write(dst_dir.join("file.txt"), "existing").unwrap();

    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
    let job_id = driver.with(|app| app.jobs.jobs()[0].id);

    driver.send(Message::Quit);
    assert!(driver.with(|app| app.quitting));
    assert!(driver.with(|app| app.windows.is_empty()));
    assert!(driver.with(|app| !app.quit_requested));

    driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
        crate::ops::JobEvent::Finished {
            snapshot: crate::ops::JobSnapshot {
                id: job_id,
                description: "Copying".into(),
                detail: String::new(),
                fraction: 0.0,
                status: crate::ops::JobStatus::Cancelled,
                pausable: true,
            },
            failure: None,
            outcome: crate::ops::Outcome::default(),
        },
    )))));
    assert!(driver.with(|app| app.quit_requested));
}

#[test]
fn dock_transfers_suppress_running_notice_and_handle_open_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();
    let src = src_dir.join("file.txt");
    fs::write(&src, "source").unwrap();
    fs::write(dst_dir.join("file.txt"), "existing").unwrap();

    let (mut driver, wid) = driven(dir.path(), &[]);
    driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
    let job_id = driver.with(|app| app.jobs.jobs()[0].id);

    // When the dock applet displays transfers, closing the last window skips the running notice.
    driver.send(Message::TransferEvent(
        crate::dbus::transfers::TransferEvent::Shown(true),
    ));
    driver.send(Message::CloseWindow(wid));
    assert!(driver.with(|app| app.windows.is_empty()));
    assert_eq!(driver.with(|app| app.running_notice_count), None);

    // Removing the dock applet mid-transfer falls back to the running notification.
    driver.send(Message::TransferEvent(
        crate::dbus::transfers::TransferEvent::Shown(false),
    ));
    assert_eq!(driver.with(|app| app.running_notice_count), Some(1));

    // Open signal from the dock reopens a normal main window without a modal dialog.
    driver.send(Message::TransferEvent(
        crate::dbus::transfers::TransferEvent::Open(None),
    ));
    assert_eq!(driver.with(|app| app.windows.len()), 1);
    assert!(driver.with(|app| app.windows[0].dialog.is_none()));
    assert_eq!(driver.with(|app| app.running_notice_count), None);

    // Cancel signal cancels the matching job cleanly.
    assert!(!driver.with(|app| app.jobs.is_cancelled(job_id)));
    driver.send(Message::TransferEvent(
        crate::dbus::transfers::TransferEvent::Cancel(job_id),
    ));
    assert!(driver.with(|app| app.jobs.is_cancelled(job_id)));
}

#[test]
fn headless_quit_waits_for_transfers_flush_before_exiting() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();
    let src = src_dir.join("file.txt");
    fs::write(&src, "source").unwrap();
    fs::write(dst_dir.join("file.txt"), "existing").unwrap();

    let (client, test_rx) = transfers::TransfersClient::for_test(true, APP_ID);
    let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
        app.transfers = Some(client);
    });
    driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
    let job_id = driver.with(|app| app.jobs.jobs()[0].id);
    driver.send(Message::CloseWindow(wid));
    assert!(driver.with(|app| app.windows.is_empty()));

    driver.send(Message::JobEventReceived(Arc::new(Mutex::new(Some(
        crate::ops::JobEvent::Finished {
            snapshot: crate::ops::JobSnapshot {
                id: job_id,
                description: "Copying".into(),
                detail: String::new(),
                fraction: 1.0,
                status: crate::ops::JobStatus::Done,
                pausable: true,
            },
            failure: None,
            outcome: crate::ops::Outcome::default(),
        },
    )))));
    assert!(
        driver.with(|app| !app.quit_requested),
        "headless quit must wait for pending transfers D-Bus flush before exiting"
    );
    let seen = test_rx.drain_kinds();
    assert_eq!(seen, vec!["report", "report", "clear", "flush"]);
    driver.run_until("headless quit completes after transfers flush ack", |d| {
        d.with(|app| app.quit_requested)
    });
}

#[test]
fn transfers_disconnect_resets_transfers_shown_and_restores_running_notice() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();
    let src = src_dir.join("file.txt");
    fs::write(&src, "source").unwrap();
    fs::write(dst_dir.join("file.txt"), "existing").unwrap();

    let (event_tx, event_rx) = async_channel::unbounded();
    let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
        app.background_watches.transfers_rx_task = Some(launch::spawn_transfers_rx_task(
            event_rx,
            app.sender.clone(),
        ));
    });
    driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
    event_tx
        .try_send(transfers::TransferEvent::Shown(true))
        .unwrap();
    driver.run_until("transfers_shown becomes true", |d| {
        d.with(|app| app.transfers_shown)
    });
    driver.send(Message::CloseWindow(wid));
    assert!(driver.with(|app| app.windows.is_empty()));
    assert_eq!(driver.with(|app| app.running_notice_count), None);

    // Dropping the event sender simulates the D-Bus client exiting on bus disconnect.
    drop(event_tx);
    driver.run_until(
        "disconnect clears transfers_shown and restores running notice",
        |d| d.with(|app| !app.transfers_shown && app.running_notice_count == Some(1)),
    );
}

#[test]
fn transfer_events_pause_and_resume_keep_paused_job_alive_when_window_closes() {
    let dir = tempfile::tempdir().unwrap();
    let src_dir = dir.path().join("src");
    let dst_dir = dir.path().join("dst");
    fs::create_dir_all(&src_dir).unwrap();
    fs::create_dir_all(&dst_dir).unwrap();
    let src = src_dir.join("file.txt");
    fs::write(&src, "source").unwrap();
    fs::write(dst_dir.join("file.txt"), "existing").unwrap();

    let (client, test_rx) = transfers::TransfersClient::for_test(true, APP_ID);
    let (mut driver, wid) = driven_as(dir.path(), &[], move |app| {
        app.transfers = Some(client);
    });
    driver.send(Message::DropAs(wid, dst_dir, vec![src], DropChoice::Copy));
    let job_id = driver.with(|app| app.jobs.jobs()[0].id);
    let _ = test_rx.drain_kinds();

    driver.send(Message::TransferEvent(
        crate::dbus::transfers::TransferEvent::Pause(job_id),
    ));
    assert!(driver.with(|app| app.jobs.is_paused(job_id)));
    assert_eq!(
        driver.with(|app| app.jobs.snapshot(job_id).unwrap().status),
        crate::ops::JobStatus::Paused
    );
    assert_eq!(test_rx.drain_kinds(), vec!["report"]);

    // Closing the last window while paused must keep Spiral alive.
    driver.send(Message::CloseWindow(wid));
    assert!(driver.with(|app| app.windows.is_empty()));
    assert!(driver.with(|app| !app.quit_requested));
    assert_eq!(driver.with(|app| app.jobs.running()), 1);

    driver.send(Message::TransferEvent(
        crate::dbus::transfers::TransferEvent::Resume(job_id),
    ));
    assert!(driver.with(|app| !app.jobs.is_paused(job_id)));
    assert_eq!(
        driver.with(|app| app.jobs.snapshot(job_id).unwrap().status),
        crate::ops::JobStatus::Running
    );
    assert_eq!(test_rx.drain_kinds(), vec!["report"]);
}

#[test]
fn redraw_message_requests_ui_update_while_noop_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let _driver = meridian_toolkit::testing::Driver::new(move |sender| {
        let mut app = SpiralApp::for_test(sender, Location::Path(root));
        assert!(!App::update_changed(&mut app, Message::Noop));
        assert!(App::update_changed(&mut app, Message::Redraw));
        app
    });
}

#[test]
fn sequential_toasts_get_distinct_keys_for_timer_reset() {
    let dir = tempfile::tempdir().unwrap();
    let (mut driver, wid) = driven(dir.path(), &[]);

    let d1 = test_luks_device("Vault A", true, false, false);
    let d2 = test_luks_device("Vault B", true, false, false);

    driver.send(Message::DeviceLocked(wid, Box::new(d1), false, Ok(())));
    let first = driver.with(|app| {
        let notice = app.win(wid).unwrap().toast.as_ref().expect("first toast");
        (notice.id, notice.message.clone())
    });

    driver.send(Message::DeviceLocked(
        wid,
        Box::new(d2.clone()),
        false,
        Ok(()),
    ));
    let second = driver.with(|app| {
        let notice = app.win(wid).unwrap().toast.as_ref().expect("second toast");
        (notice.id, notice.message.clone())
    });

    driver.send(Message::DeviceLocked(wid, Box::new(d2), false, Ok(())));
    let third = driver.with(|app| {
        let notice = app.win(wid).unwrap().toast.as_ref().expect("third toast");
        (notice.id, notice.message.clone())
    });

    let n1 = ToastNotice {
        id: first.0,
        message: first.1,
        action: None,
    };
    let n2 = ToastNotice {
        id: second.0,
        message: second.1,
        action: None,
    };
    let n3 = ToastNotice {
        id: third.0,
        message: third.1,
        action: None,
    };
    assert_ne!(dialogs::toast_key(&n1), dialogs::toast_key(&n2));
    assert_ne!(
        dialogs::toast_key(&n2),
        dialogs::toast_key(&n3),
        "even identical consecutive toasts must get a fresh key to reset the 5 s timer"
    );
}

#[test]
fn file_manager1_show_items_reveals_hidden_file() {
    let dir = tempfile::tempdir().unwrap();
    let hidden = dir.path().join(".secret.txt");
    fs::write(&hidden, "shh").unwrap();
    fs::write(dir.path().join("visible.txt"), "hi").unwrap();

    let (mut driver, _wid) = driven(dir.path(), &[]);
    driver.send(Message::FileManager1(FileManager1Request::Items(vec![
        hidden.clone(),
    ])));
    driver.run_until("new window loaded hidden item", |d| {
        d.with(|app| {
            app.windows.len() == 2 && {
                let pane = app.windows[1].pane();
                pane.listed && !pane.loading
            }
        })
    });
    assert!(driver.with(|app| {
        let pane = app.windows[1].pane();
        pane.show_hidden && pane.selected_paths() == [hidden.clone()]
    }));

    // ShowFolders given a file path opens its parent folder and selects the file.
    let visible = dir.path().join("visible.txt");
    driver.send(Message::FileManager1(FileManager1Request::Folders(vec![
        Location::Path(visible.clone()),
    ])));
    driver.run_until("third window loaded parent of file target", |d| {
        d.with(|app| {
            app.windows.len() == 3 && {
                let pane = app.windows[2].pane();
                pane.listed && !pane.loading
            }
        })
    });
    assert!(driver.with(|app| {
        let pane = app.windows[2].pane();
        pane.location == Location::Path(dir.path().to_path_buf())
            && pane.selected_paths() == [visible.clone()]
            && pane.cursor.as_ref() == Some(&visible)
    }));
}

#[test]
fn file_manager1_show_item_properties_opens_multi_properties_for_multiple_paths() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    fs::write(&a, "aa").unwrap();
    fs::write(&b, "bb").unwrap();

    let (mut driver, _wid) = driven(dir.path(), &[]);
    driver.send(Message::FileManager1(FileManager1Request::ItemProperties(
        vec![a.clone(), b.clone()],
    )));
    driver.run_until("multi-properties dialog opened", |d| {
        d.with(|app| {
            matches!(
                app.windows[0].dialog,
                Some(WindowDialog::MultiProperties { .. })
            )
        })
    });
    assert_eq!(
        driver.with(|app| match &app.windows[0].dialog {
            Some(WindowDialog::MultiProperties { entries, .. }) =>
                entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>(),
            _ => Vec::new(),
        }),
        vec![a, b]
    );
}

#[test]
fn file_manager1_properties_handles_single_and_missing_paths() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("only.txt");
    fs::write(&file, "hi").unwrap();

    let (mut driver, _wid) = driven(dir.path(), &[]);
    driver.send(Message::FileManager1(FileManager1Request::ItemProperties(
        vec![dir.path().join("does-not-exist.txt")],
    )));
    driver.settle();
    assert!(driver.with(|app| app.windows[0].dialog.is_none()));

    driver.send(Message::FileManager1(FileManager1Request::ItemProperties(
        vec![file.clone()],
    )));
    driver.run_until("single properties dialog opened", |d| {
        d.with(|app| {
            matches!(
                &app.windows[0].dialog,
                Some(WindowDialog::Properties { entry, .. }) if entry.path == file
            )
        })
    });
}
