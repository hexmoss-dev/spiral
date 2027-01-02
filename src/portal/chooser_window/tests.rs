use super::chrome::chooser_body;
use super::chrome::chooser_footer_action_row;
use super::chrome::chooser_sidebar;
use super::chrome::chooser_sidebar_devices;
use super::chrome::chooser_sidebar_places;
use super::session::build_session;
use super::session::filter_matches;
use super::session::taken;
use super::session::unescape_mnemonic;
use super::*;
use crate::portal::Kind;
use crate::tr;
use futures_channel::oneshot;
use meridian_toolkit::View;
use meridian_toolkit::WidgetLayout;
use meridian_toolkit::sidebar;
use meridian_toolkit::sidebar_item;
use meridian_toolkit::sidebar_title;
use std::path::Path;

#[test]
fn saving_replaces_files_there_already_and_never_a_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (file, folder, new) = (
        dir.path().join("there.txt"),
        dir.path().join("folder"),
        dir.path().join("new.txt"),
    );
    std::fs::write(&file, b"kept").unwrap();
    std::fs::create_dir(&folder).unwrap();
    assert_eq!(taken(std::slice::from_ref(&new)), Ok(Vec::new()));
    assert_eq!(taken(&[new.clone(), file.clone()]), Ok(vec![file]));
    assert_eq!(taken(&[new, folder.clone()]), Err(()));
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&folder, &link).unwrap();
    assert_eq!(taken(&[link]), Err(()), "a link to a folder");
}

#[test]
fn a_filter_lets_through_files_by_a_pattern_of_their_name_or_a_kind_of_their_type() {
    let dir = tempfile::tempdir().unwrap();
    let entry = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        crate::entry::inspect_path(&path, false).unwrap()
    };
    let photo = entry("photo.PNG", b"\x89PNG\r\n\x1a\n");
    let notes = entry("notes.txt", b"hello");
    let song = entry("song.ogg", b"OggS");
    let pictures = FileFilter::new("Pictures").mimetype("image/*");
    assert!(filter_matches(&pictures, &photo));
    assert!(!filter_matches(&pictures, &notes));
    let suffix = FileFilter::new("Text").glob("*.[tT][xX][tT]");
    assert!(filter_matches(&suffix, &notes));
    assert!(!filter_matches(&suffix, &song));
    assert!(
        filter_matches(&FileFilter::new("All"), &song),
        "a filter of nothing"
    );
}

fn spawn_open_chooser(
    dir: &Path,
    expected: usize,
) -> (
    meridian_toolkit::testing::AppDriver<PortalApp>,
    u64,
    oneshot::Receiver<Result<SelectedFiles, ashpd::PortalError>>,
) {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let (reply_tx, reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(OpenFileOptions::default().set_multiple(true)),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver = meridian_toolkit::testing::AppDriver::new(|sender| PortalApp {
        display: None,
        sender,
        next_id: 1,
        sessions: Vec::new(),
        devices: Rc::new(Vec::new()),
        thumbnails: crate::thumbnails::ThumbnailStore::default(),
        clock_24h: true,
        corner_scale: 1.0,
        _rx_task: None,
        _theme_watch: None,
        _vfs_watch: None,
        _device_watch: None,
        discovery_lease: None,
    });
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.sessions[0].id);
    driver.send(Message::Navigate(id, Location::Path(dir.to_path_buf())));
    driver.run_until("chooser entries loaded", |d| {
        d.with(|app| {
            app.sessions[0].location == Location::Path(dir.to_path_buf())
                && app.sessions[0].entries.len() == expected
        })
    });
    (driver, id, reply_rx)
}

#[test]
fn headless_chooser_supports_modifiers_step_band_zoom_preview_and_escape_chain() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(dir.path().join("alpha.txt"), "hello world").unwrap();
    std::fs::write(dir.path().join("beta.txt"), "second file").unwrap();

    let (mut driver, id, mut reply_rx) = spawn_open_chooser(dir.path(), 3);

    // Plain click selects one; Ctrl+click adds a second.
    driver.send(Message::ItemClick(id, 1, Modifiers::default()));
    driver.send(Message::ItemClick(
        id,
        2,
        Modifiers {
            control: true,
            ..Modifiers::default()
        },
    ));
    let chosen: Vec<usize> = driver.with(|app| app.sessions[0].selection.chosen().collect());
    assert_eq!(chosen, vec![1, 2]);

    // Space opens quick preview on the first chosen file; Escape dismisses preview first.
    driver.send(Message::TogglePreview(id));
    driver.run_until("chooser preview loaded", |d| {
        d.with(|app| app.sessions[0].preview.as_ref().is_some_and(|p| !p.loading))
    });
    driver.send(Message::EscapePressed(id));
    assert!(driver.with(|app| app.sessions[0].preview.is_none() && app.sessions.len() == 1));

    // Rubber-band and SelectAll select across visible items.
    driver.send(Message::BandSelect(
        id,
        BandPick {
            cells: vec![0, 1],
            keys: Modifiers::default(),
            ended: true,
        },
    ));
    let banded: Vec<usize> = driver.with(|app| app.sessions[0].selection.chosen().collect());
    assert_eq!(banded, vec![0, 1]);
    driver.send(Message::SelectAll(id));
    assert_eq!(driver.with(|app| app.sessions[0].selection.len()), 3);

    // Zoom + reset persist in both Grid and List views.
    driver.send(Message::Zoom(id, true));
    let zoomed_grid = driver.with(|app| app.sessions[0].grid_zoom);
    assert_eq!(zoomed_grid, crate::prefs::views().chooser_grid_zoom);
    driver.send(Message::ZoomReset(id));
    assert_eq!(driver.with(|app| app.sessions[0].grid_zoom), 96);

    driver.send(Message::ToggleView(id));
    driver.send(Message::Zoom(id, true));
    let zoomed_list = driver.with(|app| app.sessions[0].list_zoom);
    assert_eq!(zoomed_list, crate::prefs::views().chooser_list_zoom);
    driver.send(Message::ZoomReset(id));
    assert_eq!(driver.with(|app| app.sessions[0].list_zoom), 32);

    // Navigating clears any active preview and cursor.
    driver.send(Message::Step(id, 1, Modifiers::default()));
    driver.send(Message::TogglePreview(id));
    driver.send(Message::Navigate(id, Location::Path(sub)));
    assert!(
        driver
            .with(|app| { app.sessions[0].preview.is_none() && app.sessions[0].cursor.is_none() })
    );

    // Final Escape with no overlays cancels the session and delivers reply.
    driver.send(Message::EscapePressed(id));
    assert!(driver.with(|app| app.sessions.is_empty()));
    assert!(reply_rx.try_recv().unwrap().is_some());
}

