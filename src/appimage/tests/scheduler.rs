use std::collections::HashMap;
use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use meridian_desktop::keyfile::KeyFile;
use url::Url;

use super::super::config::{AppImageConfig, AppImageConfigStore, load_store, save_store_unlocked};
use super::super::desktop::DESKTOP_GROUP;
use super::super::elf::host_elf_machine;
use super::super::extract::ExtractedMetadata;
use super::super::forge::{HttpPolicy, build_agent, download_to_sibling_temp};
use super::super::integrate::{SIZE_KEY, acquire_lock, copy_then_remove_across_fs, sync_all_with};
use super::super::scheduler::{due_auto_updates, run_scheduled_check_with};
use super::super::update::{
    AvailableUpdate, UpdateApplyOutcome, UpdateCheckOutcome, UpdateError, apply_update_with,
    check_for_update_with, swap_verified_appimage,
};
use super::updater::{MockResponse, build_type2_elf_with_sections, spawn_mock_http};
use super::{remove_trashed_file, test_paths};
use crate::appimage::appimage_id;

struct TrashInfoCleanup(Vec<PathBuf>);

impl Drop for TrashInfoCleanup {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

fn find_trashinfo_matching(prefix: &str) -> Vec<PathBuf> {
    let mut matches = Vec::new();
    for folder in crate::trash::folders() {
        let info_dir = folder.join("info");
        let Ok(entries) = fs::read_dir(info_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(prefix) {
                matches.push(entry.path());
            }
        }
    }
    matches
}

#[test]
fn scheduler_rejects_path_traversal_and_symlink_keys() {
    let dir = tempfile::tempdir().unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(paths.applications_dir.join("sub")).unwrap();

    let outside = dir.path().join("Outside.AppImage");
    fs::write(&outside, b"stub").unwrap();
    fs::write(paths.applications_dir.join("sub/Nested.AppImage"), b"stub").unwrap();
    fs::write(paths.applications_dir.join("Safe.AppImage"), b"stub").unwrap();
    std::os::unix::fs::symlink(&outside, paths.applications_dir.join("Link.AppImage")).unwrap();

    let cfg = |url: &str| AppImageConfig {
        update_url: url.to_owned(),
        auto_update: true,
        last_checked: 0,
        ..AppImageConfig::default()
    };
    let store = AppImageConfigStore {
        apps: [
            (
                "../Outside.AppImage".to_owned(),
                cfg("https://github.com/owner/rel"),
            ),
            (
                outside.to_string_lossy().into_owned(),
                cfg("https://github.com/owner/abs"),
            ),
            (
                "sub/Nested.AppImage".to_owned(),
                cfg("https://github.com/owner/sub"),
            ),
            (
                "Link.AppImage".to_owned(),
                cfg("https://github.com/owner/link"),
            ),
            (
                "Safe.AppImage".to_owned(),
                cfg("https://github.com/owner/safe"),
            ),
        ]
        .into_iter()
        .collect(),
    };
    save_store_unlocked(&paths.config_path, &store).unwrap();

    let due = due_auto_updates(&paths, 500_000);
    let names: Vec<&str> = due.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, vec!["Safe.AppImage"]);
}

#[test]
fn scheduler_does_not_stamp_last_checked_on_transient_check_failure() {
    let dir = tempfile::tempdir().unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(&paths.applications_dir).unwrap();
    fs::write(paths.applications_dir.join("Flaky.AppImage"), b"stub").unwrap();

    let (base, handle) = spawn_mock_http(
        |_| {
            HashMap::from([(
                ("HEAD".to_owned(), "/flaky/App.AppImage".to_owned()),
                MockResponse {
                    status: 503,
                    headers: Vec::new(),
                    body: Vec::new(),
                },
            )])
        },
        1,
    );

    let initial_checked = 1_000i64;
    let cfg = AppImageConfig {
        update_url: format!("{base}/flaky/App.AppImage"),
        auto_update: true,
        last_checked: initial_checked,
        ..AppImageConfig::default()
    };
    save_store_unlocked(
        &paths.config_path,
        &AppImageConfigStore {
            apps: [("Flaky.AppImage".to_owned(), cfg.clone())].into(),
        },
    )
    .unwrap();

    let err_503 = run_scheduled_check_with(
        &paths,
        "Flaky.AppImage",
        &cfg,
        HttpPolicy::LoopbackTest,
        None,
    );
    assert!(matches!(err_503, Err(UpdateError::HttpStatus(503))));
    handle.join().unwrap();

    let after_503 = load_store(&paths.config_path)
        .unwrap()
        .apps
        .get("Flaky.AppImage")
        .unwrap()
        .last_checked;
    assert_eq!(
        after_503, initial_checked,
        "transient HTTP 503 check failure must not stamp last_checked"
    );

    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = closed.local_addr().unwrap().port();
    drop(closed);
    let dead_cfg = AppImageConfig {
        update_url: format!("http://127.0.0.1:{dead_port}/offline/App.AppImage"),
        auto_update: true,
        last_checked: initial_checked,
        ..AppImageConfig::default()
    };
    let err_net = run_scheduled_check_with(
        &paths,
        "Flaky.AppImage",
        &dead_cfg,
        HttpPolicy::LoopbackTest,
        None,
    );
    assert!(matches!(err_net, Err(UpdateError::Http(_))));
    let after_net = load_store(&paths.config_path)
        .unwrap()
        .apps
        .get("Flaky.AppImage")
        .unwrap()
        .last_checked;
    assert_eq!(
        after_net, initial_checked,
        "transient network check failure must not stamp last_checked"
    );
}

