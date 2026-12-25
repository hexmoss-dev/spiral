//! Headless integration tests for the file manager window, selection,
//! keyboard flows, file operations, and responsive layout invariants.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::{TestWorkspace, entry_names};
use meridian_desktop::exec::uri_of_path;
use meridian_toolkit::testing::AppDriver;
use meridian_toolkit::{App, CheckState, ClipboardFiles, Modifiers, Role};
use spiral_core::enums::{Scope, SortKey, ViewMode};
use spiral_core::file_utils;
use spiral_core::location::Location;
use spiral_core::ops::{ErrorChoice, Question, Verb};
use spiral_core::search::{SearchKind, SearchMatch};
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
            .map(spiral_core::file_utils::FileEntry::type_description)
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

    driver.send(Message::StartEditLocation(wid));
    driver.send(Message::OpenNewFolder(wid));
    driver.send(Message::OpenBgMenu(wid, 0, (40.0, 40.0)));

    assert!(driver.with(|app| {
        let w = &app.windows()[0];
        w.context_menu.is_some() && w.dialog.is_some() && w.pane().location_editing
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
    assert!(driver.with(|app| !app.windows()[0].pane().location_editing));

    driver.send(Message::ToggleSearch(wid));
    assert!(driver.with(|app| app.windows()[0].pane().search_open));
    driver.send(Message::ClearSearch(wid));
    assert!(driver.with(|app| !app.windows()[0].pane().search_open));

    driver.send(Message::EnterSelectionMode(wid));
    assert!(driver.with(|app| app.windows()[0].pane().selection_mode));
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

    let (mut driver, wid) = spawn_browser(ws.root());

    driver.shortcut("<Control>l");
    assert!(driver.with(|app| app.windows()[0].pane().location_editing));
    let prefix = format!("{}/Doc", ws.root().display());
    driver.type_into_key(("location-bar", wid), &prefix);
    driver.run_until("location completion resolved", |d| {
        d.with(|app| app.windows()[0].pane().location_completion.as_deref() == Some("uments/"))
    });
    driver.type_into_key(("location-bar", wid), &docs.display().to_string());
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
    driver.type_into_key(("search-bar", wid), "quarterly");
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["quarterly_report.txt"]);
    driver.press_key("clear");
    assert!(driver.with(|app| app.windows()[0].pane().search.text.is_empty()));
    driver.shortcut("Escape");
    assert!(driver.with(|app| !app.windows()[0].pane().search_open));
}

fn populate_large_dir(ws: &TestWorkspace, prefix: &str, count: usize) {
    for i in 0..count {
        ws.write_file(&format!("{prefix}item_{i:03}.txt"), b"x");
    }
}

#[test]
fn open_item_location_in_current_folder_closes_search_and_reveals_item() {
    let ws = TestWorkspace::new();
    populate_large_dir(&ws, "", 80);
    let target = ws.path("item_075.txt");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    assert!(!driver.shows("item_075.txt"));

    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "item_075".into()));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["item_075.txt"]);

    driver.send(Message::OpenItemLocation(wid, false));
    driver.run_until("search closed and target revealed", |d| {
        d.with(|app| {
            let pane = app.windows()[0].pane();
            !pane.search_open
                && pane.search_results.is_none()
                && pane.location == Location::Path(ws.root().to_path_buf())
                && pane.selected_paths() == [target.clone()]
                && pane.cursor.as_ref() == Some(&target)
        })
    });
    assert!(
        driver.shows("item_075.txt"),
        "target item in same folder must scroll into sight"
    );
}

#[test]
fn open_item_location_scrolls_fresh_folder_and_back_returns_to_search() {
    let ws = TestWorkspace::new();
    populate_large_dir(&ws, "", 80);
    let sub = ws.create_dir("sub");
    populate_large_dir(&ws, "sub/", 80);
    let target = sub.join("item_075.txt");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::List));

    // Scroll down in root, then navigate into sub; sub must start at the top.
    driver.scroll(4000.0);
    assert!(driver.shows("item_079.txt"));
    driver.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
    wait_loaded(&mut driver, &Location::Path(sub.clone()));
    assert!(
        driver.shows("item_000.txt"),
        "opening a folder must start scrolled to its top"
    );

    // Return to root, search, jump to target location, then Backspace back to search.
    driver.send(Message::Navigate(
        wid,
        0,
        Location::Path(ws.root().to_path_buf()),
    ));
    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "item_075".into()));
    wait_search_done(&mut driver);
    let sub_idx = driver.with(|app| {
        app.windows()[0]
            .pane()
            .visible_entries()
            .iter()
            .position(|e| e.path == target)
            .expect("nested item_075 in search results")
    });
    driver.send(Message::ItemClick(wid, 0, sub_idx, Modifiers::default()));
    driver.send(Message::OpenItemLocation(wid, false));
    wait_loaded(&mut driver, &Location::Path(sub));
    assert!(driver.shows("item_075.txt"));

    driver.send(Message::BackOrUp(wid));
    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.search_open
            && pane.search.text == "item_075"
            && pane.selected_paths() == [target.clone()]
    }));
}

#[test]
fn search_keyboard_focus_navigation_and_exit_paths() {
    let ws = TestWorkspace::new();
    let folder = ws.create_dir("alpha_box");
    ws.write_file("alpha_box/child.txt", b"child");
    ws.write_file("alpha_note.txt", b"note");
    ws.write_file("beta.txt", b"beta");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::List));

    // Ctrl+F focuses search bar; Back button is enabled even at history_pos == 0.
    driver.shortcut("<Control>f");
    driver.type_into_key(("search-bar", wid), "alpha");
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["alpha_box", "alpha_note.txt"]);

    // Down from search box moves focus to results; stepping moves to second hit.
    driver.shortcut("Down");
    driver.shortcut("Down");
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![ws.path("alpha_note.txt")]
    );

    // Navigating to the current folder (e.g. via sidebar) closes active search cleanly.
    driver.send(Message::Navigate(
        wid,
        0,
        Location::Path(ws.root().to_path_buf()),
    ));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.search_open
            && pane.search_results.is_none()
            && pane.selected_paths() == [ws.path("alpha_note.txt")]
    }));

    // Opening a searched directory in a separate tab leaves the search tab intact.
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "alpha_box".into()));
    wait_search_done(&mut driver);
    driver.send(Message::OpenInNewTabs(wid));
    wait_loaded(&mut driver, &Location::Path(folder.clone()));
    assert_eq!(driver.with(|app| app.windows()[0].tabs.len()), 2);
    assert_eq!(visible_names(&driver), vec!["child.txt"]);

    // Tab 0 still has the search open; pressing Back button closes search.
    driver.send(Message::SelectTab(wid, 0));
    assert!(driver.with(|app| app.windows()[0].pane().search_open));
    driver.press(&tr!("back"));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.search_open && pane.search_results.is_none()
    }));

    // Opening a searched directory in current tab navigates into it cleanly.
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "alpha_box".into()));
    wait_search_done(&mut driver);
    driver.send(Message::OpenSelected(wid));
    wait_loaded(&mut driver, &Location::Path(folder));
    assert!(driver.with(|app| !app.windows()[0].pane().search_open));
    assert_eq!(visible_names(&driver), vec!["child.txt"]);

    // Toggling recursive search preference refreshes an active search.
    driver.send(Message::Navigate(
        wid,
        0,
        Location::Path(ws.root().to_path_buf()),
    ));
    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "child".into()));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["child.txt"]);

    driver.send(Message::PrefRecursiveSearch(Scope::Never));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), Vec::<String>::new());

    driver.send(Message::PrefRecursiveSearch(Scope::Local));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["child.txt"]);

    // Pressing Escape while a search is running stops it; a second Escape closes search.
    driver.send(Message::SearchInput(wid, "alpha".into()));
    assert!(driver.with(|app| app.windows()[0].pane().searching));
    driver.shortcut("Escape");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.search_open && !pane.searching
    }));
    driver.shortcut("Escape");
    assert!(driver.with(|app| !app.windows()[0].pane().search_open));
}