#[test]
fn touch_tap_opens_folders_and_long_press_enters_multi_selection_mode() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(dir.path().join("alpha.txt"), "one").unwrap();
    std::fs::write(dir.path().join("beta.txt"), "two").unwrap();

    let (mut driver, id, mut reply_rx) = spawn_open_chooser(dir.path(), 3);

    // Long press enters touch selection mode with that file chosen; further taps toggle.
    driver.send(Message::EnterSelectionMode(id, 1));
    driver.send(Message::ItemClick(id, 2, Modifiers::default()));
    assert!(driver.with(|app| {
        let s = &app.sessions[0];
        s.selection_mode && s.selection.chosen().collect::<Vec<_>>() == [1, 2]
    }));

    // Escape exits selection mode before cancelling the chooser.
    driver.send(Message::EscapePressed(id));
    assert!(driver.with(|app| {
        let s = &app.sessions[0];
        !s.selection_mode && s.selection.is_empty() && app.sessions.len() == 1
    }));

    // Pinch zoom steps the active view's icon size.
    driver.send(Message::ZoomReset(id));
    let zoom_of = |app: &PortalApp| {
        let s = &app.sessions[0];
        if s.view_mode == ViewMode::Grid {
            s.grid_zoom
        } else {
            s.list_zoom
        }
    };
    let before_zoom = driver.with(zoom_of);
    driver.send(Message::ZoomSteps(id, 1));
    assert!(driver.with(zoom_of) > before_zoom);
    driver.send(Message::ZoomReset(id));

    // Single tap selects a folder; double tap opens it.
    driver.send(Message::ItemClick(id, 0, Modifiers::default()));
    assert_eq!(
        driver.with(|app| app.sessions[0].location.clone()),
        Location::Path(dir.path().to_path_buf())
    );
    driver.send(Message::ItemClick(id, 0, Modifiers::default()));
    assert_eq!(
        driver.with(|app| app.sessions[0].location.clone()),
        Location::Path(sub)
    );
    assert!(reply_rx.try_recv().unwrap().is_none());

    // Single tap selects a file; double tap accepts it and finishes the open chooser.
    driver.send(Message::Navigate(
        id,
        Location::Path(dir.path().to_path_buf()),
    ));
    driver.run_until("chooser back in dir", |d| {
        d.with(|app| {
            app.sessions[0].location == Location::Path(dir.path().to_path_buf())
                && app.sessions[0].entries.len() == 3
        })
    });
    driver.send(Message::ItemClick(id, 1, Modifiers::default()));
    assert_eq!(driver.with(|app| app.sessions.len()), 1);
    driver.send(Message::ItemClick(id, 1, Modifiers::default()));
    assert!(driver.with(|app| app.sessions.is_empty()));
    assert!(reply_rx.try_recv().unwrap().is_some());
}

#[test]
fn dropping_reply_receiver_cancels_and_closes_chooser_session() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("alpha.txt"), "hello").unwrap();
    let (mut driver, _id, reply_rx) = spawn_open_chooser(dir.path(), 1);
    assert_eq!(driver.with(|app| app.sessions.len()), 1);

    drop(reply_rx);
    driver.run_until("session closed on reply cancellation", |d| {
        d.with(|app| app.sessions.is_empty())
    });
}

#[test]
fn switching_filters_clears_stale_selection_and_updates_visible_entries() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("alpha.txt"), "hello").unwrap();
    std::fs::write(dir.path().join("photo.png"), b"\x89PNG\r\n\x1a\n").unwrap();

    let (reply_tx, mut reply_rx) = oneshot::channel();
    let all = FileFilter::new("All").glob("*");
    let png = FileFilter::new("PNG").glob("*.png");
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default()
                .set_current_folder(crate::portal::file_path(dir.path()))
                .set_filters([all, png]),
        ),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);
    driver.run_until("chooser entries loaded", |d| {
        d.with(|app| {
            app.session_snapshot(id)
                .is_some_and(|s| s.raw_entry_count == 2)
        })
    });

    driver.send(Message::ItemClick(id, 0, Modifiers::default()));
    assert_eq!(
        driver.with(|app| app.session_snapshot(id).unwrap().selected),
        vec![0]
    );

    driver.send(Message::SelectFilter(id, 1));
    let snap = driver.with(|app| app.session_snapshot(id).unwrap());
    assert_eq!(snap.active_filter, 1);
    assert_eq!(snap.selected, Vec::<usize>::new());
    assert_eq!(snap.visible_entries.len(), 1);
    assert_eq!(snap.visible_entries[0].name, "photo.png");

    driver.send(Message::ItemClick(id, 0, Modifiers::default()));
    driver.send(Message::Accept(id));
    let selected = reply_rx.try_recv().unwrap().unwrap().unwrap();
    assert_eq!(selected.uris().len(), 1);
    assert!(selected.uris()[0].as_str().ends_with("/photo.png"));
    assert!(format!("{selected:?}").contains("PNG"));
}

#[test]
fn save_and_save_files_reject_traversal_and_nul_names() {
    use ashpd::desktop::file_chooser::{SaveFileOptions, SaveFilesOptions};

    let dir = tempfile::tempdir().unwrap();
    let (reply_tx, mut reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Save(
            SaveFileOptions::default()
                .set_current_folder(crate::portal::file_path(dir.path()))
                .set_current_name("../evil.txt")
                .set_accept_label("_"),
        ),
        title: String::new(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);
    assert_eq!(
        driver.with(|app| app.session_snapshot(id).unwrap().save_name),
        ""
    );
    assert_eq!(
        driver.with(|app| app.sessions[0].accept_label.clone()),
        tr!("save")
    );

    driver.send(Message::SaveNameInput(id, "bad\0name.txt".into()));
    driver.send(Message::Accept(id));
    assert!(driver.with(|app| app.session_snapshot(id).unwrap().error.is_some()));
    assert!(reply_rx.try_recv().unwrap().is_none());

    driver.send(Message::Cancel(id));

    let (reply_tx, mut reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::SaveFiles(
            SaveFilesOptions::default()
                .set_current_folder(crate::portal::file_path(dir.path()))
                .set_files(
                    ["../escape.txt", "sub/nested.txt", "good.txt"]
                        .into_iter()
                        .map(|p| crate::portal::file_path(Path::new(p))),
                ),
        ),
        title: "Save Files".into(),
        parent: None,
        reply: reply_tx,
    };
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);
    driver.send(Message::Accept(id));
    let selected = reply_rx.try_recv().unwrap().unwrap().unwrap();
    assert_eq!(selected.uris().len(), 1);
    assert!(selected.uris()[0].as_str().ends_with("/good.txt"));
}

#[test]
fn portal_choices_normalize_empty_initial_selections() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("doc.txt"), "hi").unwrap();
    let (reply_tx, mut reply_rx) = oneshot::channel();
    let opts = OpenFileOptions::default()
        .set_current_folder(crate::portal::file_path(dir.path()))
        .set_choices([
            Choice::boolean("readonly", "Read only", false),
            Choice::new("encoding", "Encoding", "")
                .insert("utf8", "UTF-8")
                .insert("latin1", "Latin-1"),
        ]);
    let req = Request {
        kind: Kind::Open(opts),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);
    driver.run_until("chooser loaded", |d| {
        d.with(|app| {
            app.session_snapshot(id)
                .is_some_and(|s| s.raw_entry_count == 1)
        })
    });
    driver.send(Message::ItemClick(id, 0, Modifiers::default()));
    driver.send(Message::Accept(id));
    let selected = reply_rx.try_recv().unwrap().unwrap().unwrap();
    let choices: HashMap<&str, &str> = selected
        .choices()
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    assert_eq!(choices.get("readonly"), Some(&"false"));
    assert_eq!(choices.get("encoding"), Some(&"utf8"));
}

#[test]
fn mnemonic_unescape_preserves_doubled_underscores() {
    assert_eq!(unescape_mnemonic("_Save"), "Save");
    assert_eq!(unescape_mnemonic("Save _As"), "Save As");
    assert_eq!(unescape_mnemonic("my__file"), "my_file");
    assert_eq!(unescape_mnemonic("_"), "");
}

