//! Headless integration tests for the file chooser portal backend
//! (`SpiralChooser`) and chooser window (`PortalApp`).

mod common;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use ashpd::PortalError;
use ashpd::backend::file_chooser::FileChooserImpl;
use ashpd::backend::request::RequestImpl;
use ashpd::desktop::HandleToken;
use ashpd::desktop::file_chooser::{
    Choice, FileFilter, OpenFileOptions, SaveFileOptions, SaveFilesOptions, SelectedFiles,
};
use common::{TestWorkspace, entry_names};
use meridian_desktop::exec::uri_of_path;
use meridian_toolkit::testing::AppDriver;
use meridian_toolkit::{App, Modifiers, Role};
use spiral_core::location::Location;
use spiral_core::portal::backend::SpiralChooser;
use spiral_core::portal::chooser_window::{ChooserSnapshot, Message, PortalApp};
use spiral_core::portal::file_path;
use spiral_core::tr;

type PortalResult = ashpd::backend::Result<SelectedFiles>;

struct PortalHarness {
    chooser: Arc<SpiralChooser>,
    driver: AppDriver<PortalApp>,
}

struct PendingRequest {
    id: u64,
    outcome: Rc<RefCell<Option<PortalResult>>>,
    task: Option<meridian_loop::Task>,
}

impl PortalHarness {
    fn new() -> Self {
        let (tx, rx) = async_channel::unbounded();
        let chooser = Arc::new(SpiralChooser::new(tx));
        let driver = AppDriver::new(move |sender| PortalApp::headless(sender, Some(rx)));
        Self { chooser, driver }
    }

    fn dispatch<F, Fut>(&mut self, expected_entries: usize, call: F) -> PendingRequest
    where
        F: FnOnce(Arc<SpiralChooser>) -> Fut,
        Fut: std::future::Future<Output = PortalResult> + 'static,
    {
        let before = self.driver.with(PortalApp::session_ids);
        let outcome = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&outcome);
        let fut = call(Arc::clone(&self.chooser));
        let task = meridian_loop::Task::start(async move {
            *slot.borrow_mut() = Some(fut.await);
        });
        self.driver.run_until("portal session opened", |d| {
            d.with(PortalApp::session_ids).len() > before.len()
        });
        let id = self
            .driver
            .with(PortalApp::session_ids)
            .into_iter()
            .find(|sid| !before.contains(sid))
            .expect("new session id");
        self.driver.run_until("portal entries loaded", |d| {
            d.with(|app| {
                app.session_snapshot(id)
                    .is_some_and(|s| s.raw_entry_count == expected_entries)
            })
        });
        PendingRequest {
            id,
            outcome,
            task: Some(task),
        }
    }

    fn snapshot(&self, id: u64) -> ChooserSnapshot {
        self.driver
            .with(|app| app.session_snapshot(id))
            .expect("active chooser session")
    }

    fn await_outcome(&mut self, mut req: PendingRequest) -> PortalResult {
        let slot = Rc::clone(&req.outcome);
        self.driver
            .run_until("portal reply delivered", |_| slot.borrow().is_some());
        drop(req.task.take());
        req.outcome.borrow_mut().take().expect("portal result")
    }
}

fn ctrl() -> Modifiers {
    Modifiers {
        control: true,
        ..Modifiers::default()
    }
}

fn index_in(snapshot: &ChooserSnapshot, name: &str) -> usize {
    entry_names(&snapshot.visible_entries)
        .iter()
        .position(|n| n == name)
        .unwrap_or_else(|| {
            panic!(
                "entry {name:?} missing from {:?}",
                entry_names(&snapshot.visible_entries)
            )
        })
}

fn selected_uris(selected: &SelectedFiles) -> Vec<String> {
    selected.uris().iter().map(ToString::to_string).collect()
}

