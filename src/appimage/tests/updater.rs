use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::sync::Arc;
use std::thread;

use meridian_desktop::DesktopEntry;
use meridian_desktop::exec::{Fields, commands, words};
use sha2::{Digest, Sha256};
use url::Url;

use super::super::config::{
    AppImageConfig, AppImageConfigStore, ConfigStoreError, ConfigValidationError, load_store,
    parse_env_vars, parse_launch_args, save_app_config, save_store_unlocked, validate_update_url,
};
use super::super::elf::{
    EM_386, EM_ARM, EmbeddedUpdateInfo, host_elf_machine, matches_host_arch, parse_upd_info,
    read_type2_elf_info, read_upd_info,
};
use super::super::extract::ExtractedMetadata;
use super::super::forge::{HttpPolicy, UpdateSource, resolve_redirect_target};
use super::super::integrate::{sync_all_with, uninstall_appimage};
use super::super::scheduler::{CHECK_INTERVAL_SECS, due_auto_updates, nm_allows_background_update};
use super::super::update::{
    AvailableUpdate, UpdateCheckOutcome, UpdateError, apply_update_with, check_for_update_with,
    parse_sha256_for_asset,
};
use super::{remove_trashed_file, test_paths};
use crate::appimage::appimage_id;

/// Build a valid Type 2 ELF64 binary with an optional `.upd_info` section and chosen `e_machine`.
pub(super) fn build_type2_elf_with_sections(machine: u16, upd_info: Option<&[u8]>) -> Vec<u8> {
    let shstrtab = b"\0.shstrtab\0.upd_info\0";
    let shstr_off: u64 = 64;
    let upd_bytes = upd_info.unwrap_or(&[]);
    let upd_off = shstr_off + shstrtab.len() as u64;
    let shoff = (upd_off + upd_bytes.len() as u64).next_multiple_of(8);
    let shnum: u16 = if upd_info.is_some() { 3 } else { 2 };
    let total_len = (shoff + u64::from(shnum) * 64) as usize;

    let mut buf = vec![0u8; total_len];
    buf[..6].copy_from_slice(b"\x7fELF\x02\x01");
    buf[8..11].copy_from_slice(b"AI\x02");
    buf[0x12..0x14].copy_from_slice(&machine.to_le_bytes());
    buf[0x28..0x30].copy_from_slice(&shoff.to_le_bytes());
    buf[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
    buf[0x3c..0x3e].copy_from_slice(&shnum.to_le_bytes());
    buf[0x3e..0x40].copy_from_slice(&1u16.to_le_bytes());

    let s0 = shstr_off as usize;
    buf[s0..s0 + shstrtab.len()].copy_from_slice(shstrtab);
    let u0 = upd_off as usize;
    buf[u0..u0 + upd_bytes.len()].copy_from_slice(upd_bytes);

    let write_shdr = |out: &mut [u8], idx: usize, name_off: u32, off: u64, size: u64| {
        let base = shoff as usize + idx * 64;
        out[base..base + 4].copy_from_slice(&name_off.to_le_bytes());
        out[base + 0x18..base + 0x20].copy_from_slice(&off.to_le_bytes());
        out[base + 0x20..base + 0x28].copy_from_slice(&size.to_le_bytes());
    };
    write_shdr(&mut buf, 1, 1, shstr_off, shstrtab.len() as u64);
    if upd_info.is_some() {
        write_shdr(&mut buf, 2, 11, upd_off, upd_bytes.len() as u64);
    }
    buf
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[derive(Clone)]
pub(super) struct MockResponse {
    pub(super) status: u16,
    pub(super) headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

pub(super) fn spawn_mock_http(
    build_routes: impl FnOnce(&str) -> HashMap<(String, String), MockResponse>,
    expected_requests: usize,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let routes = Arc::new(build_routes(&base));
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = vec![0u8; 8192];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let text = String::from_utf8_lossy(&req_buf[..n]);
            let mut lines = text.lines();
            let first = lines.next().unwrap_or("");
            let mut parts = first.split_whitespace();
            let method = parts.next().unwrap_or("").to_owned();
            let path = parts.next().unwrap_or("").to_owned();
            let if_none_match = lines
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("if-none-match")
                        .then(|| v.trim().to_owned())
                })
                .unwrap_or_default();

            let resp = routes
                .get(&(method.clone(), path.clone()))
                .cloned()
                .unwrap_or_else(|| MockResponse {
                    status: 404,
                    headers: Vec::new(),
                    body: b"not found".to_vec(),
                });

            let matched_etag = !if_none_match.is_empty()
                && resp
                    .headers
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case("etag") && v == &if_none_match);
            if matched_etag {
                let _ = stream.write_all(
                    b"HTTP/1.1 304 Not Modified\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let reason = match resp.status {
                200 => "OK",
                304 => "Not Modified",
                _ => "Error",
            };
            let mut head = format!(
                "HTTP/1.1 {} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                resp.status,
                resp.body.len()
            );
            for (k, v) in &resp.headers {
                use std::fmt::Write as _;
                let _ = write!(head, "{k}: {v}\r\n");
            }
            head.push_str("\r\n");
            let _ = stream.write_all(head.as_bytes());
            if method != "HEAD" {
                let _ = stream.write_all(&resp.body);
            }
        }
    });
    (base, handle)
}