#[test]
fn encrypted_unmounted_drive_opens_unlock_dialog_and_escape_dismisses_it() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let (reply_tx, mut reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);

    let locked = DiskDevice {
        id: "luks-1".into(),
        object_path: Some("/org/freedesktop/UDisks2/block_devices/sda1".into()),
        drive_path: None,
        encrypted_path: Some("/org/freedesktop/UDisks2/block_devices/sda1".into()),
        name: "Encrypted Backup".into(),
        mount_point: None,
        device_path: Some("/dev/sda1".into()),
        fs_type: "crypto_LUKS".into(),
        icon_name: "drive-harddisk-symbolic".into(),
        group: crate::disks::DeviceGroup::Removable,
        is_system: false,
        is_mounted: false,
        is_encrypted: true,
        can_eject: false,
        ejectable: false,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: None,
        total_bytes: None,
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    };
    driver.send(Message::ActivateDevice(id, Box::new(locked)));
    assert!(
        driver.shows(&tr!("unlock-drive")),
        "clicking a locked encrypted drive must open the unlock dialog"
    );

    driver.send(Message::EscapePressed(id));
    assert!(
        !driver.shows(&tr!("unlock-drive")),
        "Escape must dismiss the unlock dialog"
    );
    assert!(
        reply_rx.try_recv().unwrap().is_none(),
        "dismissing the unlock dialog must keep the chooser open"
    );

    driver.send(Message::DeviceMounted(
        id,
        Err(crate::disks::MountError::Drive("wrong passphrase".into())),
    ));
    assert_eq!(
        driver.with(|app| app.sessions[0].error.clone()),
        Some("wrong passphrase".to_owned())
    );
}

#[test]
fn toggle_hidden_refreshes_active_search_results() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("public_report.txt"), "pub").unwrap();
    std::fs::write(dir.path().join(".hidden_report.txt"), "sec").unwrap();

    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);
    driver.run_until("chooser loaded", |d| {
        d.with(|app| {
            app.session_snapshot(id)
                .is_some_and(|s| s.raw_entry_count > 0)
        })
    });

    if driver.with(|app| app.sessions[0].show_hidden) {
        driver.send(Message::ToggleHidden(id));
    }
    driver.send(Message::ToggleSearch(id));
    driver.send(Message::SearchInput(id, "report".into()));
    driver.run_until("initial search finished", |d| {
        d.with(|app| !app.sessions[0].searching && app.sessions[0].search_results.is_some())
    });
    assert_eq!(
        driver.with(|app| {
            app.session_snapshot(id)
                .unwrap()
                .visible_entries
                .into_iter()
                .map(|e| e.name)
                .collect::<Vec<_>>()
        }),
        vec!["public_report.txt"]
    );

    driver.send(Message::ToggleHidden(id));
    driver.run_until("hidden search result appeared", |d| {
        d.with(|app| {
            let names: Vec<String> = app
                .session_snapshot(id)
                .unwrap()
                .visible_entries
                .into_iter()
                .map(|e| e.name)
                .collect();
            names.iter().any(|n| n == ".hidden_report.txt")
                && names.iter().any(|n| n == "public_report.txt")
        })
    });
}

#[test]
fn streaming_search_resort_preserves_selected_path() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let zeta = dir.path().join("zeta.txt");
    let alpha = dir.path().join("alpha.txt");
    std::fs::write(&zeta, "z").unwrap();
    std::fs::write(&alpha, "a").unwrap();

    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);
    driver.send(Message::ToggleSearch(id));
    driver.send(Message::SearchInput(id, "txt".into()));
    let generation = driver.with(|app| app.sessions[0].search_gen);

    let zeta_entry = crate::entry::inspect_path(&zeta, false).unwrap();
    let alpha_entry = crate::entry::inspect_path(&alpha, false).unwrap();
    driver.send(Message::SearchLoaded(
        id,
        generation,
        vec![zeta_entry],
        false,
    ));
    driver.send(Message::ItemClick(id, 0, Modifiers::default()));
    driver.send(Message::SearchLoaded(
        id,
        generation,
        vec![alpha_entry],
        true,
    ));

    let selected_paths: Vec<PathBuf> = driver.with(|app| {
        let s = &app.sessions[0];
        let visible = s.visible_entries();
        s.selection
            .chosen()
            .filter_map(|idx| visible.get(idx).map(|e| e.path.clone()))
            .collect()
    });
    assert_eq!(
        selected_paths,
        vec![zeta],
        "later search batch sorting ahead must keep the selected path intact"
    );
}

#[test]
fn save_chooser_footer_keeps_controls_at_regular_height_with_filters() {
    use ashpd::desktop::file_chooser::SaveFileOptions;
    use meridian_toolkit::surface::{Component, Surface};

    struct FooterProbe {
        session: ChooserSession,
        action_height: Option<f32>,
    }

    impl Component for FooterProbe {
        type Message = Message;

        fn update(&mut self, message: Self::Message) {
            if let Message::WindowChanged { height, .. } = message {
                self.action_height = Some(height);
            }
        }

        fn view(&self, _: &Context) -> Vec<Surface<Self::Message>> {
            let bar = chooser_footer_action_row(&self.session, false).on_sized(|w, h| {
                Message::WindowChanged {
                    id: 0,
                    width: w,
                    height: h,
                }
            });
            vec![meridian_toolkit::surface::window(
                "footer-probe",
                WindowOptions::new(),
                meridian_toolkit::column![bar, empty().expand()].expand(),
            )]
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Save(
            SaveFileOptions::default()
                .set_current_folder(crate::portal::file_path(dir.path()))
                .set_current_name("document.html")
                .set_filters([FileFilter::new("Webpage").glob("*.html")]),
        ),
        title: "Save".into(),
        parent: None,
        reply: reply_tx,
    };
    let session = build_session(1, req);
    let driver = meridian_toolkit::testing::Driver::with_size(900.0, 120.0, |_| FooterProbe {
        session,
        action_height: None,
    });
    let height = driver
        .with(|p| p.action_height)
        .expect("footer action row measured");
    assert!(
        height <= 36.0,
        "chooser footer controls must stay at regular 34 px height (got {height} px)"
    );
}

struct DensityChooserApp {
    density: meridian_toolkit::Density,
    inner: PortalApp,
}

impl meridian_toolkit::App for DensityChooserApp {
    type Message = Message;

    fn choices(&self, session: meridian_style::Choices) -> meridian_style::Choices {
        meridian_style::Choices {
            density: self.density,
            ..session
        }
    }

    fn update(&mut self, message: Message) {
        self.inner.update(message);
    }

    fn body(&self, cx: &Context) -> Body<Message> {
        self.inner.body(cx)
    }

    fn windows(&self) -> Vec<meridian_toolkit::ExtraWindow<Message>> {
        self.inner.windows()
    }
}

fn chooser_driver(
    density: meridian_toolkit::Density,
    kind: Kind,
    configure: impl FnOnce(&mut ChooserSession),
) -> meridian_toolkit::testing::AppDriver<DensityChooserApp> {
    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind,
        title: "Chooser".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut session = build_session(1, req);
    configure(&mut session);
    session.refresh_visible();
    meridian_toolkit::testing::AppDriver::with_size(900.0, 600.0, |sender| {
        let mut inner = PortalApp::headless(sender, None);
        inner.sessions.push(session);
        DensityChooserApp { density, inner }
    })
}

fn density_chooser_driver(
    density: meridian_toolkit::Density,
    dir: &Path,
    kind: Kind,
) -> meridian_toolkit::testing::AppDriver<DensityChooserApp> {
    chooser_driver(density, kind, |session| {
        session.search_open = true;
        session.view_mode = ViewMode::List;
        session.list_zoom = 20;
        let entry =
            crate::entry::inspect_path(&dir.join("alpha.txt"), false).expect("inspect alpha");
        session.entries = Rc::new(vec![entry]);
        session
            .selection_mut()
            .press(0, meridian_toolkit::Modifiers::default());
    })
}

#[test]
fn chooser_search_pill_and_rows_follow_density_tiers() {
    use ashpd::desktop::file_chooser::{OpenFileOptions, SaveFileOptions};

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("alpha.txt"), b"hello").unwrap();

    for density in meridian_toolkit::Density::ALL {
        let metrics = density.metrics();
        let open_driver = density_chooser_driver(
            density,
            dir.path(),
            Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
        );
        let search_rect = open_driver
            .drawn_background_of_key(("search-bar", 1_u64))
            .expect("chooser search bar drawn");
        assert!((search_rect.rect.height - metrics.capsule_height).abs() < 0.5);
        let expected_row = (20.0 + 2.0 * metrics.row_ends).max(metrics.table_row);
        assert!(
            open_driver
                .drawn_backgrounds()
                .into_iter()
                .any(|r| (r.rect.height - expected_row).abs() < 0.5 && r.rect.width > 300.0),
            "{density:?}: expected chooser list row height {expected_row}"
        );

        let save_driver = density_chooser_driver(
            density,
            dir.path(),
            Kind::Save(
                SaveFileOptions::default()
                    .set_current_folder(crate::portal::file_path(dir.path()))
                    .set_current_name("draft.txt"),
            ),
        );
        let save_rect = save_driver
            .drawn_background_of_key("chooser-save-name")
            .expect("chooser save filename input drawn");
        assert!(
            (save_rect.rect.height - metrics.regular_button).abs() < 0.5,
            "{density:?}: save input height {} != regular_button {}",
            save_rect.rect.height,
            metrics.regular_button
        );
    }
}