#[test]
fn open_item_location_reveals_nested_file_and_folder_across_view_modes() {
    let ws = TestWorkspace::new();
    let sub = ws.create_dir("nested");
    populate_large_dir(&ws, "nested/", 80);
    let target_file = sub.join("item_075.txt");
    for i in 0..40 {
        ws.create_dir(&format!("nested/dir_{i:02}"));
    }
    let target_dir = sub.join("dir_38");
    ws.write_file("nested/dir_38/inside.txt", b"ok");

    for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
        let (mut driver, wid) = spawn_browser(ws.root());
        driver.send(Message::SetViewMode(wid, mode));

        // Reveal a nested file far down in a large directory.
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "item_075".into()));
        wait_search_done(&mut driver);
        driver.send(Message::OpenItemLocation(wid, false));
        wait_loaded(&mut driver, &Location::Path(sub.clone()));
        assert!(driver.with(|app| {
            let pane = app.windows()[0].pane();
            !pane.search_open
                && pane.search_results.is_none()
                && pane.selected_paths() == [target_file.clone()]
                && pane.cursor.as_ref() == Some(&target_file)
        }));
        assert!(
            driver.shows("item_075.txt"),
            "revealed file must be visible in {mode:?}"
        );

        // Shift+Step extends selection from the revealed item's anchor.
        let at = index_of(&driver, "item_075.txt");
        driver.send(Message::Step(wid, 0, at + 1, shift()));
        assert_eq!(
            selected_indices(&driver),
            vec![at, at + 1],
            "revealed item must anchor shift-selection in {mode:?}"
        );

        // Return to root and reveal a nested subdirectory in its parent.
        driver.send(Message::Navigate(
            wid,
            0,
            Location::Path(ws.root().to_path_buf()),
        ));
        wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
        driver.send(Message::ToggleSearch(wid));
        driver.send(Message::SearchInput(wid, "dir_38".into()));
        wait_search_done(&mut driver);
        driver.send(Message::OpenItemLocation(wid, false));
        wait_loaded(&mut driver, &Location::Path(sub.clone()));
        assert!(driver.with(|app| {
            let pane = app.windows()[0].pane();
            pane.selected_paths() == [target_dir.clone()]
                && pane.cursor.as_ref() == Some(&target_dir)
        }));
        assert!(
            driver.shows("dir_38"),
            "revealed directory must be visible in {mode:?}"
        );

        // Pressing Enter immediately opens the revealed directory.
        driver.shortcut("Return");
        wait_loaded(&mut driver, &Location::Path(target_dir.clone()));
        assert_eq!(visible_names(&driver), vec!["inside.txt"]);
    }
}

#[test]
fn open_item_location_reveals_hidden_target_in_current_and_other_tab() {
    let ws = TestWorkspace::new();
    let sub = ws.create_dir("sub");
    populate_large_dir(&ws, "sub/", 40);
    let hidden = ws.write_file("sub/.secret_target.txt", b"hidden");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    driver.send(Message::ToggleHidden(wid));
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "secret_target".into()));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec![".secret_target.txt"]);

    // Turn hidden back off in prefs and pane before revealing in another tab.
    driver.with(|_| spiral_core::prefs::change_views(|v| v.show_hidden = false));
    driver.send(Message::OpenItemLocation(wid, true));
    wait_loaded(&mut driver, &Location::Path(sub.clone()));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.show_hidden
            && pane.selected_paths() == [hidden.clone()]
            && pane.cursor.as_ref() == Some(&hidden)
    }));
    assert!(driver.shows(".secret_target.txt"));

    // Back in tab 0, search results stay intact; reveal in current tab with hidden off.
    driver.send(Message::SelectTab(wid, 0));
    driver.send(Message::OpenProperties(
        wid,
        Some(Box::new(file_utils::inspect_path(&hidden, false).unwrap())),
    ));
    driver.send(Message::ToggleHidden(wid));
    driver.send(Message::RevealFromProperties(
        wid,
        sub.clone(),
        Some(hidden.clone()),
    ));
    wait_loaded(&mut driver, &Location::Path(sub));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.show_hidden && pane.selected_paths() == [hidden.clone()]
    }));
}

#[test]
fn clear_search_selects_and_scrolls_to_enclosing_item_and_preserves_cursor() {
    let ws = TestWorkspace::new();
    for i in 0..80 {
        ws.create_dir(&format!("folder_{i:03}"));
    }
    ws.write_file("folder_075/needle.txt", b"deep");
    let holder = ws.path("folder_075");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    assert!(!driver.shows("folder_075"));

    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "needle".into()));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["needle.txt"]);

    driver.send(Message::ClearSearch(wid));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.search_open
            && pane.search_results.is_none()
            && pane.selected_paths() == [holder.clone()]
            && pane.cursor.as_ref() == Some(&holder)
    }));
    assert!(
        driver.shows("folder_075"),
        "clearing search must scroll enclosing folder into sight"
    );
}

#[test]
fn search_refreshes_on_hidden_toggle_and_cleans_up_on_location_edit_or_filter_reset() {
    let ws = TestWorkspace::new();
    let sub = ws.create_dir("zzz_dir");
    ws.write_file("aaa.txt", b"a");
    ws.write_file("public_report.txt", b"pub");
    ws.write_file(".hidden_report.txt", b"sec");

    let (mut driver, wid) = spawn_browser(ws.root());

    // Toggling hidden while searching refreshes search results.
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "report".into()));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["public_report.txt"]);

    driver.send(Message::ToggleHidden(wid));
    driver.run_until("hidden search result appeared", |d| {
        let names = visible_names(d);
        names.iter().any(|n| n == ".hidden_report.txt")
            && names.iter().any(|n| n == "public_report.txt")
    });

    driver.send(Message::ToggleHidden(wid));
    driver.run_until("hidden search result removed", |d| {
        visible_names(d) == vec!["public_report.txt"]
    });

    // Ctrl+L (StartEditLocation) cleanly closes active search results.
    driver.send(Message::StartEditLocation(wid));
    driver.send(Message::CancelEditLocation(wid));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.search_open && pane.search_results.is_none() && !pane.searching
    }));

    // Resetting kind filter back to Any with empty text restores folder selection accurately.
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchKindChanged(wid, SearchKind::Folders));
    wait_search_done(&mut driver);
    assert_eq!(visible_names(&driver), vec!["zzz_dir"]);
    driver.send(Message::SearchKindChanged(wid, SearchKind::Any));
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![sub.clone()]
    );

    // Navigating away resets search filters so the next search starts clean.
    driver.send(Message::SearchKindChanged(wid, SearchKind::Folders));
    driver.send(Message::SearchMatchChanged(wid, SearchMatch::Content));
    driver.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
    wait_loaded(&mut driver, &Location::Path(sub));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.search.kind == SearchKind::Any && pane.search.match_mode == SearchMatch::Name
    }));
}

#[test]
fn search_ignores_stale_batches_and_sorts_duplicate_names_stably() {
    let ws = TestWorkspace::new();
    let a = ws.write_file("alpha/readme.txt", b"a");
    let b = ws.write_file("beta/readme.txt", b"b");
    let other = ws.write_file("gamma/other.txt", b"c");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "readme".into()));
    let generation = driver.with(|app| app.windows()[0].pane().search_gen);

    let entry_a = file_utils::inspect_path(&a, false).unwrap();
    let entry_b = file_utils::inspect_path(&b, false).unwrap();
    let entry_other = file_utils::inspect_path(&other, false).unwrap();

    // Deliver in reverse path order; sorting must break ties by path deterministically.
    driver.send(Message::SearchLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: vec![entry_b.clone(), entry_a.clone()],
        finished: true,
    });
    assert_eq!(
        driver.with(|app| {
            app.windows()[0]
                .pane()
                .visible_entries()
                .iter()
                .map(|e| e.path.clone())
                .collect::<Vec<_>>()
        }),
        vec![a, b]
    );

    // Closing search rejects late batches from the previous generation.
    driver.send(Message::ClearSearch(wid));
    driver.send(Message::SearchLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation,
        entries: vec![entry_other],
        finished: true,
    });
    assert!(driver.with(|app| app.windows()[0].pane().search_results.is_none()));
}

