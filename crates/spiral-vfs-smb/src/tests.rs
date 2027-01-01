use std::collections::VecDeque;
use std::fs;
use std::io;
use std::net::{TcpListener as StdTcpListener, TcpStream as StdTcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use smb2::pack::FileTime;
use smb2::rpc::srvsvc::{STYPE_DISKTREE, STYPE_IPC, STYPE_PRINTQ, STYPE_SPECIAL, ShareInfo};
use smb2::types::Command;
use smb2::types::status::NtStatus;
use smb2::{Error as SmbError, FileAttributes};
use spiral_vfs_common::{
    AuthScope, Credentials, ExportEntry, PromptReply, PromptRequest, RemoteUri,
};
use spiral_vfs_fuse::{OpenHandle, SetAttr, Timestamp, VfsBackend, VfsError};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::attr::{filetime_to_timestamp, timestamp_to_filetime, updated_readonly_attrs};
use crate::auth::{MAX_AUTH_ATTEMPTS, PromptSource, SecretCredentials, authenticate_with_prompts};
use crate::backend::SmbBackend;
use crate::catalog::PathCatalog;
use crate::error::{
    DialError, STATUS_FILE_DELETED, STATUS_INVALID_HANDLE, STATUS_IO_TIMEOUT,
    STATUS_MEDIA_WRITE_PROTECTED, STATUS_NAME_TOO_LONG, STATUS_QUOTA_EXCEEDED, is_auth_error,
    is_connection_error, map_dirty_write_error, map_negotiate_error, map_nt_status, map_smb_error,
};
use crate::io::{ReadAheadBuffer, WriteHealth, checked_read_chunk_len, checked_write_count};
use crate::path::{
    filter_export_shares, join_relative, normalize_case_key, parse_host_target, parse_mount_target,
    share_relative_path, split_domain_user,
};
use crate::session::{SessionManager, dial_and_list_exports, dial_connection, dial_share};

struct QueuePrompts {
    seen: Vec<PromptRequest>,
    replies: VecDeque<PromptReply>,
}

impl QueuePrompts {
    fn new(replies: impl IntoIterator<Item = PromptReply>) -> Self {
        Self {
            seen: Vec::new(),
            replies: replies.into_iter().collect(),
        }
    }
}

impl PromptSource for QueuePrompts {
    fn request_credentials(
        &mut self,
        request: PromptRequest,
    ) -> impl Future<Output = Result<PromptReply, spiral_vfs_fuse::WorkerError>> + Send {
        self.seen.push(request);
        std::future::ready(Ok(self.replies.pop_front().unwrap_or(PromptReply::Cancel)))
    }
}

#[test]
fn parses_mount_targets_including_hidden_admin_shares_and_subpaths() {
    let hidden = RemoteUri::parse("smb://files.local/C$").expect("uri");
    let target = parse_mount_target(&hidden).expect("hidden share accepted");
    assert_eq!(target.addr, "files.local:445");
    assert_eq!(target.server_name, "files.local");
    assert_eq!(target.share, "C$");
    assert_eq!(target.base_prefix, "");

    let nested = RemoteUri::parse("smb://[2001:db8::5]:1445/Media/Movies/2026").expect("uri");
    let nested_target = parse_mount_target(&nested).expect("nested share");
    assert_eq!(nested_target.addr, "[2001:db8::5]:1445");
    assert_eq!(nested_target.server_name, "2001:db8::5");
    assert_eq!(nested_target.share, "Media");
    assert_eq!(nested_target.base_prefix, "Movies/2026");

    let host_only = RemoteUri::parse("smb://files.local/").expect("host only");
    assert!(matches!(
        parse_mount_target(&host_only),
        Err(VfsError::InvalidInput(_))
    ));
    let host = parse_host_target(&host_only).expect("host target");
    assert_eq!(host.addr, "files.local:445");

    let wrong_scheme = RemoteUri::parse("sftp://files.local/share").expect("sftp uri");
    assert!(matches!(
        parse_mount_target(&wrong_scheme),
        Err(VfsError::InvalidInput(_))
    ));
}

#[test]
fn filters_hidden_dollar_and_non_disk_shares_from_export_listing() {
    let host = RemoteUri::parse("smb://NAS.local/").expect("host uri");
    let shares = vec![
        ShareInfo {
            name: "IPC$".to_owned(),
            share_type: STYPE_IPC | STYPE_SPECIAL,
            comment: "Remote IPC".to_owned(),
        },
        ShareInfo {
            name: "C$".to_owned(),
            share_type: STYPE_DISKTREE | STYPE_SPECIAL,
            comment: "Default share".to_owned(),
        },
        ShareInfo {
            name: "Secret$".to_owned(),
            share_type: STYPE_DISKTREE,
            comment: "Hidden disk share".to_owned(),
        },
        ShareInfo {
            name: "Printer".to_owned(),
            share_type: STYPE_PRINTQ,
            comment: "Spooler".to_owned(),
        },
        ShareInfo {
            name: "Shared Docs".to_owned(),
            share_type: STYPE_DISKTREE,
            comment: "Team files".to_owned(),
        },
        ShareInfo {
            name: "backups".to_owned(),
            share_type: STYPE_DISKTREE,
            comment: "Nightly".to_owned(),
        },
    ];
    let exports = filter_export_shares(&host, shares);
    assert_eq!(
        exports,
        vec![
            ExportEntry {
                name: "backups".to_owned(),
                uri: "smb://nas.local/backups".to_owned(),
                comment: "Nightly".to_owned(),
            },
            ExportEntry {
                name: "Shared Docs".to_owned(),
                uri: "smb://nas.local/Shared%20Docs".to_owned(),
                comment: "Team files".to_owned(),
            },
        ]
    );
}

#[test]
fn joins_relative_paths_and_rejects_traversal_and_backslashes() {
    assert_eq!(join_relative("", "Docs").expect("root child"), "Docs");
    assert_eq!(
        join_relative("Docs/2026", "Report.pdf").expect("nested child"),
        "Docs/2026/Report.pdf"
    );
    let share_path = share_relative_path("Team", "Docs/Report.pdf").expect("share path");
    assert_eq!(share_path, "Team/Docs/Report.pdf");
    assert_eq!(smb2::encode_path(&share_path), "Team\\Docs\\Report.pdf");

    for bad in ["", ".", "..", "a/b", "a\\b", "..\\secret", "bad\0name"] {
        assert!(
            matches!(join_relative("Docs", bad), Err(VfsError::InvalidInput(_))),
            "expected {bad:?} to be rejected"
        );
    }
    for bad_parent in ["/abs", "\\abs", "a/../b", "a\\b", "a//b", "."] {
        assert!(
            matches!(
                share_relative_path("base", bad_parent),
                Err(VfsError::InvalidInput(_))
            ),
            "expected parent {bad_parent:?} to be rejected"
        );
    }
}

#[test]
fn splits_domain_prefix_only_when_explicit_domain_is_empty() {
    assert_eq!(split_domain_user("alice", "CORP"), ("CORP", "alice"));
    assert_eq!(split_domain_user("CORP\\alice", ""), ("CORP", "alice"));
    assert_eq!(split_domain_user("alice", ""), ("", "alice"));
    assert_eq!(split_domain_user("\\alice", ""), ("", "\\alice"));
}

#[test]
fn catalog_preserves_server_casing_and_rewrites_renamed_subtrees() {
    let mut catalog = PathCatalog::new();
    let root = PathCatalog::root_id();
    let dir_id = catalog.register("Docs", Some(10), true).expect("dir");
    let file_id = catalog
        .register("Docs/Report.PDF", Some(20), true)
        .expect("file");

    let lookup_id = catalog
        .register("docs/report.pdf", Some(20), false)
        .expect("case-insensitive lookup");
    assert_eq!(lookup_id, file_id);
    assert_eq!(catalog.path_for(&file_id).expect("path"), "Docs/Report.PDF");

    // Distinct index numbers coexist without aliasing on case-sensitive shares.
    let sibling_id = catalog
        .register("Docs/report.pdf", Some(21), true)
        .expect("distinct sibling");
    assert_ne!(sibling_id, file_id);

    catalog.rename_path("Docs", "Archive");
    assert_eq!(catalog.path_for(&dir_id).expect("renamed dir"), "Archive");
    assert_eq!(
        catalog.path_for(&file_id).expect("descendant upper"),
        "Archive/Report.PDF"
    );
    assert_eq!(
        catalog.path_for(&sibling_id).expect("descendant lower"),
        "Archive/report.pdf"
    );
    assert_eq!(
        normalize_case_key("Archive/Report.PDF"),
        "archive/report.pdf"
    );

    catalog.remove_child(&root, "Archive").expect("remove dir");
    assert_eq!(catalog.path_for(&dir_id), Err(VfsError::Stale));

    let original = catalog
        .register("notes.txt", Some(100), true)
        .expect("original");
    let recreated = catalog.register_created("notes.txt").expect("recreated");
    assert_ne!(recreated, original);
    assert_eq!(catalog.path_for(&original), Err(VfsError::Stale));
    let observed = catalog
        .register("notes.txt", Some(101), true)
        .expect("new server index");
    assert_eq!(observed, recreated);
    assert_eq!(catalog.path_for(&recreated).expect("path"), "notes.txt");
}

#[test]
fn rejects_oversized_read_chunks_and_invalid_write_counts() {
    assert_eq!(checked_read_chunk_len(64, 64).expect("exact read"), 64);
    assert_eq!(checked_read_chunk_len(32, 64).expect("short read"), 32);
    assert!(matches!(
        checked_read_chunk_len(65, 64),
        Err(SmbError::InvalidData { .. })
    ));

    assert_eq!(checked_write_count(16, 32).expect("partial write"), 16);
    assert_eq!(checked_write_count(32, 32).expect("full write"), 32);
    assert!(matches!(
        checked_write_count(0, 32),
        Err(SmbError::InvalidData { .. })
    ));
    assert!(matches!(
        checked_write_count(33, 32),
        Err(SmbError::InvalidData { .. })
    ));
}

#[test]
fn maps_nt_status_and_transport_errors_to_expected_errnos() {
    let cases = [
        (NtStatus::OBJECT_NAME_NOT_FOUND, libc::ENOENT),
        (NtStatus::OBJECT_PATH_NOT_FOUND, libc::ENOENT),
        (NtStatus::BAD_NETWORK_NAME, libc::ENOENT),
        (NtStatus::ACCESS_DENIED, libc::EACCES),
        (NtStatus::LOGON_FAILURE, libc::EACCES),
        (NtStatus::OBJECT_NAME_COLLISION, libc::EEXIST),
        (NtStatus::NOT_A_DIRECTORY, libc::ENOTDIR),
        (NtStatus::FILE_IS_A_DIRECTORY, libc::EISDIR),
        (NtStatus::DIRECTORY_NOT_EMPTY, libc::ENOTEMPTY),
        (NtStatus::DISK_FULL, libc::ENOSPC),
        (STATUS_QUOTA_EXCEEDED, libc::ENOSPC),
        (STATUS_MEDIA_WRITE_PROTECTED, libc::EROFS),
        (NtStatus::NOT_SUPPORTED, libc::EOPNOTSUPP),
        (STATUS_IO_TIMEOUT, libc::ETIMEDOUT),
        (NtStatus::CANCELLED, libc::ECANCELED),
        (NtStatus::FILE_CLOSED, libc::ESTALE),
        (NtStatus::NETWORK_SESSION_EXPIRED, libc::ESTALE),
        (STATUS_INVALID_HANDLE, libc::ESTALE),
        (STATUS_FILE_DELETED, libc::ESTALE),
        (NtStatus::OBJECT_NAME_INVALID, libc::EINVAL),
        (STATUS_NAME_TOO_LONG, libc::EINVAL),
        (NtStatus::SHARING_VIOLATION, libc::EIO),
    ];
    for (status, errno) in cases {
        assert_eq!(map_nt_status(status).to_errno(), errno, "status={status}");
    }

    assert_eq!(
        map_smb_error(&SmbError::Timeout).to_errno(),
        libc::ETIMEDOUT
    );
    assert_eq!(map_smb_error(&SmbError::Disconnected).to_errno(), libc::EIO);
    assert_eq!(
        map_smb_error(&SmbError::SessionExpired).to_errno(),
        libc::ESTALE
    );
    assert_eq!(
        map_smb_error(&SmbError::GuestSessionRefused {
            username: "alice".to_owned(),
            anonymous: false,
        })
        .to_errno(),
        libc::EACCES
    );
    assert_eq!(
        map_smb_error(&SmbError::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            "deadline elapsed"
        )))
        .to_errno(),
        libc::ETIMEDOUT
    );

    let smb1_err = map_negotiate_error(&SmbError::invalid_data("short header"), true).into_vfs();
    assert!(smb1_err.to_string().contains("SMB1"), "{smb1_err}");
    assert!(is_auth_error(&SmbError::Protocol {
        status: NtStatus::ACCESS_DENIED,
        command: Command::SessionSetup,
    }));
    assert!(!is_auth_error(&SmbError::Protocol {
        status: NtStatus::ACCESS_DENIED,
        command: Command::Read,
    }));
    assert!(is_connection_error(&SmbError::Disconnected));
    assert!(!is_connection_error(&SmbError::Protocol {
        status: NtStatus::OBJECT_NAME_NOT_FOUND,
        command: Command::Create,
    }));
}