fn chooser_toggle_driver(
    dir: &Path,
    search_open: bool,
    editing: bool,
) -> meridian_toolkit::testing::AppDriver<DensityChooserApp> {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    chooser_driver(
        meridian_toolkit::Density::Default,
        Kind::Open(OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir))),
        |session| {
            session.search_open = search_open;
            session.location_input = editing.then(|| dir.display().to_string());
        },
    )
}

#[test]
fn chooser_toggle_buttons_report_active_state() {
    use meridian_toolkit::CheckState;

    let dir = tempfile::tempdir().unwrap();

    let browse = chooser_toggle_driver(dir.path(), false, false);
    assert_eq!(
        browse.check_state(&tr!("edit-location")),
        Some(CheckState::Unchecked)
    );
    assert_eq!(
        browse.check_state(&tr!("search")),
        Some(CheckState::Unchecked)
    );

    let editing = chooser_toggle_driver(dir.path(), false, true);
    assert_eq!(
        editing.check_state(&tr!("edit-location")),
        Some(CheckState::Checked)
    );
    assert_eq!(
        editing.check_state(&tr!("search")),
        Some(CheckState::Unchecked)
    );

    let searching = chooser_toggle_driver(dir.path(), true, false);
    assert_eq!(
        searching.check_state(&tr!("search")),
        Some(CheckState::Checked)
    );
}

#[test]
fn chooser_modified_column_follows_session_clock_format() {
    use ashpd::desktop::file_chooser::OpenFileOptions;
    use jiff::tz::TimeZone;

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("report.txt");
    std::fs::write(&file, "hello").unwrap();

    let tz = TimeZone::system();
    let today = jiff::Timestamp::now().to_zoned_datetime(tz.clone()).date();
    let afternoon = tz
        .to_ambiguous_zoned_datetime(today.at(14, 35, 0, 0))
        .compatible()
        .unwrap()
        .timestamp();
    let mut entry = crate::entry::inspect_path(&file, false).unwrap();
    entry.modified = Some(afternoon);

    let mut driver = chooser_driver(
        meridian_toolkit::Density::Default,
        Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        |session| {
            session.view_mode = ViewMode::List;
            session.entries = Rc::new(vec![entry]);
        },
    );
    assert!(driver.shows(&crate::prefs::date(&afternoon, true)));

    driver.set_clock_24h(false);
    assert!(driver.shows(&crate::prefs::date(&afternoon, false)));
    assert!(!driver.shows(&crate::prefs::date(&afternoon, true)));

    driver.set_clock_24h(true);
    assert!(driver.shows(&crate::prefs::date(&afternoon, true)));
}

#[test]
fn chooser_search_cancels_on_query_change_escape_and_session_close() {
    use ashpd::desktop::file_chooser::OpenFileOptions;
    use std::sync::atomic::Ordering;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("alpha.txt"), b"a").unwrap();

    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);

    driver.send(Message::ToggleSearch(id));
    driver.send(Message::SearchInput(id, "alp".into()));
    let flag1 = driver.with(|app| app.sessions[0].search_cancel.flag());
    assert!(!flag1.load(Ordering::Relaxed));

    driver.send(Message::SearchInput(id, "alpha".into()));
    assert!(flag1.load(Ordering::Relaxed));
    let flag2 = driver.with(|app| app.sessions[0].search_cancel.flag());
    assert!(!flag2.load(Ordering::Relaxed));

    driver.send(Message::EscapePressed(id));
    assert!(flag2.load(Ordering::Relaxed));

    driver.send(Message::ToggleSearch(id));
    driver.send(Message::SearchInput(id, "alpha".into()));
    let flag3 = driver.with(|app| app.sessions[0].search_cancel.flag());
    assert!(!flag3.load(Ordering::Relaxed));
    driver.send(Message::Cancel(id));
    assert!(flag3.load(Ordering::Relaxed));
}

fn probe_sidebar_y(bare: bool) -> f32 {
    use ashpd::desktop::file_chooser::OpenFileOptions;
    use meridian_toolkit::Placed;
    use std::cell::Cell;

    struct SidebarProbe {
        bare: bool,
        placed: Rc<Cell<Option<Placed>>>,
    }

    impl meridian_toolkit::App for SidebarProbe {
        type Message = Message;

        fn update(&mut self, _message: Message) {}

        fn body(&self, _: &Context) -> Body<Message> {
            let (reply_tx, _reply_rx) = oneshot::channel();
            let req = Request {
                kind: Kind::Open(OpenFileOptions::default()),
                title: "Open".into(),
                parent: None,
                reply: reply_tx,
            };
            let session = build_session(1, req);
            let placed = Rc::clone(&self.placed);
            let side: View<Message> = if self.bare {
                sidebar(vec![(
                    sidebar_title(tr!("places")),
                    vec![sidebar_item(
                        "user-home-symbolic",
                        tr!("home"),
                        true,
                        Message::Navigate(1, Location::Path(meridian_dirs::home())),
                    )],
                )])
                .expand()
                .into()
            } else {
                chooser_sidebar(&session, &Rc::new(Vec::new()))
            };
            Body::sidebar(
                side.on_placed(move |at| {
                    placed.set(Some(at));
                    Message::Redraw
                }),
                Page::new(empty()),
            )
        }
    }

    let placed = Rc::new(Cell::new(None));
    let slot = Rc::clone(&placed);
    let _driver = meridian_toolkit::testing::AppDriver::with_size(900.0, 300.0, move |_| {
        SidebarProbe { bare, placed: slot }
    });
    placed.get().expect("sidebar placed").y
}