#[test]
fn swap_rollback_removes_orphan_trashinfo() {
    let data_home = meridian_dirs::data_home();
    fs::create_dir_all(&data_home).unwrap();
    let dir = tempfile::tempdir_in(&data_home).unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(&paths.applications_dir).unwrap();

    let unique_stem = format!("RollbackOrphan-{}", std::process::id());
    let file_name = format!("{unique_stem}.AppImage");
    let installed = paths.applications_dir.join(&file_name);
    let original = b"original-appimage-bytes".to_vec();
    fs::write(&installed, &original).unwrap();

    let missing_temp = paths.applications_dir.join("does-not-exist.tmp");
    let avail = AvailableUpdate {
        version: "v2.0.0".to_owned(),
        download_url: "https://example.org/app.AppImage".to_owned(),
        asset_name: file_name,
        expected_sha256: None,
        etag: None,
        last_modified: None,
    };

    let res = swap_verified_appimage(&installed, &missing_temp, &avail, None, &paths);
    assert!(matches!(res, Err(UpdateError::Io(_))));
    assert_eq!(
        fs::read(&installed).unwrap(),
        original,
        "rollback must restore the original AppImage"
    );

    let orphans = find_trashinfo_matching(&unique_stem);
    let _cleanup = TrashInfoCleanup(orphans.clone());
    assert!(
        orphans.is_empty(),
        "rollback must remove the trashed .trashinfo instead of leaving orphans: {orphans:?}"
    );
}

type LockObservation = (Option<String>, Option<u64>);

fn spawn_lock_watcher(
    installed: PathBuf,
    lock_path: PathBuf,
    config_path: PathBuf,
    desktop_file: PathBuf,
    old_bytes: Vec<u8>,
    file_name: &'static str,
) -> thread::JoinHandle<Option<LockObservation>> {
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if fs::read(&installed).ok().as_deref() != Some(old_bytes.as_slice()) {
                let _guard = acquire_lock(&lock_path).unwrap();
                let ver = load_store(&config_path)
                    .ok()
                    .and_then(|s| s.apps.get(file_name).map(|c| c.current_version.clone()));
                let size = KeyFile::load(&desktop_file)
                    .ok()
                    .and_then(|kf| kf.uint64(DESKTOP_GROUP, SIZE_KEY));
                return Some((ver, size));
            }
            thread::yield_now();
        }
        None
    })
}

fn ranged_fallback_routes() -> HashMap<(String, String), MockResponse> {
    let empty = |status| MockResponse {
        status,
        headers: Vec::new(),
        body: Vec::new(),
    };
    let partial = |etag: &str| MockResponse {
        status: 206,
        headers: vec![("ETag".to_owned(), etag.to_owned())],
        body: b"x".to_vec(),
    };
    HashMap::from([
        (
            ("HEAD".to_owned(), "/no-head-405/App.AppImage".to_owned()),
            empty(405),
        ),
        (
            ("GET".to_owned(), "/no-head-405/App.AppImage".to_owned()),
            partial("\"etag-405\""),
        ),
        (
            ("HEAD".to_owned(), "/signed-403/App.AppImage".to_owned()),
            empty(403),
        ),
        (
            ("GET".to_owned(), "/signed-403/App.AppImage".to_owned()),
            partial("\"etag-403\""),
        ),
        (
            ("HEAD".to_owned(), "/real-403/App.AppImage".to_owned()),
            empty(403),
        ),
        (
            ("GET".to_owned(), "/real-403/App.AppImage".to_owned()),
            empty(403),
        ),
    ])
}