#[tokio::test]
async fn rejects_smb1_server_negotiate_reply_with_clear_error() {
    for payload_len in [35_usize, 68_usize] {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut header = [0_u8; 4];
            socket.read_exact(&mut header).await.expect("read header");
            let req_len = u32::from_be_bytes([0, header[1], header[2], header[3]]) as usize;
            let mut req = vec![0_u8; req_len];
            socket.read_exact(&mut req).await.expect("read body");

            let mut reply = vec![0_u8; 4 + payload_len];
            let len_bytes = u32::try_from(payload_len).expect("len").to_be_bytes();
            reply[1..4].copy_from_slice(&len_bytes[1..4]);
            reply[4..8].copy_from_slice(b"\xffSMB");
            reply[8] = 0x72;
            let _ = socket.write_all(&reply).await;
        });

        let creds = SecretCredentials::anonymous_null();
        let err = match dial_connection(
            &addr.to_string(),
            "127.0.0.1",
            addr.port(),
            &[],
            &creds,
            None,
        )
        .await
        {
            Ok(_) => panic!("SMB1 response must fail"),
            Err(err) => err.into_vfs(),
        };
        server.await.expect("server task");
        assert!(
            err.to_string().contains("SMB1"),
            "payload_len={payload_len}: {err}"
        );
    }
}