#[test]
fn chooser_sidebar_matches_bare_scroll_alignment_and_respects_hidden_places() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let bare_y = probe_sidebar_y(true);
    let chooser_y = probe_sidebar_y(false);
    assert!(
        (chooser_y - bare_y).abs() < 0.5,
        "chooser sidebar y={chooser_y} must match bare sidebar Scroll y={bare_y}"
    );

    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(OpenFileOptions::default()),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let session = build_session(1, req);
    let home_uri = Location::Path(meridian_dirs::home()).to_uri();
    let (all_places, _) = chooser_sidebar_places(session.id, &session.location, &|_| false);
    let (without_home, _) =
        chooser_sidebar_places(session.id, &session.location, &|key| key == home_uri);
    assert_eq!(without_home.len() + 1, all_places.len());
    let (hidden_section, _) = chooser_sidebar_places(session.id, &session.location, &|key| {
        key == "section:places"
    });
    assert!(hidden_section.is_empty());

    let removable = DiskDevice {
        id: "usb-1".into(),
        object_path: None,
        drive_path: None,
        encrypted_path: None,
        name: "Thumb".into(),
        mount_point: Some(PathBuf::from("/media/thumb")),
        device_path: Some("/dev/sdb1".into()),
        fs_type: "vfat".into(),
        icon_name: "drive-removable-media-symbolic".into(),
        group: crate::disks::DeviceGroup::Removable,
        is_system: false,
        is_mounted: true,
        is_encrypted: false,
        can_eject: true,
        ejectable: true,
        can_power_off: false,
        has_active_siblings: false,
        protocol_tag: None,
        free_bytes: Some(500),
        total_bytes: Some(1_000),
        vfs_mount_id: None,
        remote_uri: None,
        is_saved_server: false,
        subtitle: None,
    };
    assert_eq!(
        chooser_sidebar_devices(
            session.id,
            &session.location,
            std::slice::from_ref(&removable),
            &|_| false
        )
        .len(),
        1
    );
    assert!(
        chooser_sidebar_devices(
            session.id,
            &session.location,
            std::slice::from_ref(&removable),
            &|k| k == "usb-1"
        )
        .is_empty()
    );
    assert!(
        chooser_sidebar_devices(session.id, &session.location, &[removable], &|k| k
            == "section:devices")
        .is_empty()
    );
}

#[test]
fn chooser_under_toolbar_clears_title_grid_and_list() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let entries: Vec<FileEntry> = (0..24)
        .map(|i| {
            let p = dir.path().join(format!("item_{i:02}.txt"));
            std::fs::write(&p, "x").unwrap();
            crate::entry::inspect_path(&p, false).unwrap()
        })
        .collect();
    let first_path = entries[0].path.clone();
    let entries = Rc::new(entries);

    let titled = chooser_driver(
        meridian_toolkit::Density::Default,
        Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        |session| {
            session.view_mode = ViewMode::Grid;
            session.grid_zoom = 64;
            session.entries = Rc::clone(&entries);
            session.selection_mut().press(0, Modifiers::default());
        },
    );
    let toolbar_h = meridian_toolkit::toolbar_height(titled.with(|app| app.inner.corner_scale));
    let path_bar = titled
        .drawn_background_of_key("path-bar")
        .expect("chooser path-bar drawn")
        .rect;
    assert!(path_bar.y + path_bar.height <= toolbar_h + 0.5);
    let titled_tile = titled
        .drawn_background_of_key(&first_path)
        .expect("titled chooser tile drawn")
        .rect;
    assert!(
        titled_tile.y > toolbar_h + 16.0,
        "titled chooser tile y={} must clear toolbar ({toolbar_h}) and title",
        titled_tile.y
    );

    let mut untitled = chooser_driver(
        meridian_toolkit::Density::Default,
        Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        |session| {
            session.title.clear();
            session.view_mode = ViewMode::Grid;
            session.grid_zoom = 64;
            session.entries = Rc::clone(&entries);
            session.selection_mut().press(0, Modifiers::default());
        },
    );
    let spacing = crate::ui::views::grid_spacing();
    let at_top = untitled
        .drawn_background_of_key(&first_path)
        .expect("untitled chooser tile drawn")
        .rect;
    assert!(
        (at_top.y - (toolbar_h + spacing)).abs() < 1.5,
        "untitled grid tile y={} must start at toolbar_h ({toolbar_h}) + spacing ({spacing})",
        at_top.y
    );
    untitled.scroll_in("item_00.txt", 96.0);
    let scrolled = untitled
        .drawn_background_of_key(&first_path)
        .expect("scrolled tile remains rendered under toolbar")
        .rect;
    assert!(
        scrolled.y < toolbar_h,
        "grid tile y={} must scroll underneath the floating toolbar ({toolbar_h})",
        scrolled.y
    );

    let header_h = meridian_toolkit::density_metrics().table_row;
    let list_driver = chooser_driver(
        meridian_toolkit::Density::Default,
        Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        |session| {
            session.title.clear();
            session.view_mode = ViewMode::List;
            session.list_zoom = 20;
            session.entries = entries;
            session.selection_mut().press(0, Modifiers::default());
        },
    );
    let row_h = crate::ui::views::list_row_height(20.0);
    let selected_row = list_driver
        .drawn_backgrounds()
        .into_iter()
        .find(|r| (r.rect.height - row_h).abs() < 0.5 && r.rect.width > 300.0)
        .expect("selected chooser list row drawn")
        .rect;
    assert!(
        selected_row.y >= toolbar_h + header_h - 0.5 && selected_row.y < 2.0 * toolbar_h + header_h,
        "untitled list row y={} must clear toolbar ({toolbar_h}) + header ({header_h}) once",
        selected_row.y
    );
}

#[test]
fn chooser_search_back_and_narrow_toolbar_match_main_window() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("note.txt"), b"hi").unwrap();

    let mut driver = chooser_driver(
        meridian_toolkit::Density::Default,
        Kind::Open(OpenFileOptions::default().set_current_folder(crate::portal::file_path(&sub))),
        |session| {
            session.history = vec![
                Location::Path(dir.path().to_path_buf()),
                Location::Path(sub.clone()),
            ];
            session.history_pos = 1;
            session.search_open = true;
            session.search_text = "note".into();
        },
    );
    // Back closes search first instead of stepping directory history.
    driver.send(Message::GoBack(1));
    assert!(!driver.with(|app| app.inner.sessions[0].search_open));
    assert_eq!(
        driver.with(|app| app.inner.sessions[0].location.clone()),
        Location::Path(sub.clone())
    );

    // Narrow mode hides Forward/Up/View buttons from toolbar and keeps view switch via SetViewMode.
    driver.send(Message::WindowChanged {
        id: 1,
        width: 420.0,
        height: 700.0,
    });
    assert!(driver.with(|app| app.inner.sessions[0].narrow));
    assert!(!driver.shows(&tr!("forward")));
    assert!(!driver.shows(&tr!("parent-folder")));

    driver.send(Message::SetViewMode(1, ViewMode::List));
    assert_eq!(
        driver.with(|app| app.inner.sessions[0].view_mode),
        ViewMode::List
    );
    driver.send(Message::SetViewMode(1, ViewMode::Grid));
    assert_eq!(
        driver.with(|app| app.inner.sessions[0].view_mode),
        ViewMode::Grid
    );
}