#[test]
fn apply_update_holds_lock_across_store_and_sync() {
    let host_machine = host_elf_machine().expect("supported test arch");
    let data_home = meridian_dirs::data_home();
    fs::create_dir_all(&data_home).unwrap();
    let dir = tempfile::tempdir_in(&data_home).unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(&paths.applications_dir).unwrap();
    fs::create_dir_all(&paths.desktop_dir).unwrap();

    let file_name = "LockOrder.AppImage";
    let installed = paths.applications_dir.join(file_name);
    let old_bytes = build_type2_elf_with_sections(host_machine, None);
    fs::write(&installed, &old_bytes).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o755)).unwrap();

    let mut new_bytes = build_type2_elf_with_sections(host_machine, None);
    new_bytes.extend_from_slice(b"UPDATED_LOCK_ORDER_PAYLOAD");
    let new_len = new_bytes.len() as u64;

    let cfg = AppImageConfig {
        update_url: "https://example.org/LockOrder.AppImage".to_owned(),
        current_version: "v1.0.0".to_owned(),
        ..AppImageConfig::default()
    };
    save_store_unlocked(
        &paths.config_path,
        &AppImageConfigStore {
            apps: [(file_name.to_owned(), cfg.clone())].into(),
        },
    )
    .unwrap();
    sync_all_with(&paths, |_| ExtractedMetadata::default()).unwrap();

    let (base, server) = spawn_mock_http(
        move |_| {
            HashMap::from([(
                ("GET".to_owned(), "/LockOrder.AppImage".to_owned()),
                MockResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: new_bytes,
                },
            )])
        },
        1,
    );

    let desktop_file = paths.desktop_file(&appimage_id(installed.file_name().unwrap()));
    let watcher = spawn_lock_watcher(
        installed.clone(),
        paths.lock_path.clone(),
        paths.config_path.clone(),
        desktop_file,
        old_bytes,
        file_name,
    );

    let trashed_before: Vec<_> = crate::trash::list().into_iter().map(|e| e.path).collect();
    let avail = AvailableUpdate {
        version: "v2.0.0".to_owned(),
        download_url: format!("{base}/LockOrder.AppImage"),
        asset_name: file_name.to_owned(),
        expected_sha256: None,
        etag: None,
        last_modified: None,
    };
    apply_update_with(
        &installed,
        &avail,
        Some(&cfg),
        &paths,
        HttpPolicy::LoopbackTest,
    )
    .unwrap();
    server.join().unwrap();
    let observed = watcher.join().unwrap().expect("watcher saw swap");

    for entry in crate::trash::list() {
        if !trashed_before.contains(&entry.path)
            && entry.trash_original.as_deref() == Some(installed.as_path())
        {
            remove_trashed_file(&entry.path);
        }
    }

    assert_eq!(
        observed.0.as_deref(),
        Some("v2.0.0"),
        "lock must stay held until appimages.toml is updated"
    );
    assert_eq!(
        observed.1,
        Some(new_len),
        "lock must stay held until managed desktop entry sync finishes"
    );
}

#[test]
fn direct_url_head_405_and_403_fall_back_to_ranged_get() {
    let (base, handle) = spawn_mock_http(|_| ranged_fallback_routes(), 8);

    let cfg_405 = AppImageConfig {
        update_url: format!("{base}/no-head-405/App.AppImage"),
        ..AppImageConfig::default()
    };
    let UpdateCheckOutcome::Available(avail_405) =
        check_for_update_with(&cfg_405, HttpPolicy::LoopbackTest, None).unwrap()
    else {
        panic!("expected Available after 405 HEAD fallback");
    };
    assert_eq!(avail_405.etag.as_deref(), Some("\"etag-405\""));

    let cfg_405_same = AppImageConfig {
        update_url: format!("{base}/no-head-405/App.AppImage"),
        etag: "\"etag-405\"".to_owned(),
        ..AppImageConfig::default()
    };
    assert!(matches!(
        check_for_update_with(&cfg_405_same, HttpPolicy::LoopbackTest, None),
        Ok(UpdateCheckOutcome::UpToDate { .. })
    ));

    let cfg_403 = AppImageConfig {
        update_url: format!("{base}/signed-403/App.AppImage"),
        ..AppImageConfig::default()
    };
    let UpdateCheckOutcome::Available(avail_403) =
        check_for_update_with(&cfg_403, HttpPolicy::LoopbackTest, None).unwrap()
    else {
        panic!("expected Available after 403 HEAD fallback");
    };
    assert_eq!(avail_403.etag.as_deref(), Some("\"etag-403\""));

    let cfg_real_403 = AppImageConfig {
        update_url: format!("{base}/real-403/App.AppImage"),
        ..AppImageConfig::default()
    };
    assert!(matches!(
        check_for_update_with(&cfg_real_403, HttpPolicy::LoopbackTest, None),
        Err(UpdateError::HttpStatus(403))
    ));
    handle.join().unwrap();
}