fn serialized_filter_label(selected: &SelectedFiles) -> Option<String> {
    let ctx = zbus::zvariant::serialized::Context::new_dbus(zbus::zvariant::Endian::Little, 0);
    let encoded = zbus::zvariant::to_bytes(ctx, selected).expect("serialize SelectedFiles");
    let (dict, _): (HashMap<String, zbus::zvariant::OwnedValue>, _) = encoded
        .deserialize()
        .expect("deserialize SelectedFiles dict");
    let filter_val = dict.get("current_filter")?;
    let (name, _patterns): (String, Vec<(u32, String)>) =
        filter_val.try_clone().ok()?.try_into().ok()?;
    Some(name)
}

#[test]
fn portal_open_file_single_and_multiple() {
    let ws = TestWorkspace::new();
    ws.create_dir("sub");
    let alpha = ws.write_file("alpha.txt", b"a");
    let beta = ws.write_file("beta.txt", b"b");
    let folder = ws.root().to_path_buf();

    let mut harness = PortalHarness::new();

    let folder_opt = folder.clone();
    let req = harness.dispatch(3, move |c| async move {
        let opts = OpenFileOptions::default().set_current_folder(file_path(&folder_opt));
        c.open_file(HandleToken::default(), None, None, "Open Single", opts)
            .await
    });
    let snap = harness.snapshot(req.id);
    assert_eq!(snap.location, Location::Path(folder.clone()));
    let alpha_idx = index_in(&snap, "alpha.txt");
    harness
        .driver
        .send(Message::ItemClick(req.id, alpha_idx, Modifiers::default()));
    harness.driver.send(Message::Accept(req.id));
    let selected = harness.await_outcome(req).expect("single open accepted");
    assert_eq!(selected_uris(&selected), vec![uri_of_path(&alpha)]);

    let req = harness.dispatch(3, move |c| async move {
        let opts = OpenFileOptions::default()
            .set_multiple(true)
            .set_current_folder(file_path(&folder));
        c.open_file(HandleToken::default(), None, None, "Open Multi", opts)
            .await
    });
    let snap = harness.snapshot(req.id);
    let alpha_idx = index_in(&snap, "alpha.txt");
    let beta_idx = index_in(&snap, "beta.txt");
    harness
        .driver
        .send(Message::ItemClick(req.id, alpha_idx, Modifiers::default()));
    harness
        .driver
        .send(Message::ItemClick(req.id, beta_idx, ctrl()));
    harness.driver.send(Message::Accept(req.id));
    let selected = harness.await_outcome(req).expect("multi open accepted");
    assert_eq!(
        selected_uris(&selected),
        vec![uri_of_path(&alpha), uri_of_path(&beta)]
    );
}

#[test]
fn portal_open_file_directory_mode() {
    let ws = TestWorkspace::new();
    let sub = ws.create_dir("sub");
    ws.write_file("alpha.txt", b"a");
    let folder = ws.root().to_path_buf();

    let mut harness = PortalHarness::new();

    let folder_opt = folder.clone();
    let req = harness.dispatch(2, move |c| async move {
        let opts = OpenFileOptions::default()
            .set_directory(true)
            .set_current_folder(file_path(&folder_opt));
        c.open_file(HandleToken::default(), None, None, "Pick Dir", opts)
            .await
    });
    assert_eq!(
        entry_names(&harness.snapshot(req.id).visible_entries),
        vec!["sub"]
    );
    harness.driver.send(Message::Accept(req.id));
    let selected = harness.await_outcome(req).expect("current dir accepted");
    assert_eq!(selected_uris(&selected), vec![uri_of_path(&folder)]);

    let req = harness.dispatch(2, move |c| async move {
        let opts = OpenFileOptions::default()
            .set_directory(true)
            .set_current_folder(file_path(&folder));
        c.open_file(HandleToken::default(), None, None, "Pick Sub", opts)
            .await
    });
    harness
        .driver
        .send(Message::ItemClick(req.id, 0, Modifiers::default()));
    harness.driver.send(Message::Accept(req.id));
    let selected = harness.await_outcome(req).expect("subdir accepted");
    assert_eq!(selected_uris(&selected), vec![uri_of_path(&sub)]);
}