#[test]
fn search_ranks_current_folder_exact_and_prefix_hits_ahead_of_deeper_paths() {
    let ws = TestWorkspace::new();
    let deep_dir = ws.create_dir("a_deep/b_deeper/00_note_folder");
    let deep_exact = ws.write_file("a_deep/b_deeper/note.txt", b"x");
    let sub_exact = ws.write_file("sub/note.txt", b"x");
    let sub_prefix = ws.write_file("sub/notes_draft.txt", b"x");
    let sub_substring = ws.write_file("sub/keynote.txt", b"x");
    let root_exact_dir = ws.create_dir("note");
    let root_exact_stem = ws.write_file("note.txt", b"x");
    let root_prefix_small = ws.write_file("notes_2026.txt", b"12");
    let root_prefix_big = ws.write_file("notes_archive.txt", b"12345678");
    let root_word = ws.write_file("my_note.txt", b"x");
    let root_substring = ws.write_file("keynote.txt", b"x");
    let root_content = ws.write_file("readme.txt", b"contains note inside");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchMatchChanged(wid, SearchMatch::Both));
    driver.send(Message::SearchInput(wid, "note".into()));
    wait_search_done(&mut driver);

    let ranked_paths = |d: &AppDriver<SpiralApp>| -> Vec<PathBuf> {
        d.with(|app| {
            app.windows()[0]
                .pane()
                .visible_entries()
                .iter()
                .map(|e| e.path.clone())
                .collect()
        })
    };

    assert_eq!(
        ranked_paths(&driver),
        vec![
            root_exact_dir.clone(),
            root_exact_stem.clone(),
            root_prefix_small.clone(),
            root_prefix_big.clone(),
            root_word.clone(),
            root_substring.clone(),
            root_content.clone(),
            sub_exact.clone(),
            sub_prefix.clone(),
            sub_substring.clone(),
            deep_exact.clone(),
            deep_dir.clone(),
        ],
        "current-directory exact and prefix matches must outrank shallower and deeper recursive hits"
    );

    // Re-sorting by Size descending reorders ties within the same depth/relevance bucket
    // while preserving shallow and prefix priority over deep entries.
    driver.send(Message::SetSort(wid, SortKey::Size, true));
    assert_eq!(
        ranked_paths(&driver),
        vec![
            root_exact_dir,
            root_exact_stem,
            root_prefix_big,
            root_prefix_small,
            root_word,
            root_substring,
            root_content,
            sub_exact,
            sub_prefix,
            sub_substring,
            deep_exact,
            deep_dir,
        ]
    );
}

#[test]
fn open_item_location_from_same_folder_search_returns_to_search_on_back_and_guards_trash() {
    use meridian_toolkit::OpenTarget;

    let ws = TestWorkspace::new();
    populate_large_dir(&ws, "", 80);
    let target = ws.path("item_075.txt");
    let next_target = ws.path("item_076.txt");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "item_0".into()));
    wait_search_done(&mut driver);

    let idx = index_of(&driver, "item_075.txt");
    driver.send(Message::ItemClick(wid, 0, idx, Modifiers::default()));
    driver.send(Message::OpenItemLocation(wid, false));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.search_open
            && pane.selected_paths() == [target.clone()]
            && pane.cursor.as_ref() == Some(&target)
    }));
    assert!(driver.shows("item_075.txt"));

    // Returning via Backspace restores the search results at row 75 with focus on results.
    driver.send(Message::BackOrUp(wid));
    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.search_open
            && pane.search.text == "item_0"
            && pane.selected_paths() == [target.clone()]
            && pane.cursor.as_ref() == Some(&target)
    }));
    assert!(
        driver.shows("item_075.txt"),
        "returning to search must keep deep result row scrolled into sight"
    );
    driver.shortcut("Down");
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![next_target],
        "focus must return to search results rather than the search input"
    );

    // CLI positional file target without --select opens parent folder and selects the file.
    driver.send(Message::OpenArguments(vec![target.display().to_string()]));
    driver.send(Message::OpenTargets(vec![OpenTarget::Path(target.clone())]));
    driver.run_until("second window revealed file target", |d| {
        d.with(|app| app.windows().len() == 2 && !app.windows()[1].pane().loading)
    });
    assert!(driver.with(|app| {
        let pane = app.windows()[1].pane();
        pane.location == Location::Path(ws.root().to_path_buf())
            && pane.selected_paths() == [target.clone()]
            && pane.cursor.as_ref() == Some(&target)
    }));
    let wid2 = driver.with(|app| app.windows()[1].id);
    driver.send(Message::CloseWindow(wid2));

    // OpenItemLocation inside Trash must not navigate into raw trash storage directories.
    let mut trashed_entry = file_utils::inspect_path(&target, false).unwrap();
    trashed_entry.trash_original = Some(ws.path("restored.txt"));
    let next_gen = driver.with(|app| app.windows()[0].pane().load_gen) + 1;
    let sender = driver.sender();
    sender.send(Message::Navigate(wid, 0, Location::Trash));
    sender.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation: next_gen,
        entries: vec![trashed_entry],
        error: None,
        finished: true,
    });
    driver.settle();
    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.send(Message::OpenItemLocation(wid, false));
    driver.send(Message::OpenItemLocation(wid, true));
    assert_eq!(
        driver.with(|app| (
            app.windows()[0].tabs.len(),
            app.windows()[0].pane().location.clone()
        )),
        (1, Location::Trash)
    );
}

#[test]
fn new_tab_and_new_window_isolate_scroll_reveal_file_targets_and_focus_files() {
    let ws = TestWorkspace::new();
    populate_large_dir(&ws, "", 80);
    let sub = ws.create_dir("sub");
    populate_large_dir(&ws, "sub/", 80);
    let target_file = sub.join("item_075.txt");
    let broken_link = sub.join("zzz_broken_link");
    std::os::unix::fs::symlink(sub.join("missing_target"), &broken_link).unwrap();

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::List));

    // Scroll Tab 0 to bottom and select item_079.txt, then open Tab 1 at the same folder.
    driver.scroll(4000.0);
    assert!(driver.shows("item_079.txt"));
    assert!(!driver.shows("item_000.txt"));
    let bottom_idx = index_of(&driver, "item_079.txt");
    driver.send(Message::ItemClick(wid, 0, bottom_idx, Modifiers::default()));

    driver.send(Message::NewTab(wid, None));
    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    assert!(
        driver.shows("item_000.txt") && !driver.shows("item_079.txt"),
        "newly opened tab at the same folder must start scrolled at the top"
    );

    // Switching back to Tab 0 restores Tab 0's cursor position at the bottom.
    driver.send(Message::SelectTab(wid, 0));
    assert!(
        driver.shows("item_079.txt"),
        "switching back to first tab must restore its independent position"
    );

    // NewTab with a file path opens parent folder and selects, scrolls, and focuses the file.
    driver.send(Message::NewTab(
        wid,
        Some(Location::Path(target_file.clone())),
    ));
    wait_loaded(&mut driver, &Location::Path(sub.clone()));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.location == Location::Path(sub.clone())
            && pane.selected_paths() == [target_file.clone()]
            && pane.cursor.as_ref() == Some(&target_file)
    }));
    assert!(driver.shows("item_075.txt"));
    driver.shortcut("Down");
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![sub.join("item_076.txt")]
    );

    // NewWindow with a broken symlink path opens parent folder and selects the link.
    driver.send(Message::NewWindow(Some(Location::Path(
        broken_link.clone(),
    ))));
    driver.run_until("second window loaded parent for broken symlink", |d| {
        d.with(|app| app.windows().len() == 2 && !app.windows()[1].pane().loading)
    });
    assert!(driver.with(|app| {
        let pane = app.windows()[1].pane();
        pane.location == Location::Path(sub.clone())
            && pane.selected_paths() == [broken_link.clone()]
            && pane.cursor.as_ref() == Some(&broken_link)
    }));
    let wid2 = driver.with(|app| app.windows()[1].id);
    driver.send(Message::CloseWindow(wid2));

    // Navigating to a folder while focus was on toolbar/sidebar moves focus to the pane's files.
    driver.focus(&tr!("search"));
    assert_eq!(driver.focused().as_deref(), Some(tr!("search").as_str()));
    driver.send(Message::Navigate(
        wid,
        0,
        Location::Path(ws.root().to_path_buf()),
    ));
    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    assert_ne!(
        driver.focused().as_deref(),
        Some(tr!("search").as_str()),
        "opening a folder must move keyboard focus out of toolbar/sidebar to the pane"
    );
}