#[test]
fn elf_upd_info_and_machine_parsing() {
    let host_machine = host_elf_machine().expect("supported test arch");
    let dir = tempfile::tempdir().unwrap();

    let gh_elf = dir.path().join("GitHubApp.AppImage");
    let raw_gh = b"gh-releases-zsync|hexmoss-dev|demo|latest|Demo-*x86_64*.AppImage.zsync\0\0";
    fs::write(
        &gh_elf,
        build_type2_elf_with_sections(host_machine, Some(raw_gh)),
    )
    .unwrap();
    let info = read_type2_elf_info(&gh_elf).unwrap();
    assert_eq!(info.machine, host_machine);
    assert!(matches_host_arch(info.machine));
    assert_eq!(
        read_upd_info(&gh_elf),
        Some(EmbeddedUpdateInfo {
            update_url: "https://github.com/hexmoss-dev/demo".to_owned(),
            asset_pattern: Some("Demo-*x86_64*.AppImage".to_owned()),
        })
    );

    let zsync_elf = dir.path().join("DirectApp.AppImage");
    let raw_zsync = b"zsync|https://downloads.example.org/releases/App.AppImage.zsync\0";
    fs::write(
        &zsync_elf,
        build_type2_elf_with_sections(host_machine, Some(raw_zsync)),
    )
    .unwrap();
    assert_eq!(
        read_upd_info(&zsync_elf),
        Some(EmbeddedUpdateInfo {
            update_url: "https://downloads.example.org/releases/App.AppImage".to_owned(),
            asset_pattern: None,
        })
    );

    assert_eq!(
        parse_upd_info("zsync|http://insecure.example.org/App.AppImage.zsync"),
        None
    );
    assert_eq!(
        parse_upd_info("gh-releases-zsync|..|evil|latest|*.AppImage"),
        None
    );

    let foreign_machine = if host_machine == EM_ARM {
        EM_386
    } else {
        EM_ARM
    };
    assert!(!matches_host_arch(foreign_machine));
}

#[test]
fn config_validation_rejects_bad_inputs_and_oversized_file() {
    assert_eq!(
        validate_update_url("http://github.com/owner/repo"),
        Err(ConfigValidationError::NonHttpsUrl)
    );
    assert_eq!(
        validate_update_url("not a url"),
        Err(ConfigValidationError::InvalidUrl)
    );
    assert!(validate_update_url("https://github.com/owner/repo").is_ok());

    assert_eq!(
        parse_launch_args("--unclosed \"quote"),
        Err(ConfigValidationError::InvalidLaunchArgs)
    );
    assert_eq!(
        parse_env_vars("1BAD=value"),
        Err(ConfigValidationError::InvalidEnvVars)
    );
    assert_eq!(
        parse_env_vars("MISSING_EQUALS"),
        Err(ConfigValidationError::InvalidEnvVars)
    );

    let dir = tempfile::tempdir().unwrap();
    let oversized = dir.path().join("huge.toml");
    fs::write(&oversized, vec![b'#'; 1024 * 1024 + 64]).unwrap();
    assert!(matches!(
        load_store(&oversized),
        Err(ConfigStoreError::TooLarge(_))
    ));
}