#[test]
fn portal_save_file_default_name_and_overwrite_confirmation() {
    let ws = TestWorkspace::new();
    let existing = ws.write_file("existing.txt", b"old");
    let folder = ws.root().to_path_buf();

    let mut harness = PortalHarness::new();

    let folder_opt = folder.clone();
    let req = harness.dispatch(1, move |c| async move {
        let opts = SaveFileOptions::default()
            .set_current_folder(file_path(&folder_opt))
            .set_current_name("draft.txt");
        c.save_file(HandleToken::default(), None, None, "Save Draft", opts)
            .await
    });
    assert_eq!(harness.snapshot(req.id).save_name, "draft.txt");
    harness.driver.send(Message::Accept(req.id));
    let selected = harness.await_outcome(req).expect("save accepted");
    assert_eq!(
        selected_uris(&selected),
        vec![uri_of_path(&ws.path("draft.txt"))]
    );

    let req = harness.dispatch(1, move |c| async move {
        let opts = SaveFileOptions::default()
            .set_current_folder(file_path(&folder))
            .set_current_name("existing.txt");
        c.save_file(HandleToken::default(), None, None, "Save Existing", opts)
            .await
    });
    harness.driver.send(Message::Accept(req.id));
    assert_eq!(
        harness.snapshot(req.id).replacing,
        Some(vec![existing.clone()])
    );
    harness.driver.send(Message::ConfirmReplace(req.id));
    let selected = harness.await_outcome(req).expect("overwrite accepted");
    assert_eq!(selected_uris(&selected), vec![uri_of_path(&existing)]);
}

#[test]
fn portal_save_file_refuses_existing_folder() {
    let ws = TestWorkspace::new();
    ws.create_dir("folder_taken");
    let folder = ws.root().to_path_buf();

    let mut harness = PortalHarness::new();
    let req = harness.dispatch(1, move |c| async move {
        let opts = SaveFileOptions::default()
            .set_current_folder(file_path(&folder))
            .set_current_name("folder_taken");
        c.save_file(HandleToken::default(), None, None, "Save Folder", opts)
            .await
    });
    harness.driver.send(Message::Accept(req.id));
    let snap = harness.snapshot(req.id);
    assert!(snap.error.is_some());
    assert!(snap.replacing.is_none());

    harness.driver.send(Message::Cancel(req.id));
    let err = harness
        .await_outcome(req)
        .expect_err("cancelled after folder refusal");
    assert!(matches!(err, PortalError::Cancelled(_)));
}

#[test]
fn portal_save_files_returns_uris_and_prompts_on_existing() {
    let ws = TestWorkspace::new();
    let existing = ws.write_file("one.txt", b"existing");
    let folder = ws.root().to_path_buf();

    let mut harness = PortalHarness::new();
    let folder_opt = folder.clone();
    let req = harness.dispatch(1, move |c| async move {
        let opts = SaveFilesOptions::default()
            .set_current_folder(file_path(&folder_opt))
            .set_files([
                file_path(Path::new("one.txt")),
                file_path(Path::new("two.txt")),
            ]);
        c.save_files(HandleToken::default(), None, None, "Save Batch", opts)
            .await
    });

    harness.driver.send(Message::Accept(req.id));
    assert_eq!(
        harness.snapshot(req.id).replacing,
        Some(vec![existing.clone()])
    );

    harness.driver.send(Message::ConfirmReplace(req.id));
    let selected = harness.await_outcome(req).expect("save files accepted");
    assert_eq!(
        selected_uris(&selected),
        vec![uri_of_path(&existing), uri_of_path(&ws.path("two.txt"))]
    );
}