#[test]
fn copy_and_move_select_and_scroll_arrived_files_in_target_pane_and_keep_source_cursor() {
    let ws = TestWorkspace::new();
    let src = ws.create_dir("src");
    let dst = ws.create_dir("dst");
    populate_large_dir(&ws, "src/", 80);
    for i in 0..80 {
        ws.write_file(&format!("dst/dest_{i:03}.txt"), b"d");
    }
    let copied_src = ws.write_file("src/zzz_copied.txt", b"copy");

    let (mut driver, wid) = spawn_browser(&src);
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::Navigate(wid, 1, Location::Path(dst.clone())));
    driver.run_until("right split pane loaded dst", |d| {
        d.with(|app| {
            let p1 = &app.windows()[0].tab().panes[1];
            p1.location == Location::Path(dst.clone()) && p1.listed && !p1.loading
        })
    });
    driver.send(Message::SetViewMode(wid, ViewMode::List));

    // Focus Pane 0 and copy zzz_copied.txt to Pane 1: Pane 1 must select and scroll it into view.
    driver.send(Message::FocusPane(wid, 0));
    let copy_idx = index_of(&driver, "zzz_copied.txt");
    driver.send(Message::ItemClick(wid, 0, copy_idx, Modifiers::default()));
    driver.send(Message::TransferToOtherPane(wid, false));
    wait_jobs_idle(&mut driver);
    let landed_copy = dst.join("zzz_copied.txt");
    driver.run_until("right pane reloaded with copied item selected", |d| {
        d.with(|app| {
            let p1 = &app.windows()[0].tab().panes[1];
            !p1.loading && p1.selected_paths() == [landed_copy.clone()]
        })
    });
    assert!(
        driver.shows("zzz_copied.txt"),
        "destination split pane must scroll arrived copied file into sight"
    );
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![copied_src]
    );

    // Move item_040.txt from Pane 0 to Pane 1: Pane 0's cursor stays at neighbor item_041.txt.
    let move_idx = index_of(&driver, "item_040.txt");
    driver.send(Message::ItemClick(wid, 0, move_idx, Modifiers::default()));
    driver.send(Message::TransferToOtherPane(wid, true));
    wait_jobs_idle(&mut driver);
    let landed_move = dst.join("item_040.txt");
    driver.run_until("both panes reloaded after move", |d| {
        d.with(|app| {
            let tab = app.windows()[0].tab();
            !tab.panes[0].loading
                && !tab.panes[1].loading
                && tab.panes[1].selected_paths() == [landed_move.clone()]
        })
    });
    assert_eq!(
        driver.with(|app| app.windows()[0].tab().panes[0].cursor.clone()),
        Some(src.join("item_041.txt")),
        "moving an item out of source pane must advance cursor to its neighbor instead of losing position"
    );
}

#[test]
fn returning_to_deep_search_result_and_going_up_keep_scroll_selection_and_focus() {
    let ws = TestWorkspace::new();
    for i in 0..80 {
        ws.create_dir(&format!("dir_{i:03}"));
        ws.write_file(&format!("dir_{i:03}/match_{i:03}.txt"), b"hit");
    }
    let deep_dir = ws.path("dir_075");
    let deep_hit = ws.path("dir_075/match_075.txt");
    let next_hit = ws.path("dir_076/match_076.txt");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::SearchInput(wid, "match_".into()));
    wait_search_done(&mut driver);

    let hit_idx = index_of(&driver, "match_075.txt");
    driver.send(Message::ItemClick(wid, 0, hit_idx, Modifiers::default()));
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![deep_hit.clone()]
    );
    driver.send(Message::OpenItemLocation(wid, false));
    wait_loaded(&mut driver, &Location::Path(deep_dir.clone()));

    // Alt+Left back to search must scroll row 75 into sight and focus the results list.
    driver.send(Message::GoBack(wid));
    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![deep_hit]
    );
    assert!(
        driver.shows("match_075.txt"),
        "returning to search must scroll row 75 into sight"
    );
    driver.shortcut("Down");
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![next_hit],
        "Down after returning to search must step results instead of being stolen by search entry"
    );

    // Clear search, enter dir_075, then GoUp (Alt+Up) must select and scroll dir_075 into sight.
    driver.send(Message::ClearSearch(wid));
    driver.send(Message::Navigate(wid, 0, Location::Path(deep_dir.clone())));
    wait_loaded(&mut driver, &Location::Path(deep_dir.clone()));
    driver.send(Message::GoUp(wid));
    wait_loaded(&mut driver, &Location::Path(ws.root().to_path_buf()));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.selected_paths() == [deep_dir.clone()] && pane.cursor.as_ref() == Some(&deep_dir)
    }));
    assert!(
        driver.shows("dir_075"),
        "going up to parent folder must scroll the child folder we came from into sight"
    );
}

#[test]
fn split_pane_shortcuts_f6_transfer_and_window_wide_tab_inheritance() {
    let ws = TestWorkspace::new();
    let left = ws.create_dir("left");
    let right = ws.create_dir("right");
    let other = ws.create_dir("other");
    ws.write_file("left/alpha.txt", b"alpha");
    ws.write_file("left/beta.txt", b"beta");
    ws.write_file("right/existing.txt", b"right");

    let (mut driver, wid) = spawn_browser(&left);
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    driver.send(Message::NewTab(wid, Some(Location::Path(other.clone()))));
    wait_loaded(&mut driver, &Location::Path(other));
    driver.send(Message::SelectTab(wid, 0));

    // F3 splits every tab in the window, and subsequent new tabs inherit split view.
    driver.shortcut("F3");
    assert!(driver.with(|app| { app.windows()[0].tabs.iter().all(|t| t.panes.len() == 2) }));
    driver.shortcut("<Control>t");
    assert_eq!(driver.with(|app| app.windows()[0].tab().panes.len()), 2);
    driver.send(Message::CloseTab(wid, 2));
    driver.send(Message::SelectTab(wid, 0));

    // Navigate Pane 1 to /right while Pane 0 remains at /left.
    driver.send(Message::Navigate(wid, 1, Location::Path(right.clone())));
    driver.run_until("right pane loaded", |d| {
        d.with(|app| {
            let p1 = &app.windows()[0].tab().panes[1];
            p1.location == Location::Path(right.clone()) && p1.listed && !p1.loading
        })
    });
    assert_eq!(driver.with(|app| app.windows()[0].tab().active_pane), 1);

    // F6 switches active pane focus to Pane 0 and transfers keyboard focus to Pane 0's files.
    driver.shortcut("F6");
    assert_eq!(driver.with(|app| app.windows()[0].tab().active_pane), 0);
    driver.shortcut("Down");
    assert_eq!(
        driver.with(|app| app.windows()[0].tab().active_pane),
        0,
        "Down after F6 must step Pane 0 instead of snapping back to Pane 1"
    );
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().selected_paths()),
        vec![left.join("alpha.txt")]
    );

    // Ctrl+Shift+C copies selection to the other pane; Ctrl+Shift+X moves selection there.
    driver.shortcut("<Control><Shift>c");
    wait_jobs_idle(&mut driver);
    assert!(right.join("alpha.txt").exists());
    assert!(left.join("alpha.txt").exists());

    let beta_idx = index_of(&driver, "beta.txt");
    driver.send(Message::ItemClick(wid, 0, beta_idx, Modifiers::default()));
    driver.shortcut("<Control><Shift>x");
    wait_jobs_idle(&mut driver);
    assert!(right.join("beta.txt").exists());
    assert!(!left.join("beta.txt").exists());

    // Narrowing below 600 px while Pane 1 is active collapses cleanly to Pane 0,
    // and widening back restores Pane 1 at /right.
    driver.shortcut("F6");
    assert_eq!(driver.with(|app| app.windows()[0].tab().active_pane), 1);
    driver.resize(480.0, 640.0);
    assert_eq!(
        driver.with(|app| (
            app.windows()[0].tab().active_pane,
            app.windows()[0].pane().location.clone()
        )),
        (0, Location::Path(left))
    );
    driver.resize(960.0, 640.0);
    assert_eq!(
        driver.with(|app| (
            app.windows()[0].tab().active_pane,
            app.windows()[0].pane().location.clone()
        )),
        (1, Location::Path(right))
    );
}

fn make_computer_disk(
    id: &str,
    name: &str,
    mp: PathBuf,
    group: spiral_core::disks::DeviceGroup,
    is_system: bool,
) -> spiral_core::disks::DiskDevice {
    let removable = group == spiral_core::disks::DeviceGroup::Removable;
    spiral_core::disks::DiskDevice {
        id: id.to_owned(),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: name.to_owned(),
        mount_point: Some(mp),
        device_path: Some(format!("/dev/{id}")),
        fs_type: if removable { "ext4" } else { "btrfs" }.to_owned(),
        icon_name: if removable {
            "drive-removable-media"
        } else {
            "drive-harddisk"
        }
        .to_owned(),
        group,
        is_system,
        is_mounted: true,
        is_encrypted: false,
        can_eject: removable,
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: Some(if removable { 4 << 30 } else { 114 << 30 }),
        total_bytes: Some(if removable { 8 << 30 } else { 252 << 30 }),
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    }
}