#[test]
fn config_persistence_exec_round_trip_and_uninstall_cleanup() {
    let data_home = meridian_dirs::data_home();
    fs::create_dir_all(&data_home).unwrap();
    let dir = tempfile::tempdir_in(&data_home).unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(&paths.applications_dir).unwrap();
    fs::create_dir_all(&paths.desktop_dir).unwrap();

    let app = paths.applications_dir.join("Editor.AppImage");
    let host_machine = host_elf_machine().expect("supported test arch");
    fs::write(&app, build_type2_elf_with_sections(host_machine, None)).unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();

    let cfg = AppImageConfig {
        update_url: "https://github.com/hexmoss-dev/editor".to_owned(),
        asset_pattern: String::new(),
        auto_update: true,
        launch_args: r#"--flag "two words" --pct 50%"#.to_owned(),
        env_vars: r#"FOO=bar GREETING="hello world""#.to_owned(),
        current_version: "v1.0.0".to_owned(),
        ..AppImageConfig::default()
    };
    cfg.validate().unwrap();
    save_app_config(&paths, "Editor.AppImage", cfg.clone()).unwrap();

    let mode = fs::metadata(&paths.config_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "appimages.toml must be written with 0600 mode");
    assert_eq!(
        load_store(&paths.config_path)
            .unwrap()
            .apps
            .get("Editor.AppImage"),
        Some(&cfg)
    );

    let id = appimage_id(app.file_name().unwrap());
    let desktop_file = paths.desktop_file(&id);
    let entry = DesktopEntry::load("spiral-appimage-editor.desktop", &desktop_file).unwrap();
    let parsed = words(&entry.exec().unwrap()).unwrap();
    let cmds = commands(
        &parsed,
        &[],
        Fields {
            icon: None,
            name: "Editor",
            location: &desktop_file,
        },
    );
    let app_str = app.to_string_lossy();
    let expected = vec![
        "env",
        "FOO=bar",
        "GREETING=hello world",
        app_str.as_ref(),
        "--flag",
        "two words",
        "--pct",
        "50%",
    ];
    assert_eq!(cmds, vec![expected]);

    if crate::launch::find_program_in_path("desktop-file-validate").is_some() {
        let status = Command::new("desktop-file-validate")
            .arg(&desktop_file)
            .status()
            .unwrap();
        assert!(status.success());
    }

    let mut updated_cfg = cfg;
    updated_cfg.launch_args = "--next".to_owned();
    save_store_unlocked(
        &paths.config_path,
        &AppImageConfigStore {
            apps: [("Editor.AppImage".to_owned(), updated_cfg)].into(),
        },
    )
    .unwrap();
    let report = sync_all_with(&paths, |_| ExtractedMetadata::default()).unwrap();
    assert_eq!(report.integrated, 1);
    let updated_text = fs::read_to_string(&desktop_file).unwrap();
    assert!(updated_text.contains("--next"));

    let trashed = uninstall_appimage(&app, &paths).unwrap();
    let store = load_store(&paths.config_path).unwrap();
    assert!(!store.apps.contains_key("Editor.AppImage"));
    remove_trashed_file(&trashed);
}