#[test]
fn portal_glob_and_mime_filters_switch_entries_and_report_chosen_filter() {
    let ws = TestWorkspace::new();
    ws.create_dir("subdir");
    ws.write_file("notes.txt", b"plain text");
    let photo = ws.write_file("photo.png", b"\x89PNG\r\n\x1a\n");
    ws.write_file("blob.bin", b"\x00\x01\x02\x03");
    let folder = ws.root().to_path_buf();

    let text_filter = FileFilter::new("Text").glob("*.txt");
    let image_filter = FileFilter::new("Images").mimetype("image/*");
    let choice = Choice::boolean("readonly", "Open read-only", false);

    let mut harness = PortalHarness::new();
    let req = harness.dispatch(4, move |c| async move {
        let opts = OpenFileOptions::default()
            .set_current_folder(file_path(&folder))
            .set_filters([text_filter, image_filter])
            .set_choices([choice]);
        c.open_file(HandleToken::default(), None, None, "Filtered Open", opts)
            .await
    });

    assert_eq!(
        entry_names(&harness.snapshot(req.id).visible_entries),
        vec!["subdir", "notes.txt"]
    );

    harness.driver.send(Message::SelectFilter(req.id, 1));
    let snap = harness.snapshot(req.id);
    assert_eq!(snap.active_filter, 1);
    assert_eq!(
        entry_names(&snap.visible_entries),
        vec!["subdir", "photo.png"]
    );

    harness
        .driver
        .send(Message::SetChoice(req.id, "readonly".into(), "true".into()));
    let photo_idx = index_in(&snap, "photo.png");
    harness
        .driver
        .send(Message::ItemClick(req.id, photo_idx, Modifiers::default()));
    harness.driver.send(Message::Accept(req.id));

    let selected = harness.await_outcome(req).expect("filtered open accepted");
    assert_eq!(selected_uris(&selected), vec![uri_of_path(&photo)]);
    assert_eq!(
        selected.choices(),
        &[("readonly".to_owned(), "true".to_owned())]
    );
    assert_eq!(
        serialized_filter_label(&selected).as_deref(),
        Some("Images")
    );
}

#[test]
fn portal_cancel_escape_and_request_close_handling() {
    let ws = TestWorkspace::new();
    ws.write_file("file.txt", b"data");
    let folder = ws.root().to_path_buf();

    let mut harness = PortalHarness::new();

    // Explicit Cancel returns PortalError::Cancelled.
    let folder_opt = folder.clone();
    let req = harness.dispatch(1, move |c| async move {
        let opts = OpenFileOptions::default().set_current_folder(file_path(&folder_opt));
        c.open_file(HandleToken::default(), None, None, "Cancel Me", opts)
            .await
    });
    harness.driver.send(Message::Cancel(req.id));
    assert!(harness.driver.with(PortalApp::session_ids).is_empty());
    assert!(matches!(
        harness.await_outcome(req),
        Err(PortalError::Cancelled(_))
    ));

    // Last Escape cancels session cleanly.
    let folder_opt = folder.clone();
    let req = harness.dispatch(1, move |c| async move {
        let opts = OpenFileOptions::default().set_current_folder(file_path(&folder_opt));
        c.open_file(HandleToken::default(), None, None, "Escape Me", opts)
            .await
    });
    harness.driver.send(Message::EscapePressed(req.id));
    assert!(harness.driver.with(PortalApp::session_ids).is_empty());
    assert!(matches!(
        harness.await_outcome(req),
        Err(PortalError::Cancelled(_))
    ));

    // Request close aborts the caller request (dropping reply_rx) and closes the session.
    let token = HandleToken::default();
    let close_token = token.clone();
    let req = harness.dispatch(1, move |c| async move {
        let opts = OpenFileOptions::default().set_current_folder(file_path(&folder));
        c.open_file(token, None, None, "Close Me", opts).await
    });
    let chooser = Arc::clone(&harness.chooser);
    let close_task = meridian_loop::Task::start(async move {
        chooser.close(close_token).await;
    });
    drop(req);
    harness
        .driver
        .run_until("session closed on request abort", |d| {
            d.with(PortalApp::session_ids).is_empty()
        });
    drop(close_task);
}