fn assert_inactive_pane_drop_sort_and_filter(
    driver: &mut AppDriver<SpiralApp>,
    wid: WindowId,
    ws: &TestWorkspace,
    left: &Path,
    usb: PathBuf,
) {
    // Drag-and-drop onto a folder in Pane 1, list column header sort in inactive Pane 1,
    // and search filter pill clicked inside inactive Pane 1 all target Pane 1 without touching Pane 0.
    let drop_sub = ws.create_dir("usb_mount/inbox");
    driver.send(Message::Navigate(wid, 1, Location::Path(usb)));
    driver.run_until("Pane 1 loaded usb_mount", |d| {
        d.with(|app| !app.windows()[0].tab().panes[1].loading)
    });
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    driver.send(Message::FocusPane(wid, 0));
    driver.send(Message::SetViewMode(wid, ViewMode::List));
    driver.drop_files("inbox", &[&uri_of_path(&left.join("doc.txt"))]);
    driver.run_until("drop menu shown on split-pane folder", |d| {
        d.shows(&tr!("copy-here"))
    });
    driver.press(&tr!("copy-here"));
    wait_jobs_idle(driver);
    assert!(drop_sub.join("doc.txt").exists());

    assert!(!driver.with(|app| app.windows()[0].tab().panes[0].sort_reversed));
    assert!(!driver.with(|app| app.windows()[0].tab().panes[1].sort_reversed));
    driver.press_nth(&tr!("name"), 1);
    assert_eq!(
        driver.with(|app| {
            let tab = app.windows()[0].tab();
            (
                tab.active_pane,
                tab.panes[0].sort_reversed,
                tab.panes[1].sort_reversed,
            )
        }),
        (1, false, true),
        "clicking a list sort header in inactive Pane 1 must activate and sort Pane 1 only"
    );

    driver.send(Message::ToggleSearch(wid));
    driver.send(Message::FocusPane(wid, 0));
    driver.press_key("filter-kind");
    driver.press(&tr!("folders"));
    assert_eq!(
        driver.with(|app| {
            let tab = app.windows()[0].tab();
            (
                tab.active_pane,
                tab.panes[0].search.kind,
                tab.panes[1].search.kind,
            )
        }),
        (1, SearchKind::Any, SearchKind::Folders),
        "clicking a search filter in inactive Pane 1 must activate and filter Pane 1 only"
    );
}

fn assert_computer_tile_menu_and_drop(
    driver: &mut AppDriver<SpiralApp>,
    wid: WindowId,
    left: &Path,
    usb: &Path,
    sys_vol_mp: &Path,
) {
    // Computer tile context menu offers Open in New Tab and Open in New Window for mounted drives,
    // and dropping a file from Pane 0 onto a mounted drive tile on Computer transfers it there.
    let thumb_dev = make_computer_disk(
        "thumb-usb",
        "Thumb Drive",
        usb.to_path_buf(),
        spiral_core::disks::DeviceGroup::Removable,
        false,
    );
    driver.send(Message::OpenComputerTileMenu(
        wid,
        Box::new(thumb_dev),
        false,
        (200.0, 200.0),
    ));
    assert!(
        driver.shows(&tr!("open-in-new-tab")) && driver.shows(&tr!("open-in-new-window")),
        "mounted drive menu on Computer must offer Open in New Tab and Open in New Window"
    );
    driver.send(Message::DismissMenu(wid));

    driver.drop_files("System Workspace", &[&uri_of_path(&left.join("doc.txt"))]);
    driver.run_until("drop menu shown on Computer drive tile", |d| {
        d.shows(&tr!("copy-here"))
    });
    driver.press(&tr!("copy-here"));
    wait_jobs_idle(driver);
    assert!(
        sys_vol_mp.join("doc.txt").exists(),
        "dropping onto a mounted Computer drive tile in split pane must transfer the file"
    );
}

#[test]
fn split_pane_computer_and_inactive_pane_controls_target_clicked_pane() {
    use spiral_core::disks::DeviceGroup;

    let ws = TestWorkspace::new();
    let left = ws.create_dir("left");
    let usb = ws.create_dir("usb_mount");
    ws.write_file("left/doc.txt", b"doc");
    ws.write_file("usb_mount/on_usb.txt", b"usb");

    let (mut driver, wid) = spawn_browser(&left);
    spiral_core::prefs::set_hidden_on_computer("hidden-usb", true);

    // Put Pane 1 in Columns view, visit Computer, toggle Computer list mode, and verify
    // Columns view survives on Pane 1 when opening a folder from Computer.
    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::SetViewMode(wid, ViewMode::Columns));
    driver.send(Message::Navigate(wid, 1, Location::Computer));
    let dev_gen = driver.with(SpiralApp::devices_generation);
    let sys_vol = make_computer_disk(
        "sys-vol",
        "System Workspace",
        ws.create_dir("sys_vol"),
        DeviceGroup::Local,
        true,
    );
    let sys_vol_mp = sys_vol.mount_point.clone().unwrap();
    driver.send(Message::DevicesRefreshed(
        dev_gen,
        vec![
            sys_vol,
            make_computer_disk(
                "thumb-usb",
                "Thumb Drive",
                usb.clone(),
                DeviceGroup::Removable,
                false,
            ),
            make_computer_disk(
                "hidden-usb",
                "Hidden Vault",
                ws.create_dir("hidden_mp"),
                DeviceGroup::Removable,
                false,
            ),
        ],
    ));
    driver.send(Message::CycleViewMode(wid));
    assert!(driver.with(|app| app.windows()[0].pane().computer_list_mode));

    // Focus Pane 0 (/left), then click "Show 1 Hidden Drive" and "Thumb Drive" in inactive Pane 1!
    driver.send(Message::FocusPane(wid, 0));
    assert_eq!(driver.with(|app| app.windows()[0].tab().active_pane), 0);

    let show_hidden_label = tr!("show-count-hidden-drive", count = 1);
    driver.press(&show_hidden_label);
    assert!(driver.with(|app| {
        let tab = app.windows()[0].tab();
        tab.active_pane == 1
            && tab.panes[1].computer_show_hidden
            && !tab.panes[0].computer_show_hidden
    }));

    // Re-focus Pane 0, then click "Thumb Drive" tile on Computer in inactive Pane 1:
    // Pane 1 must navigate to /usb_mount while Pane 0 stays at /left!
    driver.send(Message::FocusPane(wid, 0));
    driver.press_nth("Thumb Drive", 0);
    driver.run_until("Pane 1 navigated from Computer to Thumb Drive", |d| {
        d.with(|app| {
            let tab = app.windows()[0].tab();
            tab.active_pane == 1
                && tab.panes[1].location == Location::Path(usb.clone())
                && !tab.panes[1].loading
        })
    });
    assert_eq!(
        driver.with(|app| (
            app.windows()[0].tab().panes[0].location.clone(),
            app.windows()[0].tab().panes[1].view_mode,
        )),
        (Location::Path(left.clone()), ViewMode::Columns),
        "Pane 0 must remain at /left and Pane 1 must keep Columns view after visiting Computer"
    );

    // Going Back in Pane 1 returns Pane 1 to Computer with remembered list mode intact.
    driver.send(Message::GoBack(wid));
    assert!(driver.with(|app| {
        let p1 = app.windows()[0].pane();
        p1.location == Location::Computer && p1.computer_list_mode
    }));

    assert_computer_tile_menu_and_drop(&mut driver, wid, &left, &usb, &sys_vol_mp);
    assert_inactive_pane_drop_sort_and_filter(&mut driver, wid, &ws, &left, usb);
    spiral_core::prefs::set_hidden_on_computer("hidden-usb", false);
}