#[tokio::test]
async fn prompts_when_credentials_absent_and_bounds_auth_retries() {
    let uri = RemoteUri::parse("smb://alice@files.local/docs").expect("uri");
    let dial_count = Arc::new(AtomicUsize::new(0));
    let mut cancel_prompts = QueuePrompts::new([PromptReply::Cancel]);
    let counter = Arc::clone(&dial_count);
    let canceled = authenticate_with_prompts(&uri, None, &mut cancel_prompts, |_| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok::<(), DialError>(())
        }
    })
    .await;
    assert_eq!(canceled.expect_err("canceled"), VfsError::Canceled);
    assert_eq!(dial_count.load(Ordering::SeqCst), 0);
    assert_eq!(cancel_prompts.seen.len(), 1);
    assert!(matches!(
        &cancel_prompts.seen[0],
        PromptRequest::Credentials {
            allow_anonymous: true,
            show_domain: true,
            username,
            ..
        } if username == "alice"
    ));

    let mut retry_prompts = QueuePrompts::new([
        PromptReply::Credentials {
            username: "alice".to_owned(),
            domain: "WORK".to_owned(),
            password: "bad-2".to_owned(),
            anonymous: false,
            scope: AuthScope::Forget,
        },
        PromptReply::Credentials {
            username: "alice".to_owned(),
            domain: "WORK".to_owned(),
            password: "bad-3".to_owned(),
            anonymous: false,
            scope: AuthScope::Forget,
        },
    ]);
    let attempts = Arc::new(AtomicUsize::new(0));
    let initial = Some(Credentials {
        username: "alice".to_owned(),
        domain: "WORK".to_owned(),
        password: "bad-1".to_owned(),
        anonymous: false,
    });
    let attempt_ref = Arc::clone(&attempts);
    let outcome = authenticate_with_prompts(&uri, initial, &mut retry_prompts, |_| {
        let attempt_ref = Arc::clone(&attempt_ref);
        async move {
            attempt_ref.fetch_add(1, Ordering::SeqCst);
            Err::<(), DialError>(DialError::Auth("STATUS_LOGON_FAILURE".to_owned()))
        }
    })
    .await;
    assert_eq!(
        outcome.expect_err("auth exhausted"),
        VfsError::PermissionDenied
    );
    assert_eq!(attempts.load(Ordering::SeqCst), MAX_AUTH_ATTEMPTS);
    assert_eq!(retry_prompts.seen.len(), MAX_AUTH_ATTEMPTS - 1);

    let anon = SecretCredentials::from_ipc(Credentials {
        username: "leftover".to_owned(),
        domain: "CORP".to_owned(),
        password: "secret".to_owned(),
        anonymous: true,
    });
    assert_eq!(anon.wire_fields(), ("", "", ""));
    assert!(!format!("{anon:?}").contains("secret"));
}

