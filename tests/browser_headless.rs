//! Headless integration tests for the file manager window, selection,
//! keyboard flows, file operations, and responsive layout invariants.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::{TestWorkspace, entry_names};
use meridian_desktop::exec::uri_of_path;
use meridian_toolkit::testing::AppDriver;
use meridian_toolkit::{App, ClipboardFiles, Modifiers, Role};
use spiral_core::enums::SortKey;
use spiral_core::location::Location;
use spiral_core::ops::{ErrorChoice, Question, Verb};
use spiral_core::tr;
use spiral_core::ui::SpiralApp;
use spiral_core::ui::state::{Message, Pasting, Reply, WindowDialog, WindowId};

/// Restores `0o755` permissions on a directory when dropped so tempdir cleanup
/// always succeeds even if a test fails mid-assertion.
struct ReadOnlyDirGuard {
    path: PathBuf,
}

impl ReadOnlyDirGuard {
    fn lock(path: PathBuf) -> Self {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o555))
            .expect("set read-only directory mode");
        Self { path }
    }
}

impl Drop for ReadOnlyDirGuard {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o755));
    }
}

fn is_root_uid() -> bool {
    rustix::process::getuid().is_root()
}

fn spawn_browser(root: &Path) -> (AppDriver<SpiralApp>, WindowId) {
    let start = root.to_path_buf();
    let mut driver =
        AppDriver::new(move |sender| SpiralApp::headless(sender, Location::Path(start)));
    let wid = driver.with(|app| app.windows()[0].id);
    wait_loaded(&mut driver, &Location::Path(root.to_path_buf()));
    (driver, wid)
}

fn wait_loaded(driver: &mut AppDriver<SpiralApp>, expected: &Location) {
    driver.run_until("pane folder loaded", |d| {
        d.with(|app| {
            let pane = app.windows()[0].pane();
            pane.location == *expected && pane.listed && !pane.loading
        })
    });
}

fn wait_search_done(driver: &mut AppDriver<SpiralApp>) {
    driver.run_until("search completed", |d| {
        d.with(|app| {
            let pane = app.windows()[0].pane();
            !pane.searching && pane.search_results.is_some()
        })
    });
}

fn wait_jobs_idle(driver: &mut AppDriver<SpiralApp>) {
    driver.run_until("background jobs idle", |d| {
        d.with(|app| app.jobs().running() == 0 && app.pending_question().is_none())
    });
}

fn visible_names(driver: &AppDriver<SpiralApp>) -> Vec<String> {
    driver.with(|app| entry_names(app.windows()[0].pane().visible_entries()))
}

fn selected_indices(driver: &AppDriver<SpiralApp>) -> Vec<usize> {
    driver.with(|app| app.windows()[0].pane().selection.chosen().collect())
}

fn index_of(driver: &AppDriver<SpiralApp>, name: &str) -> usize {
    visible_names(driver)
        .iter()
        .position(|n| n == name)
        .unwrap_or_else(|| panic!("entry {name:?} missing from {:?}", visible_names(driver)))
}

fn ctrl() -> Modifiers {
    Modifiers {
        control: true,
        ..Modifiers::default()
    }
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Modifiers::default()
    }
}

#[test]
fn listing_sorting_reversed_and_folders_first() {
    let ws = TestWorkspace::new();
    ws.create_dir("zeta_dir");
    ws.create_dir("alpha_dir");
    ws.write_file("beta.txt", b"1234567890");
    ws.write_file("gamma.log", b"12");
    ws.write_file("aardvark.txt", b"12345");

    let (mut driver, wid) = spawn_browser(ws.root());

    assert_eq!(
        visible_names(&driver),
        vec![
            "alpha_dir",
            "zeta_dir",
            "aardvark.txt",
            "beta.txt",
            "gamma.log"
        ]
    );

    driver.send(Message::SetSort(wid, SortKey::Name, true));
    assert_eq!(
        visible_names(&driver),
        vec![
            "zeta_dir",
            "alpha_dir",
            "gamma.log",
            "beta.txt",
            "aardvark.txt"
        ]
    );

    driver.send(Message::SetSort(wid, SortKey::Size, true));
    let names = visible_names(&driver);
    assert_eq!(&names[2..], &["beta.txt", "aardvark.txt", "gamma.log"]);

    driver.send(Message::ToggleSortColumn(wid, SortKey::Type));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        let types: Vec<String> = pane.visible_entries()[2..]
            .iter()
            .map(|e| e.type_description())
            .collect();
        pane.sort_key == SortKey::Type
            && !pane.sort_reversed
            && types.windows(2).all(|w| w[0] <= w[1])
    }));
    driver.send(Message::ToggleSortColumn(wid, SortKey::Type));
    assert!(driver.with(|app| app.windows()[0].pane().sort_reversed));

    driver.send(Message::SetSort(wid, SortKey::Name, false));
    driver.send(Message::PrefFoldersFirst);
    assert_eq!(
        visible_names(&driver),
        vec![
            "aardvark.txt",
            "alpha_dir",
            "beta.txt",
            "gamma.log",
            "zeta_dir"
        ]
    );
}