#[test]
fn update_source_classification_and_https_redirect_enforcement() {
    assert_eq!(
        UpdateSource::parse(
            "https://github.com/owner/repo/releases",
            HttpPolicy::HttpsOnly
        )
        .unwrap(),
        UpdateSource::GitHub {
            owner: "owner".to_owned(),
            repo: "repo".to_owned(),
        }
    );
    assert_eq!(
        UpdateSource::parse(
            "https://gitlab.com/group/sub/app/-/releases",
            HttpPolicy::HttpsOnly
        )
        .unwrap(),
        UpdateSource::GitLab {
            host: "gitlab.com".to_owned(),
            project_path: "group/sub/app".to_owned(),
        }
    );
    assert_eq!(
        UpdateSource::parse("https://codeberg.org/owner/tool", HttpPolicy::HttpsOnly).unwrap(),
        UpdateSource::Codeberg {
            owner: "owner".to_owned(),
            repo: "tool".to_owned(),
        }
    );
    assert!(matches!(
        UpdateSource::parse(
            "https://github.com/owner/repo/releases/download/v1/App.AppImage",
            HttpPolicy::HttpsOnly
        )
        .unwrap(),
        UpdateSource::DirectUrl { .. }
    ));
    assert!(matches!(
        UpdateSource::parse("http://github.com/owner/repo", HttpPolicy::HttpsOnly),
        Err(UpdateError::NonHttpsUrl)
    ));

    let current = Url::parse("https://example.org/latest.AppImage").unwrap();
    assert!(matches!(
        resolve_redirect_target(
            &current,
            "http://evil.example/app.AppImage",
            HttpPolicy::HttpsOnly
        ),
        Err(UpdateError::NonHttpsUrl)
    ));
    assert!(
        resolve_redirect_target(
            &current,
            "https://cdn.example/app.AppImage",
            HttpPolicy::HttpsOnly
        )
        .is_ok()
    );
}

fn spawn_github_release_mock(
    asset_name: String,
    new_sha: String,
    new_bytes: Vec<u8>,
) -> (String, thread::JoinHandle<()>) {
    spawn_mock_http(
        move |base_url| {
            let release_json = format!(
                r#"{{"tag_name":"v2.0.0","assets":[{{"name":"{asset_name}","browser_download_url":"{base_url}/download/{asset_name}","digest":"sha256:{new_sha}"}}]}}"#
            );
            HashMap::from([
                (
                    (
                        "GET".to_owned(),
                        "/repos/hexmoss-dev/demo/releases/latest".to_owned(),
                    ),
                    MockResponse {
                        status: 200,
                        headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
                        body: release_json.into_bytes(),
                    },
                ),
                (
                    ("GET".to_owned(), format!("/download/{asset_name}")),
                    MockResponse {
                        status: 200,
                        headers: vec![(
                            "Content-Type".to_owned(),
                            "application/octet-stream".to_owned(),
                        )],
                        body: new_bytes,
                    },
                ),
            ])
        },
        3,
    )
}