#[test]
fn dirty_write_errors_and_read_ahead_invalidation() {
    assert_eq!(
        map_dirty_write_error(&SmbError::Disconnected, false).to_errno(),
        libc::EIO
    );
    assert_eq!(
        map_dirty_write_error(&SmbError::Disconnected, true),
        VfsError::Stale
    );
    assert_eq!(
        map_dirty_write_error(&SmbError::SessionExpired, false),
        VfsError::Stale
    );
    assert_eq!(
        map_dirty_write_error(
            &SmbError::HandleInvalidated {
                opened_on: 1,
                current: 2,
            },
            false
        ),
        VfsError::Stale
    );

    let mut buffer = ReadAheadBuffer::default();
    let first = buffer.record_fetch(0, Bytes::from_static(b"abcdefgh"), false, 4, 1);
    assert_eq!(first, Bytes::from_static(b"abcd"));
    assert_eq!(buffer.try_serve(4, 4, 1), Some(Bytes::from_static(b"efgh")));
    assert_eq!(buffer.try_serve(4, 4, 2), None);
    assert!(buffer.fetch_len(8, 4096, 1) > 4096);
    assert_eq!(buffer.fetch_len(8, 4096, 2), 4096);

    let mut clean = WriteHealth::new(1, false);
    assert!(!clean.needs_flush());
    assert_eq!(clean.ensure_usable(1), Ok(()));
    assert_eq!(
        clean.record_failure(&SmbError::Protocol {
            status: NtStatus::DISK_FULL,
            command: Command::Write,
        }),
        VfsError::NoSpace
    );
    assert!(!clean.invalidated);

    let mut dirty = WriteHealth::new(1, true);
    assert!(dirty.needs_flush());
    assert_eq!(dirty.ensure_usable(2), Err(VfsError::Stale));
    assert!(dirty.invalidated);
    assert_eq!(dirty.ensure_usable(1), Err(VfsError::Stale));

    let mut dropped = WriteHealth::new(1, true);
    assert_eq!(
        dropped.record_failure(&SmbError::Disconnected).to_errno(),
        libc::EIO
    );
    assert!(dropped.invalidated);
    assert!(dropped.needs_flush());
    assert_eq!(dropped.ensure_usable(1), Err(VfsError::Stale));
}