#[test]
fn search_filters_adapt_to_location_and_stay_accessible_when_narrow() {
    let ws = TestWorkspace::new();
    ws.write_file("report.txt", b"hello");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::SetViewMode(wid, ViewMode::Grid));
    driver.send(Message::ToggleSearch(wid));

    // Filesystem folders show all three filters, including at narrow width.
    assert!(driver.shows(&tr!("anything")));
    assert!(driver.shows(&tr!("any-time")));
    assert!(driver.shows(&tr!("name")));
    driver.resize(360.0, 720.0);
    driver.press_key("filter-match");
    driver.shortcut("Escape");

    // Virtual file lists filter by kind and date, without content-match controls.
    driver.send(Message::Navigate(wid, 0, Location::Favorites));
    wait_loaded(&mut driver, &Location::Favorites);
    driver.send(Message::ToggleSearch(wid));
    assert!(driver.shows(&tr!("anything")));
    assert!(driver.shows(&tr!("any-time")));
    assert!(
        !driver.shows(&tr!("name")),
        "virtual lists must not show content match filter"
    );

    // Network host lists have no kind, date, or content metadata to filter by.
    driver.send(Message::Navigate(wid, 0, Location::Network));
    driver.send(Message::ToggleSearch(wid));
    assert!(
        !driver.shows(&tr!("anything")),
        "network server lists must omit search filter pills"
    );
    assert!(!driver.shows(&tr!("any-time")));
}

#[test]
fn source_items_dim_during_drag_and_clear_on_end_or_cancel() {
    let ws = TestWorkspace::new();
    let alpha = ws.write_file("alpha.txt", b"a");
    let beta = ws.write_file("beta.txt", b"b");
    let uris: std::rc::Rc<[String]> = std::rc::Rc::from([uri_of_path(&alpha), uri_of_path(&beta)]);

    let (mut driver, wid) = spawn_browser(ws.root());

    for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
        driver.send(Message::SetViewMode(wid, mode));
        driver.send(Message::DragBegan(
            wid,
            (24.0, 24.0),
            std::rc::Rc::clone(&uris),
        ));
        assert!(
            driver.with(|app| {
                app.dragging_uris().contains(&uris[0]) && app.dragging_uris().contains(&uris[1])
            }),
            "dragged source URIs must be tracked while dragging in {mode:?}"
        );
        assert!(driver.shows("alpha.txt"));

        driver.send(Message::DragEnded(wid, false));
        assert!(
            driver.with(|app| app.dragging_uris().is_empty()),
            "dragged source URIs must clear on drag end in {mode:?}"
        );

        driver.send(Message::DragBegan(
            wid,
            (24.0, 24.0),
            std::rc::Rc::clone(&uris),
        ));
        assert_eq!(driver.with(|app| app.dragging_uris().len()), 2);
        driver.send(Message::DragEnded(wid, true));
        assert!(
            driver.with(|app| app.dragging_uris().is_empty()),
            "dragged source URIs must clear on cancel in {mode:?}"
        );
    }
}

#[test]
fn path_bar_edit_pencil_toggles_editing_and_clears_state_on_cancel_or_outside_click() {
    let ws = TestWorkspace::new();
    let docs = ws.create_dir("Documents");
    ws.write_file("alpha.txt", b"hello");

    let (mut driver, wid) = spawn_browser(ws.root());
    let edit_label = tr!("edit-location");

    assert_eq!(driver.check_state(&edit_label), Some(CheckState::Unchecked));

    driver.press(&edit_label);
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.location_editing && pane.location_input == ws.root().display().to_string()
    }));
    assert_eq!(driver.check_state(&edit_label), Some(CheckState::Checked));

    driver.press(&edit_label);
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.location_editing
            && pane.location_input.is_empty()
            && pane.location_completion.is_none()
    }));
    assert_eq!(driver.check_state(&edit_label), Some(CheckState::Unchecked));

    driver.press(&edit_label);
    let prefix = format!("{}/Doc", ws.root().display());
    driver.type_into_key(("location-bar", wid), &prefix);
    driver.run_until("location completion resolved", |d| {
        d.with(|app| app.windows()[0].pane().location_completion.as_deref() == Some("uments/"))
    });
    let alpha_idx = index_of(&driver, "alpha.txt");
    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.location_editing
            && pane.location_input.is_empty()
            && pane.location_completion.is_none()
    }));

    driver.press(&edit_label);
    driver.send(Message::ClearSelection(wid));
    assert!(driver.with(|app| !app.windows()[0].pane().location_editing));

    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::FocusPane(wid, 0));
    driver.press(&edit_label);
    assert!(driver.with(|app| app.windows()[0].pane().location_editing));
    driver.send(Message::FocusPane(wid, 1));
    assert!(driver.with(|app| {
        let panes = &app.windows()[0].tab().panes;
        !panes[0].location_editing && !panes[1].location_editing
    }));

    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::Navigate(wid, 0, Location::Trash));
    wait_loaded(&mut driver, &Location::Trash);
    driver.press(&edit_label);
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.location_editing && pane.location_input == "trash:///"
    }));
    driver.type_into_key(("location-bar", wid), &docs.display().to_string());
    driver.shortcut("Return");
    wait_loaded(&mut driver, &Location::Path(docs));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.location_editing && pane.location_completion.is_none()
    }));
}

#[test]
fn path_bar_edit_pencil_stays_visible_when_editing_from_narrow_overflow_menu() {
    let ws = TestWorkspace::new();
    let deep = ws.create_dir("very-long-directory-name/nested-level");
    let (mut driver, _wid) = spawn_browser(&deep);
    driver.resize(360.0, 640.0);

    assert!(
        driver.with(|app| app.windows()[0].edit_left_out),
        "edit pencil should overflow at 360px width"
    );

    driver.press("Window Menu");
    driver.press(&tr!("navigation"));
    driver.press(&tr!("edit-location"));
    assert!(driver.with(|app| app.windows()[0].pane().location_editing));

    driver.press(&tr!("edit-location"));
    assert!(driver.with(|app| !app.windows()[0].pane().location_editing));
}

#[test]
fn selection_mode_toggles_from_window_menu_and_shortcut_and_stays_active_at_zero() {
    let ws = TestWorkspace::new();
    let sub = ws.create_dir("docs");
    ws.write_file("alpha.txt", b"a");
    ws.write_file("beta.txt", b"b");

    let (mut driver, wid) = spawn_browser(ws.root());
    let sel_menu = tr!("selection-mode");

    driver.press("Window Menu");
    assert_eq!(driver.check_state(&sel_menu), Some(CheckState::Unchecked));
    driver.press(&sel_menu);
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.selection_mode && pane.selection.is_empty()
    }));
    assert!(driver.shows(&tr!("count-selected", count = 0)));

    driver.press("Window Menu");
    assert_eq!(driver.check_state(&sel_menu), Some(CheckState::Checked));
    driver.press(&sel_menu);
    assert!(driver.with(|app| !app.windows()[0].pane().selection_mode));

    driver.shortcut("<Control><Shift>s");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.selection_mode && pane.selection.is_empty()
    }));

    let alpha_idx = index_of(&driver, "alpha.txt");
    let docs_idx = index_of(&driver, "docs");
    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    driver.send(Message::ItemClick(wid, 0, docs_idx, Modifiers::default()));
    assert_eq!(selected_indices(&driver), vec![docs_idx, alpha_idx]);
    assert!(driver.shows(&tr!("count-selected", count = 2)));
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().location.clone()),
        Location::Path(ws.root().to_path_buf())
    );

    driver.send(Message::ItemClick(wid, 0, docs_idx, Modifiers::default()));
    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.selection_mode && pane.selection.is_empty()
    }));
    assert!(driver.shows(&tr!("count-selected", count = 0)));

    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    driver.shortcut("<Control><Shift>s");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.selection_mode && pane.selection.is_empty()
    }));

    driver.shortcut("<Control><Shift>s");
    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    driver.press(&tr!("done"));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.selection_mode && pane.selection.is_empty()
    }));

    driver.shortcut("<Control><Shift>s");
    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    driver.shortcut("Escape");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.selection_mode && pane.selection.is_empty()
    }));

    driver.shortcut("<Control><Shift>s");
    driver.send(Message::Navigate(wid, 0, Location::Path(sub.clone())));
    wait_loaded(&mut driver, &Location::Path(sub));
    assert!(driver.with(|app| !app.windows()[0].pane().selection_mode));

    driver.send(Message::Navigate(wid, 0, Location::Computer));
    driver.shortcut("<Control><Shift>s");
    assert!(driver.with(|app| !app.windows()[0].pane().selection_mode));
    driver.press("Window Menu");
    assert!(!driver.shows(&sel_menu));
}