#[test]
fn save_chooser_footer_fits_within_narrow_widths_with_filters() {
    use ashpd::desktop::file_chooser::SaveFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Save(
            SaveFileOptions::default()
                .set_current_folder(crate::portal::file_path(dir.path()))
                .set_current_name("document.html")
                .set_filters([
                    FileFilter::new("All Supported Webpage Documents").glob("*.html"),
                    FileFilter::new("All Files").glob("*"),
                ]),
        ),
        title: "Save".into(),
        parent: None,
        reply: reply_tx,
    };
    let session = build_session(1, req);
    let mut driver = meridian_toolkit::testing::AppDriver::new(|sender| {
        let mut inner = PortalApp::headless(sender, None);
        inner.sessions.push(session);
        DensityChooserApp {
            density: meridian_toolkit::Density::Default,
            inner,
        }
    });
    for width in [420.0_f32, 520.0_f32, 700.0_f32, 900.0_f32] {
        driver.resize(width, 600.0);
        driver.run_until("chooser footer resized", |d| {
            d.with(|app| app.inner.sessions[0].window_size == Some((width, 600.0)))
        });
        let save = driver
            .drawn_background_of_key("chooser-save-name")
            .unwrap_or_else(|| panic!("chooser-save-name must be drawn at width {width}"))
            .rect;
        let filter = driver
            .drawn_background_of_key("chooser-filter-picker")
            .unwrap_or_else(|| panic!("chooser-filter-picker must be drawn at width {width}"))
            .rect;
        let cancel = driver
            .drawn_background_of_key("chooser-cancel")
            .unwrap_or_else(|| panic!("chooser-cancel must be drawn at width {width}"))
            .rect;
        let accept = driver
            .drawn_background_of_key("chooser-accept")
            .unwrap_or_else(|| panic!("chooser-accept must be drawn at width {width}"))
            .rect;
        for (name, rect) in [
            ("chooser-save-name", save),
            ("chooser-filter-picker", filter),
            ("chooser-cancel", cancel),
            ("chooser-accept", accept),
        ] {
            assert!(
                rect.x >= 0.0 && rect.x + rect.width <= width + 0.5,
                "{name} ({rect:?}) overflowed width {width}"
            );
        }
        assert!(
            save.width >= 140.0,
            "save input squeezed to {} px at width {width}",
            save.width
        );
        assert!(
            cancel.width >= 48.0 && accept.width >= 48.0,
            "footer buttons squeezed at width {width}: cancel={cancel:?} accept={accept:?}"
        );
        assert!(
            cancel.x + cancel.width <= accept.x + 0.5,
            "cancel ({cancel:?}) overlaps accept ({accept:?}) at width {width}"
        );
        if width < 760.0 {
            assert!(
                accept.y >= save.y + save.height - 0.5,
                "narrow footer at width {width} must stack accept ({accept:?}) below save input ({save:?})"
            );
        } else {
            assert!(
                (accept.y - save.y).abs() < 4.0,
                "wide footer at width {width} must stay on one row: save={save:?} accept={accept:?}"
            );
        }
    }
}

#[test]
fn clicking_chooser_search_clear_keeps_focus_in_search_field() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    struct PrimaryChooserApp(PortalApp);

    impl meridian_toolkit::App for PrimaryChooserApp {
        type Message = Message;

        fn update(&mut self, message: Message) {
            self.0.update(message);
        }

        fn body(&self, cx: &Context) -> Body<Message> {
            let session = &self.0.sessions[0];
            chooser_body(
                session,
                &self.0.devices,
                &self.0.thumbnails,
                cx.clock_24h(),
                cx.style().corner_scale,
            )
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.txt");
    let next = dir.path().join("next.txt");
    std::fs::write(&report, b"top").unwrap();
    std::fs::write(&next, b"other").unwrap();
    let entries = vec![
        crate::entry::inspect_path(&report, false).unwrap(),
        crate::entry::inspect_path(&next, false).unwrap(),
    ];

    for mode in [ViewMode::Grid, ViewMode::List] {
        let (reply_tx, _reply_rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            title: "Chooser".into(),
            parent: None,
            reply: reply_tx,
        };
        let mut session = build_session(1, req);
        session.view_mode = mode;
        session.entries = Rc::new(entries.clone());
        session.refresh_visible();
        let mut driver = meridian_toolkit::testing::AppDriver::with_size(900.0, 600.0, |tx| {
            let mut inner = PortalApp::headless(tx, None);
            inner.sessions.push(session);
            PrimaryChooserApp(inner)
        });

        driver.send(Message::ToggleSearch(1));
        driver.shortcut("r");
        driver.shortcut("e");
        assert_eq!(
            driver.with(|app| app.0.sessions[0].search_text.clone()),
            "re",
            "mode={mode:?}: typing after opening chooser search should enter search field"
        );

        let pill = driver
            .drawn_background_of_key(("search-bar", 1_u64))
            .expect("chooser search pill drawn")
            .rect;
        driver.click_at(pill.x + pill.width - 17.0, pill.y + pill.height / 2.0);
        assert!(
            driver.with(|app| app.0.sessions[0].search_text.is_empty()),
            "mode={mode:?}: clicking chooser clear button should empty search text"
        );

        driver.shortcut("n");
        driver.shortcut("e");
        driver.shortcut("x");
        driver.shortcut("t");
        assert_eq!(
            driver.with(|app| app.0.sessions[0].search_text.clone()),
            "next",
            "mode={mode:?}: typing after clicking chooser clear must stay in search field"
        );
    }
}

#[test]
fn portal_update_changed_gates_duplicate_devices_empty_thumbnails_and_noop_band() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let photo = dir.path().join("photo.png");
    std::fs::write(&photo, b"\x89PNG\r\n\x1a\n").unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let unrelated = other_dir.path().join("other.png");
    std::fs::write(&unrelated, b"\x89PNG\r\n\x1a\n").unwrap();

    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default()
                .set_current_folder(crate::portal::file_path(dir.path()))
                .set_multiple(true),
        ),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let _driver = meridian_toolkit::testing::AppDriver::new(|sender| {
        let mut app = PortalApp::headless(sender, None);
        assert!(app.update_changed(Message::Incoming(Arc::new(Mutex::new(Some(req))))));

        let id = app.sessions[0].id;
        assert_eq!(
            app.sessions[0].entries.len(),
            1,
            "local folder preloads synchronously"
        );
        let entries_before = Rc::clone(&app.sessions[0].entries);
        let visible_before = Rc::clone(&app.sessions[0].visible);
        let mtime = crate::thumbnails::mtime_of(&app.sessions[0].entries[0]);

        assert!(!app.update_changed(Message::Devices(Vec::new())));

        let thumb_other = other_dir.path().join("thumb-other.png");
        assert!(!app.update_changed(Message::ThumbnailsReady(vec![(
            unrelated.clone(),
            1,
            thumb_other,
        )])));
        assert_eq!(app.sessions[0].thumb_gen, 0);

        let thumb_photo = dir.path().join("thumb-photo.png");
        assert!(app.update_changed(Message::ThumbnailsReady(vec![(
            photo.clone(),
            mtime,
            thumb_photo.clone(),
        )])));
        assert_eq!(app.sessions[0].thumb_gen, 1);
        assert!(Rc::ptr_eq(&app.sessions[0].entries, &entries_before));
        assert!(Rc::ptr_eq(&app.sessions[0].visible, &visible_before));
        assert_eq!(
            app.thumbnails
                .thumbnail_for(&app.sessions[0].entries[0])
                .as_deref(),
            Some(thumb_photo.as_path())
        );

        let band = BandPick {
            cells: vec![0],
            keys: Modifiers::default(),
            ended: false,
        };
        assert!(app.update_changed(Message::BandSelect(id, band.clone())));
        let sel_after_first = Rc::clone(&app.sessions[0].selection);
        assert!(!app.update_changed(Message::BandSelect(id, band)));
        assert!(Rc::ptr_eq(&app.sessions[0].selection, &sel_after_first));
        app
    });
}