#[test]
fn converts_filetime_and_readonly_attributes() {
    let ts = Timestamp::new(1_704_067_200, 123_400);
    let ft = timestamp_to_filetime(ts).expect("valid filetime");
    assert_eq!(filetime_to_timestamp(ft), ts);
    assert_eq!(filetime_to_timestamp(FileTime::ZERO), Timestamp::default());
    assert!(matches!(
        timestamp_to_filetime(Timestamp::new(-20_000_000_000, 0)),
        Err(VfsError::InvalidInput(_))
    ));

    let base = FileAttributes::new(FileAttributes::HIDDEN | FileAttributes::ARCHIVE);
    let ro = updated_readonly_attrs(base, 0o444).expect("set readonly");
    assert!(ro.is_readonly());
    assert!(ro.is_hidden());
    assert_eq!(updated_readonly_attrs(ro, 0o400), None);
    let rw = updated_readonly_attrs(ro, 0o644).expect("clear readonly");
    assert!(!rw.is_readonly());
    assert!(rw.is_hidden());
}

struct TestSmbd {
    _root: TempDir,
    conf: PathBuf,
    port: u16,
    child: Child,
}

impl TestSmbd {
    fn start() -> Option<Self> {
        let binary = Path::new("/usr/sbin/smbd");
        if !binary.exists() {
            return None;
        }
        let root = tempfile::tempdir().expect("tempdir");
        for dir in [
            "public", "hidden", "lock", "state", "cache", "private", "ncalrpc", "bind",
        ] {
            fs::create_dir(root.path().join(dir)).expect("create smbd dir");
        }
        let probe = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = probe.local_addr().expect("local addr").port();
        drop(probe);
        let user = current_username();
        let base = root.path().display();
        let conf_text = format!(
            "[global]\n\
             workgroup = WORKGROUP\n\
             netbios name = TESTSMB\n\
             server min protocol = SMB2_02\n\
             interfaces = 127.0.0.1\n\
             bind interfaces only = yes\n\
             smb ports = {port}\n\
             map to guest = Bad User\n\
             guest account = {user}\n\
             security = user\n\
             load printers = no\n\
             disable spoolss = yes\n\
             lock directory = {base}/lock\n\
             state directory = {base}/state\n\
             cache directory = {base}/cache\n\
             private dir = {base}/private\n\
             pid directory = {base}\n\
             ncalrpc dir = {base}/ncalrpc\n\
             binddns dir = {base}/bind\n\
             log file = {base}/smbd.log\n\
             log level = 1\n\
             dbwrap_tdb_mutexes:* = no\n\
             store dos attributes = no\n\
             map readonly = no\n\
             case sensitive = no\n\
             preserve case = yes\n\
             short preserve case = yes\n\
             \n\
             [Public]\n\
             path = {base}/public\n\
             comment = Public folder\n\
             read only = no\n\
             writable = yes\n\
             guest ok = yes\n\
             guest only = yes\n\
             \n\
             [Hidden$]\n\
             path = {base}/hidden\n\
             comment = Hidden folder\n\
             read only = no\n\
             writable = yes\n\
             guest ok = yes\n\
             guest only = yes\n"
        );
        let conf = root.path().join("smb.conf");
        fs::write(&conf, conf_text).expect("write smb.conf");
        let child = Self::spawn(&conf, port);
        Some(Self {
            _root: root,
            conf,
            port,
            child,
        })
    }