#[test]
fn selection_mode_toggles_without_opening_across_views_and_guards_empty_bulk_actions() {
    let ws = TestWorkspace::new();
    ws.create_dir("folder");
    ws.write_file("note.txt", b"body");

    let (mut driver, wid) = spawn_browser(ws.root());
    let root_loc = Location::Path(ws.root().to_path_buf());

    for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
        driver.send(Message::SetViewMode(wid, mode));
        driver.shortcut("<Control><Shift>s");
        assert!(driver.with(|app| {
            let pane = app.windows()[0].pane();
            pane.selection_mode && pane.selection.is_empty()
        }));

        driver.open_nothing();
        let folder_idx = index_of(&driver, "folder");
        let note_idx = index_of(&driver, "note.txt");

        // Repeated rapid clicks/taps toggle selection and never open files or folders.
        driver.send(Message::ItemClick(wid, 0, folder_idx, Modifiers::default()));
        driver.send(Message::ItemClick(wid, 0, folder_idx, Modifiers::default()));
        driver.send(Message::ItemClick(wid, 0, note_idx, Modifiers::default()));
        driver.send(Message::ItemClick(wid, 0, note_idx, Modifiers::default()));
        assert_eq!(driver.opened(), [] as [&str; 0]);
        assert_eq!(
            driver.with(|app| app.windows()[0].pane().location.clone()),
            root_loc
        );
        assert!(driver.with(|app| {
            let pane = app.windows()[0].pane();
            pane.selection_mode && pane.selection.is_empty()
        }));

        assert!(driver.shows(&tr!("count-selected", count = 0)));
        assert!(driver.shows(&tr!("copy-2")));
        assert!(driver.shows(&tr!("cut")));
        assert!(driver.shows(&tr!("trash")));

        driver.press(&tr!("select-all"));
        assert_eq!(selected_indices(&driver), vec![folder_idx, note_idx]);
        assert!(driver.shows(&tr!("count-selected", count = 2)));
        driver.press(&tr!("copy-2"));
        assert!(driver.with(|app| app.windows()[0].pane().selection_mode));

        driver.press(&tr!("done"));
        assert!(driver.with(|app| {
            let pane = app.windows()[0].pane();
            !pane.selection_mode && pane.selection.is_empty()
        }));
    }
}

#[test]
fn selection_mode_search_location_and_escape_precedence() {
    let ws = TestWorkspace::new();
    ws.write_file("alpha.txt", b"a");
    ws.write_file("beta.txt", b"b");

    let (mut driver, wid) = spawn_browser(ws.root());

    // Type-to-search while in Selection Mode must not mutate hidden search state.
    driver.shortcut("<Control><Shift>s");
    let alpha_idx = index_of(&driver, "alpha.txt");
    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    driver.send(Message::TypeToSearch(wid, "beta".into()));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.selection_mode && !pane.search_open && pane.search.text.is_empty()
    }));

    // Ctrl+F exits Selection Mode and opens the visible search bar; Escape then closes search.
    driver.shortcut("<Control>f");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.selection_mode && pane.selection.is_empty() && pane.search_open
    }));
    driver.shortcut("Escape");
    assert!(driver.with(|app| !app.windows()[0].pane().search_open));

    // Ctrl+L exits Selection Mode and opens visible location editing; Escape cancels editing.
    driver.shortcut("<Control><Shift>s");
    driver.send(Message::ItemClick(wid, 0, alpha_idx, Modifiers::default()));
    driver.shortcut("<Control>l");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.selection_mode && pane.selection.is_empty() && pane.location_editing
    }));
    driver.shortcut("Escape");
    assert!(driver.with(|app| !app.windows()[0].pane().location_editing));

    // EnterSelectionMode clears active location editing and completion.
    driver.send(Message::StartEditLocation(wid));
    driver.send(Message::LocationCompleted(
        wid,
        ws.root().to_string_lossy().into_owned(),
        "/sub".into(),
    ));
    driver.send(Message::EnterSelectionMode(wid));
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.selection_mode && !pane.location_editing && pane.location_completion.is_none()
    }));
    driver.shortcut("Escape");
    assert!(driver.with(|app| !app.windows()[0].pane().selection_mode));

    // Entering Selection Mode from open search results makes Escape exit Selection Mode first,
    // then a second Escape dismisses search.
    driver.shortcut("<Control>f");
    driver.send(Message::SearchInput(wid, "alpha".into()));
    wait_search_done(&mut driver);
    driver.shortcut("<Control><Shift>s");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        pane.selection_mode && pane.search_open
    }));
    driver.shortcut("Escape");
    assert!(driver.with(|app| {
        let pane = app.windows()[0].pane();
        !pane.selection_mode && pane.search_open
    }));
    driver.shortcut("Escape");
    assert!(driver.with(|app| !app.windows()[0].pane().search_open));
}

#[test]
fn selection_mode_actions_for_trash_network_and_split_pane() {
    let ws = TestWorkspace::new();
    let trashed = ws.write_file("old.txt", b"old");
    ws.write_file("keep.txt", b"keep");

    let (mut driver, wid) = spawn_browser(ws.root());
    let sel_menu = tr!("selection-mode");

    // Split pane: toggling Selection Mode in pane 0 leaves pane 1 independent.
    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::FocusPane(wid, 0));
    driver.shortcut("<Control><Shift>s");
    assert!(driver.with(|app| app.windows()[0].tab().panes[0].selection_mode));
    assert!(driver.with(|app| !app.windows()[0].tab().panes[1].selection_mode));
    driver.send(Message::FocusPane(wid, 1));
    assert!(!driver.shows(&tr!("done")));
    driver.send(Message::FocusPane(wid, 0));
    assert!(driver.shows(&tr!("done")));
    driver.send(Message::ToggleSplitPane(wid));

    // Network and RemoteHost views reject Selection Mode and hide it from the window menu.
    for loc in [
        Location::Network,
        Location::RemoteHost(spiral_vfs_common::RemoteUri::parse("smb://nas.local/").unwrap()),
    ] {
        driver.send(Message::Navigate(wid, 0, loc));
        driver.shortcut("<Control><Shift>s");
        driver.send(Message::EnterSelectionMode(wid));
        assert!(driver.with(|app| !app.windows()[0].pane().selection_mode));
        driver.press("Window Menu");
        assert!(!driver.shows(&sel_menu));
        driver.shortcut("Escape");
    }

    // Trash view Selection Mode shows Restore + Delete Permanently (not Trash or Cut).
    let mut entry = spiral_core::file_utils::inspect_path(&trashed, false).unwrap();
    entry.trash_original = Some(ws.path("restored.txt"));
    let next_gen = driver.with(|app| app.windows()[0].pane().load_gen) + 1;
    let sender = driver.sender();
    sender.send(Message::Navigate(wid, 0, Location::Trash));
    sender.send(Message::FolderLoaded {
        win: wid,
        tab: 0,
        pane: 0,
        generation: next_gen,
        entries: vec![entry],
        error: None,
        finished: true,
    });
    driver.settle();

    driver.shortcut("<Control><Shift>s");
    assert!(driver.with(|app| app.windows()[0].pane().selection_mode));
    assert!(driver.shows(&tr!("restore")));
    assert!(driver.shows(&tr!("delete-permanently")));
    assert!(!driver.shows(&tr!("cut")));

    driver.send(Message::ItemClick(wid, 0, 0, Modifiers::default()));
    driver.press(&tr!("delete-permanently"));
    assert!(driver.with(|app| matches!(
        app.windows()[0].dialog,
        Some(WindowDialog::ConfirmDelete { ref paths }) if paths == std::slice::from_ref(&trashed)
    )));
}

#[test]
fn selection_mode_preserves_multi_selection_on_context_menu_arrows_and_shift() {
    let ws = TestWorkspace::new();
    ws.write_file("a.txt", b"a");
    ws.write_file("b.txt", b"b");
    ws.write_file("c.txt", b"c");
    ws.write_file("d.txt", b"d");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.shortcut("<Control><Shift>s");

    let a = index_of(&driver, "a.txt");
    let b = index_of(&driver, "b.txt");
    let c = index_of(&driver, "c.txt");
    let d = index_of(&driver, "d.txt");

    driver.send(Message::ItemClick(wid, 0, a, Modifiers::default()));
    driver.send(Message::ItemClick(wid, 0, c, Modifiers::default()));
    assert_eq!(selected_indices(&driver), vec![a, c]);

    // Right-clicking an unselected item in Selection Mode adds it instead of wiping [a, c].
    driver.send(Message::OpenItemMenu(wid, 0, b, (10.0, 10.0), false));
    assert_eq!(selected_indices(&driver), vec![a, b, c]);

    // Plain arrow navigation moves cursor without wiping the existing multi-selection.
    driver.send(Message::Step(wid, 0, d, Modifiers::default()));
    assert_eq!(selected_indices(&driver), vec![a, b, c]);
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().cursor.clone()),
        Some(ws.path("d.txt"))
    );

    // Shift-click extends range additively from the anchor without wiping earlier selections.
    driver.send(Message::ItemClick(wid, 0, b, Modifiers::default()));
    assert_eq!(selected_indices(&driver), vec![a, c]);
    driver.send(Message::ItemClick(wid, 0, c, Modifiers::default()));
    driver.send(Message::ItemClick(wid, 0, b, Modifiers::default()));
    driver.send(Message::ItemClick(wid, 0, d, shift()));
    assert_eq!(selected_indices(&driver), vec![a, b, c, d]);
}