#[test]
fn hidden_files_toggle_and_search_filtering() {
    let ws = TestWorkspace::new();
    ws.write_file("report.txt", b"top");
    ws.write_file("notes.md", b"other");
    ws.write_file(".secret.txt", b"hidden");
    ws.write_file("nested/report_inner.txt", b"deep");

    let (mut driver, wid) = spawn_browser(ws.root());
    assert!(!visible_names(&driver).iter().any(|n| n == ".secret.txt"));

    driver.send(Message::ToggleHidden(wid));
    driver.run_until("hidden entries loaded", |d| {
        visible_names(d).iter().any(|n| n == ".secret.txt")
    });

    driver.send(Message::ToggleHidden(wid));
    driver.run_until("hidden entries concealed again", |d| {
        !visible_names(d).iter().any(|n| n == ".secret.txt")
    });

    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "report".into()));
    wait_search_done(&mut driver);

    let hits = visible_names(&driver);
    assert!(hits.iter().any(|n| n == "report.txt"));
    assert!(hits.iter().any(|n| n == "report_inner.txt"));
    assert!(!hits.iter().any(|n| n == "notes.md"));

    driver.send(Message::ClearSearch(wid));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.search_open && pane.search_results.is_none()
    }));
    assert!(visible_names(&driver).iter().any(|n| n == "notes.md"));
}

#[test]
fn navigation_history_parent_and_location_entry() {
    let ws = TestWorkspace::new();
    let child = ws.create_dir("child");
    let grandchild = ws.create_dir("child/grandchild");
    ws.write_file("child/grandchild/leaf.txt", b"leaf");

    let root_loc = Location::Path(ws.root().to_path_buf());
    let child_loc = Location::Path(child);
    let grand_loc = Location::Path(grandchild.clone());

    let (mut driver, wid) = spawn_browser(ws.root());

    driver.send(Message::Navigate(wid, 0, child_loc.clone()));
    wait_loaded(&mut driver, &child_loc);
    driver.send(Message::Navigate(wid, 0, grand_loc.clone()));
    wait_loaded(&mut driver, &grand_loc);

    driver.send(Message::GoBack(wid));
    wait_loaded(&mut driver, &child_loc);
    driver.send(Message::GoBack(wid));
    wait_loaded(&mut driver, &root_loc);
    driver.send(Message::GoForward(wid));
    wait_loaded(&mut driver, &child_loc);
    driver.send(Message::GoUp(wid));
    wait_loaded(&mut driver, &root_loc);

    driver.send(Message::StartEditLocation(wid));
    assert!(driver.with(|app| app.windows()[0].pane().location_editing));
    driver.send(Message::EditLocationInput(wid, uri_of_path(&grandchild)));
    driver.send(Message::SubmitLocation(wid));
    wait_loaded(&mut driver, &grand_loc);
    assert_eq!(visible_names(&driver), vec!["leaf.txt"]);

    // Blank input rejects without navigating and surfaces a toast.
    driver.send(Message::StartEditLocation(wid));
    driver.send(Message::EditLocationInput(wid, "   ".into()));
    driver.send(Message::SubmitLocation(wid));
    assert!(driver.with(|app| {
        let win = &app.windows()[0];
        !win.pane().location_editing && win.pane().location == grand_loc && win.toast.is_some()
    }));

    // Nonexistent path navigates and reports a folder-read error cleanly.
    let missing_loc = Location::Path(ws.path("does-not-exist"));
    driver.send(Message::StartEditLocation(wid));
    driver.send(Message::EditLocationInput(
        wid,
        ws.path("does-not-exist").display().to_string(),
    ));
    driver.send(Message::SubmitLocation(wid));
    driver.run_until("missing folder error reported", |d| {
        d.with(|app| {
            let pane = app.windows()[0].pane();
            pane.location == missing_loc && !pane.loading && pane.error.is_some()
        })
    });
}