    fn spawn(conf: &Path, port: u16) -> Child {
        let mut child = ProcessCommand::new("/usr/sbin/smbd")
            .args(["-F", "--no-process-group", "-s"])
            .arg(conf)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn smbd");
        let addr = format!("127.0.0.1:{port}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().expect("poll smbd") {
                panic!("smbd exited early with {status}");
            }
            if StdTcpStream::connect(&addr).is_ok() {
                return child;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        panic!("timed out waiting for smbd on {addr}");
    }

    fn restart(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = Self::spawn(&self.conf, self.port);
    }

    fn uri(&self, path: &str) -> RemoteUri {
        RemoteUri::parse(&format!("smb://127.0.0.1:{}/{path}", self.port)).expect("smb uri")
    }
}

impl Drop for TestSmbd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn current_username() -> String {
    let output = ProcessCommand::new("id")
        .arg("-un")
        .output()
        .expect("run id -un");
    assert!(output.status.success(), "id -un failed");
    String::from_utf8(output.stdout)
        .expect("utf8 username")
        .trim()
        .to_owned()
}

fn anonymous_credentials() -> Credentials {
    Credentials {
        username: String::new(),
        domain: String::new(),
        password: String::new(),
        anonymous: true,
    }
}

async fn read_all(backend: &SmbBackend, id: &spiral_vfs_fuse::RemoteId) -> Vec<u8> {
    let rh = backend.open_read(id).await.expect("open read");
    let mut out = Vec::new();
    let mut offset = 0_u64;
    loop {
        let chunk = backend.read(rh, offset, 131_072).await.expect("read chunk");
        if chunk.is_empty() {
            break;
        }
        offset += chunk.len() as u64;
        out.extend_from_slice(&chunk);
    }
    backend
        .release(OpenHandle::Read(rh))
        .await
        .expect("release read");
    out
}

async fn verify_exports_and_hidden_share(server: &TestSmbd) {
    let host_uri = server.uri("");
    let host = parse_host_target(&host_uri).expect("host target");
    let mut no_prompts = QueuePrompts::new([]);
    let (raw_shares, _) = authenticate_with_prompts(
        &host_uri,
        Some(anonymous_credentials()),
        &mut no_prompts,
        |creds| {
            let host_ref = &host;
            async move { dial_and_list_exports(host_ref, &creds).await }
        },
    )
    .await
    .expect("list exports");
    let exports = filter_export_shares(&host.host_uri, raw_shares);
    assert_eq!(exports.len(), 1, "exports={exports:?}");
    assert_eq!(exports[0].name, "Public");
    assert_eq!(exports[0].comment, "Public folder");
    assert_eq!(exports[0].uri, server.uri("Public").as_str());

    // Fallback IPs resolve unresolvable .local-style hostnames while keeping logical server_name.
    let fallback_uri = RemoteUri::parse(&format!("smb://nas-fallback.invalid:{}/", server.port))
        .expect("fallback uri");
    let mut fallback_host = parse_host_target(&fallback_uri).expect("fallback host");
    fallback_host.fallback_ips = vec![std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)];
    let (fallback_shares, _) = authenticate_with_prompts(
        &fallback_uri,
        Some(anonymous_credentials()),
        &mut no_prompts,
        |creds| {
            let host_ref = &fallback_host;
            async move { dial_and_list_exports(host_ref, &creds).await }
        },
    )
    .await
    .expect("list exports via fallback ip");
    let fallback_exports = filter_export_shares(&fallback_host.host_uri, fallback_shares);
    assert_eq!(fallback_exports.len(), 1, "exports={fallback_exports:?}");
    assert_eq!(fallback_exports[0].name, "Public");
    assert_eq!(
        fallback_exports[0].uri,
        format!("smb://nas-fallback.invalid:{}/Public", server.port)
    );