#[test]
fn github_release_check_and_verified_swap_moves_old_to_trash() {
    let host_machine = host_elf_machine().expect("supported test arch");
    let data_home = meridian_dirs::data_home();
    fs::create_dir_all(&data_home).unwrap();
    let dir = tempfile::tempdir_in(&data_home).unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(&paths.applications_dir).unwrap();
    fs::create_dir_all(&paths.desktop_dir).unwrap();

    let installed = paths.applications_dir.join("Demo.AppImage");
    let old_bytes = build_type2_elf_with_sections(host_machine, None);
    fs::write(&installed, &old_bytes).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o755)).unwrap();

    let mut new_bytes = build_type2_elf_with_sections(host_machine, None);
    new_bytes.extend_from_slice(b"VERSION2_PAYLOAD");
    let new_sha = sha256_hex(&new_bytes);
    let arch_suffix = super::super::update::host_arch_tokens()[0];
    let asset_name = format!("Demo-2.0.0-{arch_suffix}.AppImage");
    let (base, handle) = spawn_github_release_mock(asset_name, new_sha.clone(), new_bytes.clone());

    let mut cfg = AppImageConfig {
        update_url: "https://github.com/hexmoss-dev/demo".to_owned(),
        current_version: "v1.0.0".to_owned(),
        ..AppImageConfig::default()
    };
    let UpdateCheckOutcome::Available(avail) =
        check_for_update_with(&cfg, HttpPolicy::LoopbackTest, Some(&base)).unwrap()
    else {
        panic!("expected available update");
    };
    assert_eq!(avail.version, "v2.0.0");
    assert_eq!(avail.expected_sha256.as_deref(), Some(new_sha.as_str()));

    let trashed_before: Vec<_> = crate::trash::list().into_iter().map(|e| e.path).collect();
    apply_update_with(
        &installed,
        &avail,
        Some(&cfg),
        &paths,
        HttpPolicy::LoopbackTest,
    )
    .unwrap();

    assert_eq!(fs::read(&installed).unwrap(), new_bytes);
    assert_ne!(
        fs::metadata(&installed).unwrap().permissions().mode() & 0o111,
        0
    );
    assert!(
        paths
            .desktop_file(&appimage_id(installed.file_name().unwrap()))
            .is_file()
    );
    assert_eq!(
        load_store(&paths.config_path)
            .unwrap()
            .apps
            .get("Demo.AppImage")
            .map(|c| c.current_version.as_str()),
        Some("v2.0.0")
    );

    let mut found_trashed = false;
    for entry in crate::trash::list() {
        if !trashed_before.contains(&entry.path)
            && entry.trash_original.as_deref() == Some(installed.as_path())
        {
            assert_eq!(fs::read(&entry.path).unwrap(), old_bytes);
            remove_trashed_file(&entry.path);
            found_trashed = true;
        }
    }
    assert!(found_trashed, "previous version must be moved to Trash");

    cfg.current_version = "v2.0.0".to_owned();
    let second = check_for_update_with(&cfg, HttpPolicy::LoopbackTest, Some(&base)).unwrap();
    assert_eq!(
        second,
        UpdateCheckOutcome::UpToDate {
            current_version: "v2.0.0".to_owned()
        }
    );
    handle.join().unwrap();
}

#[test]
fn direct_https_url_etag_conditional_check() {
    let (base, handle) = spawn_mock_http(
        |_| {
            HashMap::from([(
                ("HEAD".to_owned(), "/direct/Tool.AppImage".to_owned()),
                MockResponse {
                    status: 200,
                    headers: vec![("ETag".to_owned(), "\"etag-v9\"".to_owned())],
                    body: Vec::new(),
                },
            )])
        },
        2,
    );
    let direct_cfg = AppImageConfig {
        update_url: format!("{base}/direct/Tool.AppImage"),
        ..AppImageConfig::default()
    };
    let UpdateCheckOutcome::Available(avail) =
        check_for_update_with(&direct_cfg, HttpPolicy::LoopbackTest, None).unwrap()
    else {
        panic!("expected direct update available");
    };
    assert_eq!(avail.etag.as_deref(), Some("\"etag-v9\""));

    let direct_up_to_date = AppImageConfig {
        update_url: format!("{base}/direct/Tool.AppImage"),
        etag: "\"etag-v9\"".to_owned(),
        current_version: "\"etag-v9\"".to_owned(),
        ..AppImageConfig::default()
    };
    let second = check_for_update_with(&direct_up_to_date, HttpPolicy::LoopbackTest, None).unwrap();
    assert!(matches!(second, UpdateCheckOutcome::UpToDate { .. }));
    handle.join().unwrap();
}