#[test]
fn selection_click_shift_range_ctrl_toggle_select_all_and_clear() {
    let ws = TestWorkspace::new();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        ws.write_file(name, b"x");
    }

    let (mut driver, wid) = spawn_browser(ws.root());
    assert_eq!(
        visible_names(&driver),
        vec!["a.txt", "b.txt", "c.txt", "d.txt"]
    );

    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    assert_eq!(selected_indices(&driver), vec![0]);

    driver.send(Message::ItemClick(wid, 0, 2, shift()));
    assert_eq!(selected_indices(&driver), vec![0, 1, 2]);

    driver.send(Message::ItemClick(wid, 0, 1, ctrl()));
    assert_eq!(selected_indices(&driver), vec![0, 2]);

    driver.send(Message::ItemClick(wid, 0, 3, ctrl()));
    assert_eq!(selected_indices(&driver), vec![0, 2, 3]);

    driver.send(Message::SelectAll(wid));
    assert_eq!(selected_indices(&driver), vec![0, 1, 2, 3]);

    driver.send(Message::ClearSelection(wid));
    assert_eq!(selected_indices(&driver), Vec::<usize>::new());
}

#[test]
fn keyboard_step_home_end_and_enter_navigation() {
    let ws = TestWorkspace::new();
    let alpha_dir = ws.create_dir("alpha_dir");
    ws.write_file("alpha_dir/inside.txt", b"inside");
    ws.write_file("beta.txt", b"b");
    ws.write_file("delta.txt", b"d");
    ws.write_file("gamma.txt", b"g");

    let (mut driver, wid) = spawn_browser(ws.root());
    let root_loc = Location::Path(ws.root().to_path_buf());
    let alpha_loc = Location::Path(alpha_dir);

    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
    assert_eq!(selected_indices(&driver), vec![1]);

    // End and Home targets.
    driver.send(Message::Step(wid, 0, 3, Modifiers::default()));
    assert_eq!(selected_indices(&driver), vec![3]);
    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    assert_eq!(selected_indices(&driver), vec![0]);

    // Ctrl+Step moves cursor without replacing selection; Ctrl+Space toggles cursor.
    driver.send(Message::Step(wid, 0, 2, ctrl()));
    assert_eq!(selected_indices(&driver), vec![0]);
    driver.send(Message::ToggleCursor(wid));
    assert_eq!(selected_indices(&driver), vec![0, 2]);

    // Enter activates selected directory; parent returns to root.
    driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenSelected(wid));
    wait_loaded(&mut driver, &alpha_loc);
    assert_eq!(visible_names(&driver), vec!["inside.txt"]);

    driver.send(Message::GoUp(wid));
    wait_loaded(&mut driver, &root_loc);
}

#[test]
fn keyboard_rename_delete_and_type_ahead_search() {
    let ws = TestWorkspace::new();
    ws.write_file("beta.txt", b"b");
    ws.write_file("gamma.txt", b"g");

    let (mut driver, wid) = spawn_browser(ws.root());
    let beta_idx = index_of(&driver, "beta.txt");
    driver.send(Message::Step(wid, 0, beta_idx, Modifiers::default()));

    // F2 opens rename dialog populated with selected entry name.
    driver.send(Message::OpenRename(wid));
    assert!(driver.with(|app| matches!(
        &app.windows()[0].dialog,
        Some(WindowDialog::Rename { name, .. }) if name == "beta.txt"
    )));
    driver.send(Message::DismissDialog(wid));

    // Shift+Delete opens permanent delete confirmation.
    driver.send(Message::AskDeleteSelected(wid));
    assert!(driver.with(|app| matches!(
        &app.windows()[0].dialog,
        Some(WindowDialog::ConfirmDelete { paths }) if paths == &[ws.path("beta.txt")]
    )));
    driver.send(Message::DismissDialog(wid));

    // Type-ahead opens search and filters to matching entry.
    driver.send(Message::TypeToSearch(wid, "gam".into()));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["gamma.txt"]);
}