#[test]
fn portal_chooser_layout_across_desktop_and_narrow_viewports() {
    let ws = TestWorkspace::new();
    ws.write_file("sample.txt", b"hello");
    let folder = ws.root().to_path_buf();

    let mut harness = PortalHarness::new();
    let req = harness.dispatch(1, move |c| async move {
        let opts = SaveFileOptions::default()
            .set_current_folder(file_path(&folder))
            .set_current_name("out.txt");
        c.save_file(HandleToken::default(), None, None, "Responsive Save", opts)
            .await
    });

    for (width, height, expect_narrow) in [(1280.0, 800.0, false), (420.0, 720.0, true)] {
        harness.driver.resize(width, height);
        harness.driver.run_until("chooser viewport sized", |d| {
            d.with(|app| {
                app.session_snapshot(req.id)
                    .is_some_and(|s| s.chrome_size == Some((width, height)))
            })
        });
        assert_eq!(harness.snapshot(req.id).narrow, expect_narrow);
        assert!(harness.driver.shows("sample.txt"));

        // New Folder dialog opens and cancels cleanly at both viewports.
        harness.driver.send(Message::OpenNewFolder(req.id));
        assert!(harness.driver.shows(&tr!("new-folder")));
        harness.driver.press_as(Role::Button, &tr!("cancel"));
        assert!(harness.driver.shows("sample.txt"));
    }

    harness.driver.send(Message::Cancel(req.id));
    assert!(matches!(
        harness.await_outcome(req),
        Err(PortalError::Cancelled(_))
    ));
}

#[test]
fn portal_noop_message_skips_view_rebuild() {
    let mut captured = None;
    let _driver = AppDriver::new(|sender| {
        captured = Some(sender.clone());
        PortalApp::headless(sender, None)
    });
    let mut app = PortalApp::headless(captured.expect("captured sender"), None);
    assert!(!App::update_changed(&mut app, Message::Noop));
}

#[test]
fn portal_toolbar_location_and_search_input_flows() {
    let ws = TestWorkspace::new();
    let docs = ws.create_dir("Documents");
    ws.write_file("Documents/budget.csv", b"1,2");
    ws.write_file("readme.md", b"hi");
    let folder = ws.root().to_path_buf();

    let mut harness = PortalHarness::new();
    let req = harness.dispatch(2, move |c| async move {
        let opts = OpenFileOptions::default().set_current_folder(file_path(&folder));
        c.open_file(HandleToken::default(), None, None, "Toolbar Check", opts)
            .await
    });

    harness.driver.shortcut("<Control>l");
    harness
        .driver
        .type_into_key("location-bar", &docs.display().to_string());
    harness.driver.shortcut("Return");
    harness
        .driver
        .run_until("chooser navigated to Documents", |d| {
            d.with(|app| {
                app.session_snapshot(req.id).is_some_and(|s| {
                    s.location == Location::Path(docs.clone()) && s.raw_entry_count == 1
                })
            })
        });
    assert_eq!(
        entry_names(&harness.snapshot(req.id).visible_entries),
        vec!["budget.csv"]
    );

    harness.driver.shortcut("<Control>l");
    harness.driver.shortcut("Escape");
    assert_eq!(harness.snapshot(req.id).location, Location::Path(docs));

    harness.driver.shortcut("<Control>f");
    harness.driver.type_into_key("search-bar", "budget");
    harness.driver.run_until("chooser search matched", |d| {
        d.with(|app| {
            app.session_snapshot(req.id)
                .is_some_and(|s| entry_names(&s.visible_entries) == vec!["budget.csv"])
        })
    });
    harness.driver.shortcut("Escape");
    assert!(
        harness
            .driver
            .with(PortalApp::session_ids)
            .contains(&req.id)
    );

    harness.driver.send(Message::Cancel(req.id));
    assert!(matches!(
        harness.await_outcome(req),
        Err(PortalError::Cancelled(_))
    ));
}