    // Explicitly entered $-suffixed share remains mountable.
    let hidden_uri = server.uri("Hidden$");
    let hidden_target = parse_mount_target(&hidden_uri).expect("hidden target");
    let _ = authenticate_with_prompts(
        &hidden_uri,
        Some(anonymous_credentials()),
        &mut no_prompts,
        |creds| {
            let target_ref = &hidden_target;
            async move { dial_share(target_ref, &creds).await }
        },
    )
    .await
    .expect("connect explicit hidden share");
}

async fn verify_copy_and_rename(
    backend: &SmbBackend,
    docs_id: &spiral_vfs_fuse::RemoteId,
    report_id: &spiral_vfs_fuse::RemoteId,
    payload: &[u8],
) {
    let rh = backend.open_read(report_id).await.expect("open read");
    let (copy_attr, copy_wh) = backend
        .create(
            docs_id,
            "Copy.txt",
            0o644,
            (libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC).cast_unsigned(),
        )
        .await
        .expect("create copy");
    let copied_ok = match backend
        .copy_file_range(rh, 0, copy_wh, 0, payload.len() as u64)
        .await
    {
        Ok(copied) => {
            assert_eq!(usize::try_from(copied).expect("fits usize"), payload.len());
            backend.flush(copy_wh).await.expect("flush copy");
            true
        }
        Err(VfsError::Unsupported) => {
            assert!(!backend.capabilities().can_copy_range);
            false
        }
        Err(err) => panic!("unexpected copy_file_range error: {err}"),
    };
    backend
        .release(OpenHandle::Read(rh))
        .await
        .expect("release src");
    backend
        .release(OpenHandle::Write(copy_wh))
        .await
        .expect("release copy");
    if copied_ok {
        assert_eq!(read_all(backend, &copy_attr.id).await, payload);
    }

    let target_mtime = Timestamp::new(1_704_067_200, 0);
    let updated = backend
        .setattr(
            &copy_attr.id,
            SetAttr {
                size: Some(128),
                mtime: Some(target_mtime),
                ..SetAttr::default()
            },
        )
        .await
        .expect("setattr truncate + mtime");
    assert_eq!(updated.size, 128);
    assert_eq!(updated.mtime.secs, target_mtime.secs);

    let (_, target_wh) = backend
        .create(
            docs_id,
            "Moved.txt",
            0o644,
            (libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC).cast_unsigned(),
        )
        .await
        .expect("create target");
    backend
        .release(OpenHandle::Write(target_wh))
        .await
        .expect("release target");
    assert_eq!(
        backend
            .rename(
                docs_id,
                "Copy.txt",
                docs_id,
                "Moved.txt",
                libc::RENAME_NOREPLACE,
            )
            .await,
        Err(VfsError::AlreadyExists)
    );
    backend
        .rename(docs_id, "Copy.txt", docs_id, "Moved.txt", 0)
        .await
        .expect("rename overwrite");
    assert_eq!(
        backend
            .lookup(docs_id, "Moved.txt")
            .await
            .expect("lookup moved")
            .size,
        128
    );
}