#[test]
fn escape_dismissal_chain_clears_overlays_in_order() {
    let ws = TestWorkspace::new();
    ws.write_file("a.txt", b"a");
    ws.write_file("b.txt", b"b");

    let (mut driver, wid) = spawn_browser(ws.root());

    driver.send(Message::EnterSelectionMode(wid));
    driver.send(Message::StartEditLocation(wid));
    driver.send(Message::OpenNewFolder(wid));
    driver.send(Message::OpenBgMenu(wid, 0, (40.0, 40.0)));

    assert!(driver.with(|app| {
        let w = &app.windows()[0];
        w.context_menu.is_some()
            && w.dialog.is_some()
            && w.pane().location_editing
            && w.pane().selection_mode
    }));

    driver.send(Message::DismissMenu(wid));
    assert!(driver.with(|app| {
        let w = &app.windows()[0];
        w.context_menu.is_none() && w.dialog.is_some()
    }));

    driver.send(Message::DismissDialog(wid));
    assert!(driver.with(|app| {
        let w = &app.windows()[0];
        w.dialog.is_none() && w.pane().location_editing
    }));

    driver.send(Message::CancelEditLocation(wid));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.location_editing && pane.selection_mode
    }));

    driver.send(Message::ToggleSearch(wid));
    assert!(driver.with(|app| app.windows()[0].pane().search_open));
    driver.send(Message::ClearSearch(wid));
    assert!(driver.with(|app| !app.windows()[0].pane().search_open));

    driver.send(Message::ExitSelectionMode(wid));
    assert!(driver.with(|app| !app.windows()[0].pane().selection_mode));
}

fn transfer_files(
    driver: &mut AppDriver<SpiralApp>,
    wid: WindowId,
    pasting: Pasting,
    sources: &[PathBuf],
    cut: bool,
) {
    let uris = sources.iter().map(|p| uri_of_path(p)).collect();
    driver.send(Message::ClipboardFilesReady(
        wid,
        pasting,
        Some(ClipboardFiles { uris, cut }),
    ));
}

#[test]
fn file_ops_create_folder_rename_copy_and_move() {
    let ws = TestWorkspace::new();
    ws.write_file("alpha.txt", b"alpha-body");
    ws.write_file("beta.txt", b"beta-body");

    let (mut driver, wid) = spawn_browser(ws.root());
    let docs_dir = ws.path("docs");

    driver.send(Message::OpenNewFolder(wid));
    driver.send(Message::NewFolderInput(wid, "docs".into()));
    driver.send(Message::ConfirmNewFolder(wid));
    wait_jobs_idle(&mut driver);
    assert!(docs_dir.is_dir());
    driver.run_until("created folder listed", |d| {
        visible_names(d).iter().any(|n| n == "docs")
    });

    let alpha_idx = index_of(&driver, "alpha.txt");
    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    driver.send(Message::OpenRename(wid));
    driver.send(Message::RenameInput(wid, "alpha_renamed.txt".into()));
    driver.send(Message::ConfirmRename(wid));
    wait_jobs_idle(&mut driver);
    let renamed = ws.path("alpha_renamed.txt");
    assert!(!ws.path("alpha.txt").exists());
    assert_eq!(fs::read(&renamed).expect("read renamed"), b"alpha-body");

    transfer_files(
        &mut driver,
        wid,
        Pasting::Into(docs_dir.clone()),
        std::slice::from_ref(&renamed),
        false,
    );
    wait_jobs_idle(&mut driver);
    assert!(renamed.exists());
    assert_eq!(
        fs::read(docs_dir.join("alpha_renamed.txt")).expect("read copied"),
        b"alpha-body"
    );

    transfer_files(
        &mut driver,
        wid,
        Pasting::Into(docs_dir.clone()),
        &[ws.path("beta.txt")],
        true,
    );
    wait_jobs_idle(&mut driver);
    assert!(!ws.path("beta.txt").exists());
    assert_eq!(
        fs::read(docs_dir.join("beta.txt")).expect("read moved"),
        b"beta-body"
    );
}