#[test]
fn gitlab_and_codeberg_releases_with_companion_checksums() {
    let arch_suffix = super::super::update::host_arch_tokens()[0];
    let gitlab_asset = format!("Note-{arch_suffix}.AppImage");
    let expected_hash = "a".repeat(64);
    assert_eq!(
        parse_sha256_for_asset(
            &format!("{expected_hash}  *{gitlab_asset}\n"),
            &gitlab_asset
        ),
        Some(expected_hash.clone())
    );

    let asset_for_server = gitlab_asset.clone();
    let hash_for_server = expected_hash.clone();
    let (base, handle) = spawn_mock_http(
        move |base_url| {
            let gitlab_json = format!(
                r#"{{"tag_name":"v3.1","assets":{{"links":[{{"name":"{asset_for_server}","direct_asset_url":"{base_url}/gl/{asset_for_server}","url":"{base_url}/gl/{asset_for_server}"}},{{"name":"SHA256SUMS","direct_asset_url":"{base_url}/gl/SHA256SUMS","url":"{base_url}/gl/SHA256SUMS"}}]}}}}"#
            );
            let codeberg_json = format!(
                r#"{{"tag_name":"v4.0","assets":[{{"name":"App-x11-{arch_suffix}.AppImage","browser_download_url":"{base_url}/cb/x11.AppImage"}},{{"name":"App-wayland-{arch_suffix}.AppImage","browser_download_url":"{base_url}/cb/wayland.AppImage"}}]}}"#
            );
            HashMap::from([
                (
                    (
                        "GET".to_owned(),
                        "/api/v4/projects/group%2Fapp/releases/permalink/latest".to_owned(),
                    ),
                    MockResponse {
                        status: 200,
                        headers: Vec::new(),
                        body: gitlab_json.into_bytes(),
                    },
                ),
                (
                    ("GET".to_owned(), "/gl/SHA256SUMS".to_owned()),
                    MockResponse {
                        status: 200,
                        headers: Vec::new(),
                        body: format!("{hash_for_server}  {asset_for_server}\n").into_bytes(),
                    },
                ),
                (
                    (
                        "GET".to_owned(),
                        "/api/v1/repos/owner/tool/releases/latest".to_owned(),
                    ),
                    MockResponse {
                        status: 200,
                        headers: Vec::new(),
                        body: codeberg_json.into_bytes(),
                    },
                ),
            ])
        },
        3,
    );

    let codeberg_cfg = AppImageConfig {
        update_url: "https://codeberg.org/owner/tool".to_owned(),
        asset_pattern: "*-wayland-*.AppImage".to_owned(),
        ..AppImageConfig::default()
    };
    let UpdateCheckOutcome::Available(cb_avail) =
        check_for_update_with(&codeberg_cfg, HttpPolicy::LoopbackTest, Some(&base)).unwrap()
    else {
        panic!("expected codeberg update");
    };
    assert_eq!(cb_avail.version, "v4.0");
    assert!(cb_avail.asset_name.contains("wayland"));

    let gl_cfg = AppImageConfig {
        update_url: "https://gitlab.com/group/app/-/releases".to_owned(),
        ..AppImageConfig::default()
    };
    let UpdateCheckOutcome::Available(gl_avail) =
        check_for_update_with(&gl_cfg, HttpPolicy::LoopbackTest, Some(&base)).unwrap()
    else {
        panic!("expected gitlab update");
    };
    assert_eq!(gl_avail.version, "v3.1");
    assert_eq!(
        gl_avail.expected_sha256.as_deref(),
        Some(expected_hash.as_str())
    );
    handle.join().unwrap();
}

fn mock_available(url: String, expected_sha256: Option<String>) -> AvailableUpdate {
    AvailableUpdate {
        version: "v2".to_owned(),
        download_url: url,
        asset_name: "Keep.AppImage".to_owned(),
        expected_sha256,
        etag: None,
        last_modified: None,
    }
}