#[test]
fn save_name_typing_preserves_visible_entries_and_selection_rc_identity() {
    use ashpd::desktop::file_chooser::SaveFileOptions;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "hello").unwrap();

    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Save(
            SaveFileOptions::default()
                .set_current_folder(crate::portal::file_path(dir.path()))
                .set_current_name("draft.txt"),
        ),
        title: "Save".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);
    let (entries_rc, visible_rc, sel_rc) = driver.with(|app| {
        let s = &app.sessions[0];
        assert_eq!(s.visible.len(), 1);
        (
            Rc::clone(&s.entries),
            Rc::clone(&s.visible),
            Rc::clone(&s.selection),
        )
    });

    driver.send(Message::SaveNameInput(id, "report-2026.txt".into()));
    driver.with(|app| {
        let s = &app.sessions[0];
        assert_eq!(s.save_name, "report-2026.txt");
        assert!(Rc::ptr_eq(&s.entries, &entries_rc));
        assert!(Rc::ptr_eq(&s.visible, &visible_rc));
        assert!(Rc::ptr_eq(&s.selection, &sel_rc));
    });
}

#[test]
fn chooser_merges_streamed_chunks_in_sorted_order_preserving_selection() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let alpha = dir.path().join("alpha.txt");
    let beta = dir.path().join("beta.txt");
    let gamma = dir.path().join("gamma.txt");
    for path in [&alpha, &beta, &gamma] {
        std::fs::write(path, "x").unwrap();
    }
    let e_alpha = crate::entry::inspect_path(&alpha, false).unwrap();
    let e_beta = crate::entry::inspect_path(&beta, false).unwrap();
    let e_gamma = crate::entry::inspect_path(&gamma, false).unwrap();

    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver =
        meridian_toolkit::testing::AppDriver::new(|sender| PortalApp::headless(sender, None));
    driver.send(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
    let id = driver.with(|app| app.session_ids()[0]);
    let gen_id = driver.with(|app| app.sessions[0].load_gen);

    driver.send(Message::FolderChunk(
        id,
        gen_id + 1,
        vec![e_gamma.clone()],
        false,
    ));
    assert_eq!(driver.with(|app| app.sessions[0].entries.len()), 3);

    let mut app_driver = meridian_toolkit::testing::AppDriver::new(|sender| {
        let mut app = PortalApp::headless(sender, None);
        let (tx, _rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            title: "Open".into(),
            parent: None,
            reply: tx,
        };
        let mut s = build_session(1, req);
        s.sort_key = SortKey::Name;
        s.sort_reversed = false;
        s.load_gen = 7;
        s.load_listed = false;
        s.load_sort = (SortKey::Name, false, crate::prefs::folders_first());
        app.sessions.push(s);
        app
    });

    app_driver.send(Message::FolderChunk(1, 7, vec![e_gamma], false));
    app_driver.send(Message::ItemClick(1, 0, Modifiers::default()));
    app_driver.send(Message::FolderChunk(1, 7, vec![e_alpha, e_beta], true));

    app_driver.with(|app| {
        let s = &app.sessions[0];
        let names: Vec<&str> = s.visible.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha.txt", "beta.txt", "gamma.txt"]);
        assert_eq!(s.selected_paths(), vec![gamma.clone()]);
    });
}

#[test]
fn chooser_persists_selection_when_reloaded_item_arrives_in_later_chunk() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let alpha = dir.path().join("alpha.txt");
    let beta = dir.path().join("beta.txt");
    let gamma = dir.path().join("gamma.txt");
    for path in [&alpha, &beta, &gamma] {
        std::fs::write(path, "x").unwrap();
    }
    let e_alpha = crate::entry::inspect_path(&alpha, false).unwrap();
    let e_beta = crate::entry::inspect_path(&beta, false).unwrap();
    let e_gamma = crate::entry::inspect_path(&gamma, false).unwrap();

    let mut app_driver = meridian_toolkit::testing::AppDriver::new(|sender| {
        let mut app = PortalApp::headless(sender, None);
        let (tx, _rx) = oneshot::channel();
        let req = Request {
            kind: Kind::Open(
                OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
            ),
            title: "Open".into(),
            parent: None,
            reply: tx,
        };
        let mut s = build_session(1, req);
        s.sort_key = SortKey::Name;
        s.sort_reversed = false;
        s.entries = Rc::new(vec![e_alpha.clone(), e_beta.clone(), e_gamma.clone()]);
        s.refresh_visible();
        s.select_paths(std::slice::from_ref(&gamma));
        s.load_gen = 9;
        s.load_listed = false;
        s.load_sort = (SortKey::Name, false, crate::prefs::folders_first());
        app.sessions.push(s);
        app
    });

    // Chunk 1 omits `gamma.txt`, temporarily emptying selection; chunk 2 restores it.
    app_driver.send(Message::FolderChunk(1, 9, vec![e_alpha], false));
    assert!(app_driver.with(|app| app.sessions[0].selected_paths().is_empty()));
    app_driver.send(Message::FolderChunk(1, 9, vec![e_beta, e_gamma], true));

    app_driver.with(|app| {
        let s = &app.sessions[0];
        assert_eq!(s.selected_paths(), vec![gamma]);
        assert_eq!(s.pending_select, Vec::<PathBuf>::new());
    });
}

#[test]
fn chooser_preloads_only_on_initial_open_not_navigation() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let initial_dir = tempfile::tempdir().unwrap();
    let next_dir = tempfile::tempdir().unwrap();
    std::fs::write(initial_dir.path().join("first.txt"), "1").unwrap();
    std::fs::write(next_dir.path().join("second.txt"), "2").unwrap();

    let (reply_tx, _reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default()
                .set_current_folder(crate::portal::file_path(initial_dir.path())),
        ),
        title: "Open".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut driver = meridian_toolkit::testing::AppDriver::new(|sender| {
        let mut app = PortalApp::headless(sender, None);
        app.update(Message::Incoming(Arc::new(Mutex::new(Some(req)))));
        assert_eq!(
            app.sessions[0].entries.len(),
            1,
            "initial open preloads local directory synchronously"
        );
        let id = app.sessions[0].id;
        app.update(Message::Navigate(
            id,
            Location::Path(next_dir.path().to_path_buf()),
        ));
        assert!(
            !app.sessions[0].load_listed,
            "subsequent navigation must load asynchronously instead of synchronous preload"
        );
        app
    });
    driver.run_until("async navigation finishes", |d| {
        d.with(|app| {
            let s = &app.sessions[0];
            s.load_listed && s.entries.iter().any(|e| e.name == "second.txt")
        })
    });
}

#[test]
fn narrow_chooser_keeps_search_bar_visible_and_editable() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("report.txt"), b"ok").unwrap();

    let mut driver = chooser_driver(
        meridian_toolkit::Density::Default,
        Kind::Open(
            OpenFileOptions::default().set_current_folder(crate::portal::file_path(dir.path())),
        ),
        |session| {
            session.search_open = true;
        },
    );
    for width in [360.0_f32, 420.0, 520.0, 600.0] {
        driver.resize(width, 520.0);
        let pill = driver
            .drawn_background_of_key(("search-bar", 1_u64))
            .unwrap_or_else(|| panic!("chooser search pill missing at width {width}"))
            .rect;
        assert!(
            pill.width >= 100.0,
            "chooser search pill squeezed to {} px at width {width}",
            pill.width
        );
        assert!(
            pill.x >= 0.0 && pill.x + pill.width <= width + 0.5,
            "chooser search pill ({pill:?}) overflowed width {width}"
        );
    }

    driver.resize(360.0, 520.0);
    driver.type_into_key(("search-bar", 1_u64), "rep");
    assert_eq!(
        driver.with(|app| app.inner.sessions[0].search_text.clone()),
        "rep",
        "narrow chooser search pill must accept typed input"
    );
}