#[test]
fn file_ops_trash_undo_and_permanent_delete() {
    let ws = TestWorkspace::new();
    ws.write_file("gamma.txt", b"gamma-body");
    ws.write_file("delta.txt", b"delta-body");

    let (mut driver, wid) = spawn_browser(ws.root());

    let gamma_idx = index_of(&driver, "gamma.txt");
    driver.send(Message::ItemClick(wid, 0, gamma_idx, Modifiers::default()));
    driver.send(Message::TrashSelected(wid));
    driver.run_until("gamma trashed or permanent-delete prompted", |d| {
        d.with(|app| app.jobs().running() == 0 || app.pending_question().is_some())
    });
    if driver.with(|app| {
        matches!(
            app.pending_question(),
            Some(Question::PermanentDelete { .. })
        )
    }) {
        driver.send(Message::Answer(Reply::Delete(true)));
        wait_jobs_idle(&mut driver);
        assert!(!ws.path("gamma.txt").exists());
    } else {
        assert!(!ws.path("gamma.txt").exists());
        driver.send(Message::Undo(wid));
        wait_jobs_idle(&mut driver);
        assert_eq!(
            fs::read(ws.path("gamma.txt")).expect("read restored"),
            b"gamma-body"
        );
    }

    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    driver.run_until("delta listed", |d| {
        visible_names(d).iter().any(|n| n == "delta.txt")
    });
    let delta_idx = index_of(&driver, "delta.txt");
    driver.send(Message::ItemClick(wid, 0, delta_idx, Modifiers::default()));
    driver.send(Message::AskDeleteSelected(wid));
    driver.send(Message::ConfirmDelete(wid));
    wait_jobs_idle(&mut driver);
    assert!(!ws.path("delta.txt").exists());
}

fn expect_copy_error_and_cancel(
    driver: &mut AppDriver<SpiralApp>,
    wid: WindowId,
    pasting: Pasting,
    source: PathBuf,
    what: &str,
) {
    transfer_files(driver, wid, pasting, &[source], false);
    driver.run_until(what, |d| {
        d.with(|app| {
            matches!(
                app.pending_question(),
                Some(Question::Error {
                    verb: Verb::Copying,
                    ..
                })
            )
        })
    });
    driver.send(Message::Answer(Reply::Error(ErrorChoice::Cancel)));
    wait_jobs_idle(driver);
}

#[test]
fn file_ops_error_handling_missing_paths_and_read_only_parent() {
    let ws = TestWorkspace::new();
    let existing = ws.write_file("present.txt", b"ok");
    let readonly_dir = ws.create_dir("readonly");

    let (mut driver, wid) = spawn_browser(ws.root());

    expect_copy_error_and_cancel(
        &mut driver,
        wid,
        Pasting::Here,
        ws.path("missing-source.txt"),
        "missing source error prompted",
    );
    expect_copy_error_and_cancel(
        &mut driver,
        wid,
        Pasting::Into(ws.path("missing-destination")),
        existing,
        "missing destination error prompted",
    );

    let _guard = ReadOnlyDirGuard::lock(readonly_dir.clone());
    let ro_loc = Location::Path(readonly_dir.clone());
    driver.send(Message::Navigate(wid, 0, ro_loc.clone()));
    wait_loaded(&mut driver, &ro_loc);

    driver.send(Message::OpenNewFolder(wid));
    driver.send(Message::NewFolderInput(wid, "blocked".into()));
    driver.send(Message::ConfirmNewFolder(wid));
    wait_jobs_idle(&mut driver);

    if !is_root_uid() {
        assert!(
            !readonly_dir.join("blocked").exists(),
            "read-only parent must reject creating child folder"
        );
        assert!(
            driver.with(|app| app.windows()[0].toast.is_some()),
            "failed folder creation should report an error toast"
        );
    }
}

#[test]
fn layout_invariants_across_desktop_and_narrow_viewports() {
    let ws = TestWorkspace::new();
    ws.write_file("document.txt", b"hello");

    let (mut driver, wid) = spawn_browser(ws.root());

    // Desktop viewport (1280x800).
    driver.resize(1280.0, 800.0);
    driver.run_until("desktop chrome sized", |d| {
        d.with(|app| app.windows()[0].window_size == Some((1280.0, 800.0)))
    });
    assert!(driver.with(|app| {
        let win = &app.windows()[0];
        !win.narrow && !win.edit_left_out
    }));
    assert!(driver.shows(&tr!("home")));
    assert!(driver.shows("document.txt"));

    driver.send(Message::ToggleSplitPane(wid));
    driver.run_until("split pane measured within desktop viewport", |d| {
        d.with(|app| {
            let width = app.windows()[0].tab().split_width;
            width > 0.0 && width <= 1280.0
        })
    });
    driver.send(Message::ToggleSplitPane(wid));

    // Narrow viewport (420x720).
    driver.resize(420.0, 720.0);
    driver.run_until("narrow chrome sized", |d| {
        d.with(|app| app.windows()[0].window_size == Some((420.0, 720.0)))
    });
    assert!(driver.with(|app| app.windows()[0].narrow));
    assert!(driver.shows("document.txt"));

    // Sidebar overlay opens and dismisses cleanly in narrow mode.
    driver.shortcut("F9");
    assert!(driver.shows(&tr!("home")));
    driver.shortcut("Escape");
    assert!(driver.shows("document.txt"));
}