#[test]
fn updater_rejects_invalid_payloads_without_modifying_installed_appimage() {
    let host_machine = host_elf_machine().expect("supported test arch");
    let wrong_machine = if host_machine == EM_ARM {
        EM_386
    } else {
        EM_ARM
    };

    let dir = tempfile::tempdir().unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(&paths.applications_dir).unwrap();
    let installed = paths.applications_dir.join("Keep.AppImage");
    let original = build_type2_elf_with_sections(host_machine, None);
    fs::write(&installed, &original).unwrap();
    fs::set_permissions(&installed, fs::Permissions::from_mode(0o755)).unwrap();

    let (base, handle) = spawn_mock_http(
        move |_| {
            let ok = |body: Vec<u8>| MockResponse {
                status: 200,
                headers: Vec::new(),
                body,
            };
            HashMap::from([
                (
                    ("GET".to_owned(), "/plain.AppImage".to_owned()),
                    ok(b"not an elf at all".to_vec()),
                ),
                (
                    ("GET".to_owned(), "/wrong-arch.AppImage".to_owned()),
                    ok(build_type2_elf_with_sections(wrong_machine, None)),
                ),
                (
                    ("GET".to_owned(), "/bad-sha.AppImage".to_owned()),
                    ok(build_type2_elf_with_sections(host_machine, None)),
                ),
            ])
        },
        3,
    );

    let err_magic = apply_update_with(
        &installed,
        &mock_available(format!("{base}/plain.AppImage"), None),
        None,
        &paths,
        HttpPolicy::LoopbackTest,
    );
    assert!(matches!(err_magic, Err(UpdateError::InvalidAppImage)));

    let err_arch = apply_update_with(
        &installed,
        &mock_available(format!("{base}/wrong-arch.AppImage"), None),
        None,
        &paths,
        HttpPolicy::LoopbackTest,
    );
    assert!(matches!(err_arch, Err(UpdateError::WrongArchitecture)));

    let err_sha = apply_update_with(
        &installed,
        &mock_available(format!("{base}/bad-sha.AppImage"), Some("0".repeat(64))),
        None,
        &paths,
        HttpPolicy::LoopbackTest,
    );
    assert!(matches!(err_sha, Err(UpdateError::ChecksumMismatch)));
    handle.join().unwrap();

    assert_eq!(fs::read(&installed).unwrap(), original);
    let leftovers = fs::read_dir(&paths.applications_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name() != "Keep.AppImage")
        .count();
    assert_eq!(leftovers, 0, "failed downloads must delete temp files");
}

#[test]
fn scheduler_respects_metered_network_opt_in_and_24h_cadence() {
    assert!(!nm_allows_background_update(20, 4));
    assert!(!nm_allows_background_update(70, 1));
    assert!(!nm_allows_background_update(70, 3));
    assert!(nm_allows_background_update(70, 2));
    assert!(nm_allows_background_update(70, 4));

    let dir = tempfile::tempdir().unwrap();
    let paths = test_paths(dir.path());
    fs::create_dir_all(&paths.applications_dir).unwrap();
    for name in ["Due.AppImage", "Recent.AppImage", "Disabled.AppImage"] {
        fs::write(paths.applications_dir.join(name), b"stub").unwrap();
    }

    let now = 200_000i64;
    let store = AppImageConfigStore {
        apps: [
            (
                "Due.AppImage".to_owned(),
                AppImageConfig {
                    update_url: "https://github.com/owner/due".to_owned(),
                    auto_update: true,
                    last_checked: now - CHECK_INTERVAL_SECS - 1,
                    ..AppImageConfig::default()
                },
            ),
            (
                "Recent.AppImage".to_owned(),
                AppImageConfig {
                    update_url: "https://github.com/owner/recent".to_owned(),
                    auto_update: true,
                    last_checked: now - 3600,
                    ..AppImageConfig::default()
                },
            ),
            (
                "Disabled.AppImage".to_owned(),
                AppImageConfig {
                    update_url: "https://github.com/owner/off".to_owned(),
                    auto_update: false,
                    last_checked: 0,
                    ..AppImageConfig::default()
                },
            ),
            (
                "Missing.AppImage".to_owned(),
                AppImageConfig {
                    update_url: "https://github.com/owner/missing".to_owned(),
                    auto_update: true,
                    last_checked: 0,
                    ..AppImageConfig::default()
                },
            ),
        ]
        .into_iter()
        .collect(),
    };
    save_store_unlocked(&paths.config_path, &store).unwrap();

    let due = due_auto_updates(&paths, now);
    let names: Vec<&str> = due.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, vec!["Due.AppImage"]);
}