async fn verify_reconnect_semantics(
    server: &mut TestSmbd,
    backend: &SmbBackend,
    docs_id: &spiral_vfs_fuse::RemoteId,
    report_id: &spiral_vfs_fuse::RemoteId,
    expected_prefix: &[u8],
) {
    let (_, dirty_wh) = backend
        .create(
            docs_id,
            "Dirty.txt",
            0o644,
            (libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC).cast_unsigned(),
        )
        .await
        .expect("create dirty");
    backend
        .write(dirty_wh, 0, Bytes::from_static(b"pending"))
        .await
        .expect("write dirty");
    let reconnect_rh = backend
        .open_read(report_id)
        .await
        .expect("open reconnect read");
    server.restart();

    let recovered = backend
        .read(
            reconnect_rh,
            0,
            u32::try_from(expected_prefix.len()).expect("len"),
        )
        .await
        .expect("clean read handle reconnects");
    assert_eq!(&recovered[..], expected_prefix);
    let dirty_err = backend
        .flush(dirty_wh)
        .await
        .expect_err("dirty write handle must fail after reconnect");
    assert!(matches!(dirty_err, VfsError::Stale | VfsError::Io(_)));
    let rewrite_err = backend
        .write(dirty_wh, 7, Bytes::from_static(b"!"))
        .await
        .expect_err("invalidated write handle stays failed");
    assert_eq!(rewrite_err, VfsError::Stale);
    backend
        .release(OpenHandle::Read(reconnect_rh))
        .await
        .expect("release reconnect read");
    backend
        .release(OpenHandle::Write(dirty_wh))
        .await
        .expect("release dirty write");
}

#[tokio::test]
async fn live_smbd_exports_file_ops_copy_range_and_reconnect() {
    let Some(mut server) = TestSmbd::start() else {
        return;
    };
    verify_exports_and_hidden_share(&server).await;

    let public_uri = server.uri("Public");
    let target = parse_mount_target(&public_uri).expect("public target");
    let mut no_prompts = QueuePrompts::new([]);
    let (live, effective_creds) = authenticate_with_prompts(
        &public_uri,
        Some(anonymous_credentials()),
        &mut no_prompts,
        |creds| {
            let target_ref = &target;
            async move { dial_share(target_ref, &creds).await }
        },
    )
    .await
    .expect("connect public share");
    let backend = SmbBackend::new(SessionManager::new(target, effective_creds, live));
    let root = backend.root_id();
    assert!(backend.statfs().await.expect("statfs").bsize >= 512);

    let docs = backend.mkdir(&root, "Docs", 0o755).await.expect("mkdir");
    let payload: Vec<u8> = (0..600_000_usize)
        .map(|idx| u8::try_from(idx % 251).expect("fits in u8"))
        .collect();
    let (report, wh) = backend
        .create(
            &docs.id,
            "Report.txt",
            0o644,
            (libc::O_CREAT | libc::O_RDWR | libc::O_TRUNC).cast_unsigned(),
        )
        .await
        .expect("create report");
    let written = backend
        .write(wh, 0, Bytes::from(payload.clone()))
        .await
        .expect("write report");
    assert_eq!(written as usize, payload.len());
    backend.flush(wh).await.expect("flush report");
    backend.fsync(wh, false).await.expect("fsync report");
    backend
        .release(OpenHandle::Write(wh))
        .await
        .expect("release write");

    let listed = backend.readdir(&docs.id).await.expect("readdir docs");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "Report.txt");
    let folded = backend
        .lookup(&docs.id, "report.txt")
        .await
        .expect("case-insensitive lookup");
    assert_eq!(folded.id, report.id);
    assert_eq!(read_all(&backend, &report.id).await, payload);

    verify_copy_and_rename(&backend, &docs.id, &report.id, &payload).await;
    verify_reconnect_semantics(&mut server, &backend, &docs.id, &report.id, &payload[..64]).await;

    assert_eq!(
        backend.rmdir(&root, "Docs").await,
        Err(VfsError::DirectoryNotEmpty)
    );
    backend
        .unlink(&docs.id, "Dirty.txt")
        .await
        .expect("unlink dirty");
    backend
        .unlink(&docs.id, "Moved.txt")
        .await
        .expect("unlink moved");
    backend
        .unlink(&docs.id, "Report.txt")
        .await
        .expect("unlink report");
    backend.rmdir(&root, "Docs").await.expect("rmdir docs");
}