#[test]
fn direct_url_unchanged_sha256_skips_swap_and_trash() {
    let host_machine = host_elf_machine().expect("supported test arch");
    let data_home = meridian_dirs::data_home();
    fs::create_dir_all(&data_home).unwrap();
    let dir = tempfile::tempdir_in(&data_home).unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(&paths.applications_dir).unwrap();
    fs::create_dir_all(&paths.desktop_dir).unwrap();

    let installed = paths.applications_dir.join("SameBytes.AppImage");
    let bytes = build_type2_elf_with_sections(host_machine, None);
    fs::write(&installed, &bytes).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o755)).unwrap();
    let inode_before = fs::metadata(&installed).unwrap().ino();

    let payload = bytes;
    let (base, handle) = spawn_mock_http(
        move |_| {
            HashMap::from([(
                ("GET".to_owned(), "/direct/SameBytes.AppImage".to_owned()),
                MockResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: payload,
                },
            )])
        },
        1,
    );

    let trashed_before: Vec<_> = crate::trash::list().into_iter().map(|e| e.path).collect();
    let avail = AvailableUpdate {
        version: "latest".to_owned(),
        download_url: format!("{base}/direct/SameBytes.AppImage"),
        asset_name: "SameBytes.AppImage".to_owned(),
        expected_sha256: None,
        etag: None,
        last_modified: None,
    };
    let outcome =
        apply_update_with(&installed, &avail, None, &paths, HttpPolicy::LoopbackTest).unwrap();
    handle.join().unwrap();
    assert_eq!(outcome, UpdateApplyOutcome::Unchanged);

    let mut trashed_after = Vec::new();
    for entry in crate::trash::list() {
        if !trashed_before.contains(&entry.path)
            && entry.trash_original.as_deref() == Some(installed.as_path())
        {
            trashed_after.push(entry.path.clone());
            remove_trashed_file(&entry.path);
        }
    }
    assert!(
        trashed_after.is_empty(),
        "unchanged direct-URL binary must not move the installed AppImage to Trash"
    );
    assert_eq!(
        fs::metadata(&installed).unwrap().ino(),
        inode_before,
        "unchanged direct-URL binary must not replace the installed AppImage"
    );
}

#[test]
fn predictable_temp_filenames_do_not_block_download_or_cross_fs_install() {
    let dir = tempfile::tempdir().unwrap();
    let apps = dir.path().join("Applications");
    fs::create_dir_all(&apps).unwrap();
    let pid = std::process::id();

    let predictable_update = apps.join(format!(".spiral-update-{pid}-0.tmp"));
    fs::write(&predictable_update, b"squatter").unwrap();

    let (base, handle) = spawn_mock_http(
        |_| {
            HashMap::from([(
                ("GET".to_owned(), "/dl/App.AppImage".to_owned()),
                MockResponse {
                    status: 200,
                    headers: Vec::new(),
                    body: b"downloaded-payload".to_vec(),
                },
            )])
        },
        1,
    );
    let agent = build_agent(HttpPolicy::LoopbackTest);
    let url = Url::parse(&format!("{base}/dl/App.AppImage")).unwrap();
    let downloaded = download_to_sibling_temp(&agent, &url, &apps, HttpPolicy::LoopbackTest);
    handle.join().unwrap();
    let (temp_file, _) =
        downloaded.expect("download must not fail when predictable temp file exists");
    let temp_path = temp_file.path().to_path_buf();
    drop(temp_file);
    assert!(
        !temp_path.exists(),
        "dropping NamedTempFile must unlink the temporary download"
    );

    let src = dir.path().join("CrossFs.AppImage");
    fs::write(&src, b"cross-fs-appimage").unwrap();
    let predictable_install = apps.join(format!(".spiral-install-{pid}-0.tmp"));
    fs::write(&predictable_install, b"squatter").unwrap();

    let dest = copy_then_remove_across_fs(&src, &apps, &apps.join("CrossFs.AppImage"))
        .expect("cross-fs install must not fail when predictable temp file exists");
    assert_eq!(fs::read(&dest).unwrap(), b"cross-fs-appimage");
}