fn assert_computer_split_bounds(
    driver: &AppDriver<SpiralApp>,
    left_side: bool,
    width: f32,
    check_summary: bool,
) {
    let indicator = driver
        .drawn_background_of_key("active-pane-indicator")
        .expect("active Computer split pane indicator drawn")
        .rect;
    let divider = driver
        .drawn_background_of_key("split-divider-line")
        .expect("split divider line drawn")
        .rect;
    let pane_left = indicator.x - 16.0;
    let pane_right = indicator.x + indicator.width + 16.0;
    if left_side {
        assert!(
            pane_left >= 0.0 && pane_right <= divider.x + 0.5,
            "left Computer split pane overflowed window ([{pane_left}, {pane_right}], divider={divider:?})"
        );
    } else {
        assert!(
            pane_left >= divider.x - 0.5 && pane_right <= width + 0.5,
            "width={width}: right split pane overflowed window ([{pane_left}, {pane_right}], divider={divider:?})"
        );
    }
    if check_summary {
        let summary_rect = driver
            .drawn_background_of_key("computer-summary")
            .expect("computer summary drawn in split pane")
            .rect;
        assert!(
            summary_rect.x >= pane_left - 0.5
                && summary_rect.x + summary_rect.width <= pane_right + 0.5,
            "width={width}: summary card overflowed split pane (summary={summary_rect:?}, pane=[{pane_left}, {pane_right}])"
        );
    }
    let disk_rect = driver
        .drawn_background_of_key(("disk", "data-1".to_owned()))
        .expect("device tile drawn in split pane")
        .rect;
    assert!(
        disk_rect.x >= pane_left - 0.5 && disk_rect.x + disk_rect.width <= pane_right + 0.5,
        "width={width}: device card overflowed split pane (disk={disk_rect:?}, pane=[{pane_left}, {pane_right}])"
    );
}

#[test]
fn split_pane_computer_fits_within_window_across_narrow_split_widths() {
    use spiral_core::disks::DeviceGroup;

    let ws = TestWorkspace::new();
    let left = ws.create_dir("left");
    ws.write_file("left/doc.txt", b"doc");

    let (mut driver, wid) = spawn_browser(&left);
    let dev_gen = driver.with(SpiralApp::devices_generation);
    driver.send(Message::DevicesRefreshed(
        dev_gen,
        vec![
            make_computer_disk(
                "sys-vol",
                "System",
                ws.create_dir("sys"),
                DeviceGroup::Local,
                true,
            ),
            make_computer_disk(
                "data-1",
                "projects",
                ws.create_dir("projects"),
                DeviceGroup::Local,
                false,
            ),
            make_computer_disk(
                "data-2",
                "TEMP",
                ws.create_dir("temp"),
                DeviceGroup::Local,
                false,
            ),
        ],
    ));
    driver.send(Message::ToggleSplitPane(wid));
    driver.send(Message::Navigate(wid, 1, Location::Computer));

    for width in [600.0_f32, 680.0, 760.0, 820.0, 890.0, 960.0, 1100.0] {
        driver.resize(width, 720.0);
        driver.run_until("split pane resized", |d| {
            d.with(|app| app.windows()[0].window_size == Some((width, 720.0)))
        });
        assert_computer_split_bounds(&driver, false, width, true);
    }

    // Putting Computer in Pane 0 also stays bounded inside the left split pane.
    driver.send(Message::Navigate(wid, 1, Location::Path(left)));
    driver.send(Message::Navigate(wid, 0, Location::Computer));
    driver.send(Message::FocusPane(wid, 0));
    driver.resize(760.0, 720.0);
    driver.run_until("left Computer split pane resized", |d| {
        d.with(|app| app.windows()[0].window_size == Some((760.0, 720.0)))
    });
    assert_computer_split_bounds(&driver, true, 760.0, false);
}

#[test]
fn clicking_search_clear_keeps_focus_in_search_field_across_view_modes() {
    let ws = TestWorkspace::new();
    ws.write_file("report.txt", b"top");
    ws.write_file("next_doc.txt", b"other");

    let (mut driver, wid) = spawn_browser(ws.root());

    for mode in [ViewMode::Grid, ViewMode::List, ViewMode::Columns] {
        driver.send(Message::SetViewMode(wid, mode));
        if !driver.with(|app| app.windows()[0].pane().search_open) {
            driver.send(Message::ToggleSearch(wid));
        }
        driver.shortcut("r");
        driver.shortcut("e");
        assert_eq!(
            driver.with(|app| app.windows()[0].pane().search.text.clone()),
            "re",
            "mode={mode:?}: typing after opening search should enter search field"
        );

        let pill = driver
            .drawn_background_of_key(("search-bar", wid))
            .expect("search pill drawn")
            .rect;
        driver.click_at(pill.x + pill.width - 17.0, pill.y + pill.height / 2.0);
        assert!(
            driver.with(|app| app.windows()[0].pane().search.text.is_empty()),
            "mode={mode:?}: clicking clear button should empty search text"
        );

        driver.shortcut("n");
        driver.shortcut("e");
        driver.shortcut("x");
        driver.shortcut("t");
        assert_eq!(
            driver.with(|app| app.windows()[0].pane().search.text.clone()),
            "next",
            "mode={mode:?}: typing after clicking clear must stay in search field"
        );
        driver.send(Message::ToggleSearch(wid));
    }
}

#[test]
fn clicking_open_with_search_clear_keeps_focus_in_filter_field() {
    let ws = TestWorkspace::new();
    let file = ws.write_file("report.txt", b"top");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::OpenWithDialog(
        wid,
        vec![file],
        "text/plain".into(),
    ));

    driver.shortcut("a");
    driver.shortcut("b");
    let query = |d: &AppDriver<SpiralApp>| {
        d.with(|app| match app.windows()[0].dialog.as_ref() {
            Some(WindowDialog::OpenWith { search, .. }) => search.clone(),
            other => panic!("expected OpenWith dialog, got {other:?}"),
        })
    };
    assert_eq!(query(&driver), "ab");

    let pill = driver
        .drawn_background_of_key("open-with-search")
        .expect("OpenWith search entry drawn")
        .rect;
    driver.click_at(pill.x + pill.width - 17.0, pill.y + pill.height / 2.0);
    assert!(
        query(&driver).is_empty(),
        "clicking clear in OpenWith should clear filter text"
    );

    driver.shortcut("x");
    driver.shortcut("y");
    assert_eq!(
        query(&driver),
        "xy",
        "typing after clearing OpenWith search must stay in filter field"
    );
}

#[test]
fn search_pill_keeps_fixed_rect_when_typing_and_clearing() {
    let ws = TestWorkspace::new();
    ws.write_file("report.txt", b"top");

    let (mut driver, wid) = spawn_browser(ws.root());
    driver.send(Message::ToggleSearch(wid));
    let empty_pill = driver
        .drawn_background_of_key(("search-bar", wid))
        .expect("empty search pill drawn")
        .rect;

    driver.shortcut("r");
    assert_eq!(
        driver.with(|app| app.windows()[0].pane().search.text.clone()),
        "r"
    );
    let typed_pill = driver
        .drawn_background_of_key(("search-bar", wid))
        .expect("typed search pill drawn")
        .rect;
    assert_eq!(
        typed_pill, empty_pill,
        "typing first character must not shift or resize search pill"
    );

    driver.click_at(
        typed_pill.x + typed_pill.width - 17.0,
        typed_pill.y + typed_pill.height / 2.0,
    );
    assert!(driver.with(|app| app.windows()[0].pane().search.text.is_empty()));
    let cleared_pill = driver
        .drawn_background_of_key(("search-bar", wid))
        .expect("cleared search pill drawn")
        .rect;
    assert_eq!(
        cleared_pill, empty_pill,
        "clicking clear must not shift or resize search pill"
    );
}