fn verify_dialog_cycle(
    driver: &mut AppDriver<SpiralApp>,
    open_msg: Message,
    expected_title: &str,
    expected_selected: &[usize],
) {
    driver.send(open_msg);
    assert!(driver.with(|app| app.windows()[0].dialog.is_some()));
    assert!(
        driver.shows(expected_title),
        "dialog title {expected_title:?} should render in described view tree"
    );
    driver.press_as(Role::Button, &tr!("cancel"));
    assert!(driver.with(|app| app.windows()[0].dialog.is_none()));
    assert_eq!(selected_indices(driver), expected_selected);
}

#[test]
fn dialog_open_close_invariants_across_desktop_and_narrow_viewports() {
    let ws = TestWorkspace::new();
    ws.write_file("alpha.txt", b"a");
    ws.write_file("beta.txt", b"b");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));

    for (width, height) in [(1280.0, 800.0), (420.0, 720.0)] {
        driver.resize(width, height);
        driver.run_until("viewport sized for dialog check", |d| {
            d.with(|app| app.windows()[0].window_size == Some((width, height)))
        });

        verify_dialog_cycle(
            &mut driver,
            Message::OpenNewFolder(wid),
            &tr!("new-folder"),
            &[0],
        );
        verify_dialog_cycle(&mut driver, Message::OpenRename(wid), &tr!("rename"), &[0]);
        verify_dialog_cycle(
            &mut driver,
            Message::OpenConnectServer(wid),
            &tr!("connect-to-server"),
            &[0],
        );
        verify_dialog_cycle(
            &mut driver,
            Message::AskDeleteSelected(wid),
            &tr!("delete-permanently-2"),
            &[0],
        );

        // Pane interaction remains responsive after closing dialogs.
        driver.send(Message::Step(wid, 0, 1, Modifiers::default()));
        assert_eq!(selected_indices(&driver), vec![1]);
        driver.send(Message::Step(wid, 0, 0, Modifiers::default()));
        assert_eq!(selected_indices(&driver), vec![0]);
    }
}

#[test]
fn noop_message_skips_view_rebuild() {
    let ws = TestWorkspace::new();
    let mut captured = None;
    let start = ws.root().to_path_buf();
    let _driver = AppDriver::new(|sender| {
        captured = Some(sender.clone());
        SpiralApp::headless(sender, Location::Path(start))
    });
    let mut app = SpiralApp::headless(
        captured.expect("captured sender"),
        Location::Path(ws.root().to_path_buf()),
    );
    assert!(!App::update_changed(&mut app, Message::Noop));
}

#[test]
fn toolbar_location_and_search_input_flows() {
    let ws = TestWorkspace::new();
    let docs = ws.create_dir("Documents");
    ws.write_file("Documents/quarterly_report.txt", b"q1");
    ws.write_file("notes.txt", b"top");

    let (mut driver, _wid) = spawn_browser(ws.root());

    driver.shortcut("<Control>l");
    assert!(driver.with(|app| app.windows()[0].pane().location_editing));
    let prefix = format!("{}/Doc", ws.root().display());
    driver.type_into_key("location-bar", &prefix);
    driver.run_until("location completion resolved", |d| {
        d.with(|app| app.windows()[0].pane().location_completion.as_deref() == Some("uments/"))
    });
    driver.type_into_key("location-bar", &docs.display().to_string());
    driver.shortcut("Return");
    wait_loaded(&mut driver, &Location::Path(docs.clone()));
    assert!(driver.with(|app| !app.windows()[0].pane().location_editing));
    assert_eq!(visible_names(&driver), vec!["quarterly_report.txt"]);

    driver.shortcut("<Control>l");
    assert!(driver.with(|app| app.windows()[0].pane().location_editing));
    driver.shortcut("Escape");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.location_editing && pane.location == Location::Path(docs.clone())
    }));

    driver.shortcut("<Control>f");
    assert!(driver.with(|app| app.windows()[0].pane().search_open));
    driver.type_into_key("search-bar", "quarterly");
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["quarterly_report.txt"]);
    driver.press_key("clear");
    assert!(driver.with(|app| app.windows()[0].pane().search.text.is_empty()));
    driver.shortcut("Escape");
    assert!(driver.with(|app| !app.windows()[0].pane().search_open));
}