struct MenuChooserApp(PortalApp);

impl meridian_toolkit::App for MenuChooserApp {
    type Message = Message;

    fn update(&mut self, message: Message) {
        self.0.update(message);
    }

    fn body(&self, cx: &Context) -> Body<Message> {
        let Some(session) = self.0.sessions.first() else {
            return Body::page(Page::new(empty()));
        };
        chooser_body(
            session,
            &self.0.devices,
            &self.0.thumbnails,
            cx.clock_24h(),
            cx.style().corner_scale,
        )
    }
}

fn find_chooser_menu_item(
    driver: &meridian_toolkit::testing::AppDriver<MenuChooserApp>,
    menu_label: &str,
    item_label: &str,
) -> (u32, bool, Option<String>) {
    let snapshot = driver
        .app_menu_snapshot()
        .expect("chooser global menu snapshot");
    let menu = snapshot
        .menus
        .iter()
        .find(|m| m.label == menu_label)
        .unwrap_or_else(|| panic!("menu {menu_label:?} missing"));
    let item = menu
        .items
        .iter()
        .find(|i| i.label == item_label)
        .unwrap_or_else(|| panic!("item {item_label:?} missing in {menu_label:?}"));
    (item.id, item.enabled, item.accelerator.clone())
}

#[test]
fn chooser_publishes_localized_name_and_global_menu_bar() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    assert_eq!(PortalApp::about().name, tr!("file-chooser"));
    assert_eq!(PortalApp::shortcut_sections().len(), 2);

    let desktop = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/data/org.hexmoss.Spiral.Chooser.desktop.in"
    ))
    .expect("chooser desktop entry template");
    assert!(desktop.contains("Name=File Chooser\n"));
    assert!(desktop.contains("StartupWMClass=org.hexmoss.Spiral.Chooser\n"));

    let dir = tempfile::tempdir().unwrap();
    let report = dir.path().join("report.txt");
    std::fs::write(&report, b"body").unwrap();
    let entry = crate::entry::inspect_path(&report, false).unwrap();

    let (reply_tx, mut reply_rx) = oneshot::channel();
    let req = Request {
        kind: Kind::Open(
            OpenFileOptions::default()
                .set_multiple(true)
                .set_current_folder(crate::portal::file_path(dir.path())),
        ),
        title: "Open Files".into(),
        parent: None,
        reply: reply_tx,
    };
    let mut session = build_session(1, req);
    session.entries = Rc::new(vec![entry]);
    session.refresh_visible();

    let mut driver =
        meridian_toolkit::testing::AppDriver::with_about(PortalApp::about(), 900.0, 600.0, |tx| {
            let mut inner = PortalApp::headless(tx, None);
            inner.sessions.push(session);
            MenuChooserApp(inner)
        });

    let snapshot = driver
        .app_menu_snapshot()
        .expect("chooser global menu snapshot");
    let headers: Vec<(&str, Option<char>)> = snapshot
        .menus
        .iter()
        .map(|m| (m.label.as_str(), m.mnemonic))
        .collect();
    let expected = [
        (tr!("file-chooser"), None),
        (tr!("file"), Some('f')),
        (tr!("edit"), Some('e')),
        (tr!("view"), Some('v')),
        (tr!("go"), Some('g')),
    ];
    let expected_refs: Vec<(&str, Option<char>)> = expected
        .iter()
        .map(|(label, mnemonic)| (label.as_str(), *mnemonic))
        .collect();
    assert_eq!(headers, expected_refs);

    let accept_label = driver.with(|app| app.0.sessions[0].accept_label.clone());
    assert!(!find_chooser_menu_item(&driver, &tr!("file"), &accept_label).1);
    assert!(find_chooser_menu_item(&driver, &tr!("edit"), &tr!("select-all")).1);
    assert!(!find_chooser_menu_item(&driver, &tr!("view"), &tr!("quick-preview")).1);

    let (select_all_id, _, _) = find_chooser_menu_item(&driver, &tr!("edit"), &tr!("select-all"));
    driver.activate_global_menu_item(select_all_id);
    assert!(find_chooser_menu_item(&driver, &tr!("file"), &accept_label).1);
    assert!(find_chooser_menu_item(&driver, &tr!("view"), &tr!("quick-preview")).1);

    let (grid_id, _, grid_accel) = find_chooser_menu_item(&driver, &tr!("view"), &tr!("grid"));
    assert_eq!(grid_accel.as_deref(), Some("Ctrl+1"));
    driver.activate_global_menu_item(grid_id);
    assert_eq!(
        driver.with(|app| app.0.sessions[0].view_mode),
        ViewMode::Grid
    );

    let (cancel_id, _, _) = find_chooser_menu_item(&driver, &tr!("file"), &tr!("cancel"));
    driver.activate_global_menu_item(cancel_id);
    assert!(driver.with(|app| app.0.sessions.is_empty()));
    assert!(matches!(reply_rx.try_recv(), Ok(Some(Err(_)))));
}

#[test]
fn save_chooser_global_menu_exposes_new_folder() {
    use ashpd::desktop::file_chooser::SaveFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let (save_tx, _save_rx) = oneshot::channel();
    let save_req = Request {
        kind: Kind::Save(
            SaveFileOptions::default()
                .set_current_name("draft.txt")
                .set_current_folder(crate::portal::file_path(dir.path())),
        ),
        title: "Save File".into(),
        parent: None,
        reply: save_tx,
    };
    let mut save_session = build_session(2, save_req);
    save_session.refresh_visible();
    let save_driver =
        meridian_toolkit::testing::AppDriver::with_about(PortalApp::about(), 900.0, 600.0, |tx| {
            let mut inner = PortalApp::headless(tx, None);
            inner.sessions.push(save_session);
            MenuChooserApp(inner)
        });
    let (_, new_folder_enabled, new_folder_accel) =
        find_chooser_menu_item(&save_driver, &tr!("file"), &tr!("new-folder-2"));
    assert!(new_folder_enabled);
    assert_eq!(new_folder_accel.as_deref(), Some("Ctrl+Shift+N"));
}

#[test]
fn chooser_wide_window_path_bar_expands_past_460px() {
    use ashpd::desktop::file_chooser::OpenFileOptions;

    let dir = tempfile::tempdir().unwrap();
    let deep = dir
        .path()
        .join("projects")
        .join("archive")
        .join("documents")
        .join("notes")
        .join("drafts");
    std::fs::create_dir_all(&deep).unwrap();

    let mut driver = chooser_driver(
        meridian_toolkit::Density::Default,
        Kind::Open(OpenFileOptions::default().set_current_folder(crate::portal::file_path(&deep))),
        |_| {},
    );
    driver.resize(1440.0, 600.0);
    let wide_bar = driver
        .drawn_background_of_key("path-bar")
        .expect("chooser path-bar drawn in wide window")
        .rect;

    assert!(
        wide_bar.width > 460.0,
        "chooser deep path bar in 1440 px window must grow past 460 px, got {} px",
        wide_bar.width
    );
    assert!(
        !driver.shows("…"),
        "chooser deep path bar in 1440 px window must not fold prematurely: {:?}",
        driver.texts()
    );
}
