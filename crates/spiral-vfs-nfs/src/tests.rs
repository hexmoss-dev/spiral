use std::io::ErrorKind;

use bytes::Bytes;
use nfs_rs::{
    NFSVersion, Nfs4ErrorCode, NfsError, OperationClass, OperationOutcome, OperationOutcomeError,
    RecoveryAction, RequestContext, WriteCommitted, WriteOutcome,
};
use nfs3_client::nfs3_types::mount::mountstat3;
use nfs3_client::nfs3_types::nfs3::{
    FSINFO3resok, NFS3_FHSIZE, nfs_fh3, nfsstat3, nfstime3, post_op_attr, stable_how, writeverf3,
};
use nfs3_client::nfs3_types::rpc::auth_stat;
use nfs3_client::{MountError, RpcError};
use spiral_vfs_common::RemoteUri;
use spiral_vfs_fuse::{OpenHandle, RemoteId, VfsError};

use crate::dialect::{NfsDialect, capabilities_for_dialect, next_dialect};
use crate::error::{
    format_insecure_port_error, map_connect_mount_error, map_connect_nfs_stat,
    map_connect_rpc_error, map_mount_stat, map_nfs_stat, map_nfs4_code, map_nfs4_connect_error,
    map_nfs4_error,
};
use crate::export::{build_export_entry, build_pseudoroot_export_entry, resolve_export_prefix};
use crate::handle::{
    HANDLE_TAG_V3, HANDLE_TAG_V4, HandleTable, NFS4_FHSIZE, decode_v4_handle, encode_tagged_handle,
    encode_v4_handle, fh_to_remote_id, remote_id_to_fh,
};
use crate::nfs4::connect::build_v4_mount_url;
use crate::nfs4_state::{INITIAL_MOUNT_GEN, Nfs4HandleTable};
use crate::types::TransferLimits;

fn sample_fh(bytes: &[u8]) -> nfs_fh3 {
    let tagged = encode_tagged_handle(HANDLE_TAG_V3, NFS3_FHSIZE, bytes)
        .expect("sample handle bytes are valid");
    remote_id_to_fh(&tagged).expect("tagged sample handle decodes")
}

#[test]
fn export_prefix_selects_longest_matching_boundary_and_splits_subpath() {
    let exports = ["/", "/data/", "/data/archive"];

    assert_eq!(
        resolve_export_prefix("/", &exports),
        ("/".to_owned(), Vec::new())
    );
    assert_eq!(
        resolve_export_prefix("/top/file/", &exports),
        ("/".to_owned(), vec!["top".to_owned(), "file".to_owned()])
    );
    assert_eq!(
        resolve_export_prefix("/data/", &exports),
        ("/data".to_owned(), Vec::new())
    );
    assert_eq!(
        resolve_export_prefix("/data/projects/spiral/", &exports),
        (
            "/data".to_owned(),
            vec!["projects".to_owned(), "spiral".to_owned()]
        )
    );
    assert_eq!(
        resolve_export_prefix("/data/archive/2026", &exports),
        ("/data/archive".to_owned(), vec!["2026".to_owned()])
    );
}

#[test]
fn export_prefix_does_not_match_sibling_directory_sharing_prefix() {
    assert_eq!(
        resolve_export_prefix("/database/tables", &["/", "/data"]),
        (
            "/".to_owned(),
            vec!["database".to_owned(), "tables".to_owned()]
        )
    );
    assert_eq!(
        resolve_export_prefix("/database/tables/", &["/data"]),
        ("/database/tables".to_owned(), Vec::new())
    );
    assert_eq!(
        resolve_export_prefix("//srv///media//", &[]),
        ("/srv/media".to_owned(), Vec::new())
    );
}

#[test]
fn export_entry_formats_canonical_uri_and_groups() {
    let base = RemoteUri::parse("nfs://nas.local:2049/").expect("valid nfs uri");
    let entry = build_export_entry(&base, b"/srv/media/", &[b"10.0.0.0/24", b"*.lan"])
        .expect("valid export entry");
    assert_eq!(entry.name, "/srv/media");
    assert_eq!(entry.uri, "nfs://nas.local/srv/media");
    assert_eq!(entry.comment, "10.0.0.0/24, *.lan");

    let ipv6_base = RemoteUri::parse("nfs://[::1]:12049/ignored").expect("valid ipv6 uri");
    let ipv6_entry = build_export_entry(&ipv6_base, b"/export", &[]).expect("valid export entry");
    assert_eq!(ipv6_entry.uri, "nfs://[::1]:12049/export");
    assert_eq!(ipv6_entry.comment, "");

    assert!(build_export_entry(&base, b"/bad\0path", &[]).is_none());
    assert!(build_export_entry(&base, b"/srv/../etc", &[]).is_none());
    assert!(build_export_entry(&base, b"/srv/./media", &[]).is_none());
    assert!(build_export_entry(&base, b"/..", &[]).is_none());
    assert!(build_export_entry(&base, b"/.", &[]).is_none());
    assert!(build_export_entry(&base, b"", &[]).is_none());
    assert!(build_export_entry(&base, &[0xff, 0xfe], &[]).is_none());
    assert_eq!(
        resolve_export_prefix("/srv/../etc/sub", &["/", "/srv/../etc"]),
        (
            "/".to_owned(),
            vec![
                "srv".to_owned(),
                "..".to_owned(),
                "etc".to_owned(),
                "sub".to_owned()
            ]
        )
    );
}

#[test]
fn mount_status_codes_map_to_expected_vfs_errors() {
    assert_eq!(
        map_mount_stat(mountstat3::MNT3ERR_NOENT),
        VfsError::NotFound
    );
    assert_eq!(
        map_mount_stat(mountstat3::MNT3ERR_ACCES),
        VfsError::PermissionDenied
    );
    assert_eq!(
        map_mount_stat(mountstat3::MNT3ERR_PERM),
        VfsError::PermissionDenied
    );
    assert_eq!(
        map_mount_stat(mountstat3::MNT3ERR_NOTDIR),
        VfsError::NotDirectory
    );
    assert_eq!(
        map_mount_stat(mountstat3::MNT3ERR_NOTSUPP),
        VfsError::Unsupported
    );
    assert!(matches!(
        map_mount_stat(mountstat3::MNT3ERR_INVAL),
        VfsError::InvalidInput(_)
    ));
    assert!(matches!(
        map_mount_stat(mountstat3::MNT3ERR_NAMETOOLONG),
        VfsError::Io(_)
    ));
    assert!(matches!(
        map_mount_stat(mountstat3::MNT3ERR_IO),
        VfsError::Io(_)
    ));
    assert!(matches!(
        map_mount_stat(mountstat3::MNT3ERR_SERVERFAULT),
        VfsError::Io(_)
    ));
}

#[test]
fn nfs_status_codes_map_to_expected_vfs_errors() {
    let exact_cases = [
        (nfsstat3::NFS3ERR_NOENT, VfsError::NotFound),
        (nfsstat3::NFS3ERR_ACCES, VfsError::PermissionDenied),
        (nfsstat3::NFS3ERR_PERM, VfsError::PermissionDenied),
        (nfsstat3::NFS3ERR_EXIST, VfsError::AlreadyExists),
        (nfsstat3::NFS3ERR_NOTDIR, VfsError::NotDirectory),
        (nfsstat3::NFS3ERR_ISDIR, VfsError::IsDirectory),
        (nfsstat3::NFS3ERR_NOTEMPTY, VfsError::DirectoryNotEmpty),
        (nfsstat3::NFS3ERR_NOSPC, VfsError::NoSpace),
        (nfsstat3::NFS3ERR_DQUOT, VfsError::NoSpace),
        (nfsstat3::NFS3ERR_ROFS, VfsError::ReadOnly),
        (nfsstat3::NFS3ERR_NOTSUPP, VfsError::Unsupported),
        (nfsstat3::NFS3ERR_STALE, VfsError::Stale),
        (nfsstat3::NFS3ERR_BADHANDLE, VfsError::Stale),
        (nfsstat3::NFS3ERR_NODEV, VfsError::NoDevice),
        (nfsstat3::NFS3ERR_JUKEBOX, VfsError::TimedOut),
    ];
    for (stat, expected) in exact_cases {
        assert_eq!(map_nfs_stat(stat), expected, "mismatch for {stat}");
    }
    assert!(matches!(
        map_nfs_stat(nfsstat3::NFS3ERR_INVAL),
        VfsError::InvalidInput(_)
    ));
    assert!(matches!(
        map_nfs_stat(nfsstat3::NFS3ERR_NAMETOOLONG),
        VfsError::Io(_)
    ));
    assert!(matches!(
        map_nfs_stat(nfsstat3::NFS3ERR_IO),
        VfsError::Io(_)
    ));
    assert!(matches!(
        map_nfs_stat(nfsstat3::NFS3ERR_SERVERFAULT),
        VfsError::Io(_)
    ));
}

#[test]
fn insecure_export_diagnostic_names_port_range_and_remediation() {
    let text = format_insecure_port_error("nas.local", "/srv/share", "MNT3ERR_ACCES");
    for needle in [
        "nas.local",
        "/srv/share",
        "MNT3ERR_ACCES",
        "1024",
        "insecure",
        "/etc/exports",
        "/etc/fstab",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in {text:?}");
    }

    let mount_err = map_connect_mount_error(
        &MountError::Denied(mountstat3::MNT3ERR_ACCES),
        "nas.local",
        "/srv/share",
    );
    assert!(matches!(mount_err, VfsError::Io(ref msg) if msg.contains("insecure")));

    let auth_err = map_connect_rpc_error(
        &RpcError::Auth(auth_stat::AUTH_TOOWEAK),
        "nas.local",
        "/srv/share",
    );
    assert!(
        matches!(auth_err, VfsError::Io(ref msg) if msg.contains("AUTH_TOOWEAK") && msg.contains("insecure"))
    );

    let nfs_err = map_connect_nfs_stat(nfsstat3::NFS3ERR_ACCES, "nas.local", "/srv/share");
    assert!(
        matches!(nfs_err, VfsError::Io(ref msg) if msg.contains("NFS3ERR_ACCES") && msg.contains("insecure"))
    );
}

#[test]
fn write_verifier_mismatch_flags_flush_error() {
    let v1 = writeverf3([1; 8]);
    let v2 = writeverf3([2; 8]);
    let mut table = HandleTable::default();

    let clean = table
        .insert_write(sample_fh(b"clean"), stable_how::UNSTABLE)
        .expect("insert clean handle");
    let mismatched_write = table
        .insert_write(sample_fh(b"write"), stable_how::UNSTABLE)
        .expect("insert handle");
    let mismatched_commit = table
        .insert_write(sample_fh(b"commit"), stable_how::UNSTABLE)
        .expect("insert handle");

    table
        .record_write(mismatched_write, stable_how::UNSTABLE, v1)
        .expect("initial unstable write accepted");
    table
        .record_write(mismatched_commit, stable_how::UNSTABLE, v1)
        .expect("initial unstable write accepted");
    table
        .record_write(clean, stable_how::FILE_SYNC, v1)
        .expect("sync write accepted");
    assert!(
        table
            .prepare_commit(clean, false)
            .expect("clean handle healthy")
            .is_none()
    );

    let err = table
        .record_write(mismatched_write, stable_how::UNSTABLE, v2)
        .expect_err("changed verifier must fail");
    assert!(matches!(err, VfsError::Io(_)));
    assert!(matches!(
        table.prepare_commit(mismatched_write, false),
        Err(VfsError::Io(_))
    ));
    assert!(matches!(
        table.prepare_commit(mismatched_commit, false),
        Err(VfsError::Io(_))
    ));
    assert!(
        table
            .prepare_commit(clean, false)
            .expect("sync handle remains unaffected")
            .is_none()
    );
    assert!(matches!(
        table.remove(OpenHandle::Write(mismatched_write)),
        Err(VfsError::Io(_))
    ));
}

#[test]
fn write_verifier_commit_round_trip_and_reboot_detection() {
    let v1 = writeverf3([7; 8]);
    let v2 = writeverf3([8; 8]);
    let mut table = HandleTable::default();
    let handle = table
        .insert_write(sample_fh(b"file"), stable_how::UNSTABLE)
        .expect("insert handle");

    table
        .record_write(handle, stable_how::UNSTABLE, v1)
        .expect("unstable write accepted");
    let pending = table
        .prepare_commit(handle, false)
        .expect("flush prepared")
        .expect("dirty handle requires commit");
    table
        .record_commit(handle, pending.generation, v1)
        .expect("matching commit clears dirty flag");
    assert!(
        table
            .prepare_commit(handle, false)
            .expect("flushed handle clean")
            .is_none()
    );

    table
        .record_write(handle, stable_how::UNSTABLE, v1)
        .expect("second unstable write accepted");
    let pending_reboot = table
        .prepare_commit(handle, false)
        .expect("flush prepared")
        .expect("dirty handle requires commit");
    assert!(matches!(
        table.record_commit(handle, pending_reboot.generation, v2),
        Err(VfsError::Io(_))
    ));
    assert!(matches!(
        table.prepare_commit(handle, false),
        Err(VfsError::Io(_))
    ));
}

#[test]
fn concurrent_unstable_write_keeps_handle_dirty_across_in_flight_commit() {
    let verf = writeverf3([3; 8]);
    let mut table = HandleTable::default();
    let handle = table
        .insert_write(sample_fh(b"racy"), stable_how::UNSTABLE)
        .expect("insert handle");

    table
        .record_write(handle, stable_how::UNSTABLE, verf)
        .expect("first unstable write accepted");
    let snapshot = table
        .prepare_commit(handle, false)
        .expect("prepare commit")
        .expect("dirty handle");
    table
        .record_write(handle, stable_how::UNSTABLE, verf)
        .expect("overlapping unstable write accepted");
    table
        .record_commit(handle, snapshot.generation, verf)
        .expect("first commit matches verifier");
    assert!(
        table
            .prepare_commit(handle, false)
            .expect("second commit check")
            .is_some()
    );
}

#[test]
fn file_sync_write_with_changed_verifier_flags_prior_unstable_handle() {
    let mut table = HandleTable::default();
    let handle = table
        .insert_write(sample_fh(b"mixed"), stable_how::UNSTABLE)
        .expect("insert handle");

    table
        .record_write(handle, stable_how::UNSTABLE, writeverf3([4; 8]))
        .expect("unstable write accepted");
    assert!(matches!(
        table.record_write(handle, stable_how::FILE_SYNC, writeverf3([5; 8])),
        Err(VfsError::Io(_))
    ));
    assert!(matches!(
        table.prepare_commit(handle, false),
        Err(VfsError::Io(_))
    ));
}

#[test]
fn remote_id_file_handle_round_trip_and_bounds() {
    for len in [1, 16, NFS3_FHSIZE] {
        let raw: Vec<u8> = (0..len)
            .map(|idx| u8::try_from(idx).expect("length <= 64 fits in u8"))
            .collect();
        let id =
            encode_tagged_handle(HANDLE_TAG_V3, NFS3_FHSIZE, &raw).expect("valid v3 handle length");
        assert_eq!(id.as_bytes()[0], HANDLE_TAG_V3);
        let fh = remote_id_to_fh(&id).expect("valid v3 handle");
        assert_eq!(fh.data.as_ref(), raw.as_slice());
        assert_eq!(fh_to_remote_id(&fh).expect("round-trip succeeds"), id);
        assert!(matches!(
            decode_v4_handle(&id),
            Err(VfsError::InvalidInput(_))
        ));
    }

    for len in [1, 64, 65, NFS4_FHSIZE] {
        let raw: Vec<u8> = (0..len)
            .map(|idx| u8::try_from(idx).expect("length <= 128 fits in u8"))
            .collect();
        let id = encode_v4_handle(&raw).expect("valid v4 handle length");
        assert_eq!(id.as_bytes()[0], HANDLE_TAG_V4);
        assert_eq!(
            decode_v4_handle(&id)
                .expect("v4 round-trip succeeds")
                .as_ref(),
            raw.as_slice()
        );
        assert!(matches!(
            remote_id_to_fh(&id),
            Err(VfsError::InvalidInput(_))
        ));
    }

    assert!(matches!(
        remote_id_to_fh(&RemoteId::from_bytes(Vec::new())),
        Err(VfsError::InvalidInput(_))
    ));
    assert!(matches!(
        remote_id_to_fh(&RemoteId::from_bytes(vec![HANDLE_TAG_V3])),
        Err(VfsError::InvalidInput(_))
    ));
    assert!(matches!(
        encode_tagged_handle(HANDLE_TAG_V3, NFS3_FHSIZE, &[0xaa; NFS3_FHSIZE + 1]),
        Err(VfsError::InvalidInput(_))
    ));
    assert!(matches!(
        decode_v4_handle(&RemoteId::from_bytes(Vec::new())),
        Err(VfsError::InvalidInput(_))
    ));
    assert!(matches!(
        decode_v4_handle(&RemoteId::from_bytes(vec![HANDLE_TAG_V4])),
        Err(VfsError::InvalidInput(_))
    ));
    assert!(matches!(
        encode_v4_handle(&[0xbb; NFS4_FHSIZE + 1]),
        Err(VfsError::InvalidInput(_))
    ));
    assert!(matches!(
        fh_to_remote_id(&nfs_fh3::default()),
        Err(VfsError::InvalidInput(_))
    ));
    assert!(matches!(
        decode_v4_handle(&RemoteId::from_bytes(vec![9, 1, 2, 3])),
        Err(VfsError::InvalidInput(_))
    ));
}

#[test]
fn version_fallback_steps_down_only_on_version_or_transport_refusal() {
    assert_eq!(
        next_dialect(
            NfsDialect::V4_2,
            &NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_MINOR_VERS_MISMATCH)
        ),
        Some(NfsDialect::V4_1)
    );
    assert_eq!(
        next_dialect(
            NfsDialect::V4_1,
            &NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_MINOR_VERS_MISMATCH)
        ),
        Some(NfsDialect::V3)
    );
    assert_eq!(
        next_dialect(
            NfsDialect::V4_2,
            &NfsError::Unsupported("RPC service unavailable (accept status 2)".to_owned())
        ),
        Some(NfsDialect::V3)
    );
    for kind in [
        ErrorKind::ConnectionRefused,
        ErrorKind::ConnectionReset,
        ErrorKind::UnexpectedEof,
    ] {
        assert_eq!(
            next_dialect(NfsDialect::V4_2, &NfsError::Io(kind.into())),
            Some(NfsDialect::V3),
            "expected fallback for {kind:?}"
        );
    }

    let wrapped_mismatch = NfsError::OperationOutcome(Box::new(OperationOutcomeError::new(
        OperationOutcome::SafeToRetry,
        OperationClass::SessionControl,
        RecoveryAction::Retry,
        RequestContext {
            operation: "exchange_id".to_owned(),
            protocol: NFSVersion::NFSv4p2,
            request_id: None,
        },
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_MINOR_VERS_MISMATCH),
    )));
    assert_eq!(
        next_dialect(NfsDialect::V4_2, &wrapped_mismatch),
        Some(NfsDialect::V4_1)
    );

    let stop_cases = [
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_ACCESS),
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_PERM),
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_WRONGSEC),
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_NOENT),
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_NOTDIR),
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_STALE),
        NfsError::Rpc("could not parse response due to bad status".to_owned()),
        NfsError::InvalidInput("bad path".to_owned()),
        NfsError::Io(ErrorKind::TimedOut.into()),
    ];
    for err in stop_cases {
        assert_eq!(
            next_dialect(NfsDialect::V4_2, &err),
            None,
            "must not fall back from v4.2 on {err:?}"
        );
        assert_eq!(
            next_dialect(NfsDialect::V4_1, &err),
            None,
            "must not fall back from v4.1 on {err:?}"
        );
    }
    assert_eq!(
        next_dialect(NfsDialect::V3, &NfsError::Unsupported("none".to_owned())),
        None
    );
}

#[test]
fn nfs4_status_and_connect_errors_map_cleanly() {
    let exact_cases = [
        (Nfs4ErrorCode::NFS4ERR_NOENT, VfsError::NotFound),
        (Nfs4ErrorCode::NFS4ERR_ACCESS, VfsError::PermissionDenied),
        (Nfs4ErrorCode::NFS4ERR_PERM, VfsError::PermissionDenied),
        (Nfs4ErrorCode::NFS4ERR_WRONGSEC, VfsError::PermissionDenied),
        (Nfs4ErrorCode::NFS4ERR_EXIST, VfsError::AlreadyExists),
        (Nfs4ErrorCode::NFS4ERR_NOTDIR, VfsError::NotDirectory),
        (Nfs4ErrorCode::NFS4ERR_ISDIR, VfsError::IsDirectory),
        (Nfs4ErrorCode::NFS4ERR_NOTEMPTY, VfsError::DirectoryNotEmpty),
        (Nfs4ErrorCode::NFS4ERR_NOSPC, VfsError::NoSpace),
        (Nfs4ErrorCode::NFS4ERR_DQUOT, VfsError::NoSpace),
        (Nfs4ErrorCode::NFS4ERR_ROFS, VfsError::ReadOnly),
        (Nfs4ErrorCode::NFS4ERR_NOTSUPP, VfsError::Unsupported),
        (Nfs4ErrorCode::NFS4ERR_OP_ILLEGAL, VfsError::Unsupported),
        (Nfs4ErrorCode::NFS4ERR_STALE, VfsError::Stale),
        (Nfs4ErrorCode::NFS4ERR_FHEXPIRED, VfsError::Stale),
        (Nfs4ErrorCode::NFS4ERR_EXPIRED, VfsError::Stale),
        (Nfs4ErrorCode::NFS4ERR_BAD_STATEID, VfsError::Stale),
        (Nfs4ErrorCode::NFS4ERR_STALE_STATEID, VfsError::Stale),
        (Nfs4ErrorCode::NFS4ERR_OLD_STATEID, VfsError::Stale),
        (Nfs4ErrorCode::NFS4ERR_DELAY, VfsError::TimedOut),
        (Nfs4ErrorCode::NFS4ERR_GRACE, VfsError::TimedOut),
    ];
    for (code, expected) in exact_cases {
        assert_eq!(map_nfs4_code(code), expected, "mismatch for {code:?}");
    }
    assert!(matches!(
        map_nfs4_code(Nfs4ErrorCode::NFS4ERR_INVAL),
        VfsError::InvalidInput(_)
    ));
    assert!(matches!(
        map_nfs4_code(Nfs4ErrorCode::NFS4ERR_NAMETOOLONG),
        VfsError::Io(_)
    ));
    assert_eq!(
        map_nfs4_error(&NfsError::LostOpenState("expired".to_owned())),
        VfsError::Stale
    );

    for err in [
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_ACCESS),
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_PERM),
        NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_WRONGSEC),
        NfsError::Rpc("could not parse response due to bad status".to_owned()),
    ] {
        let mapped = map_nfs4_connect_error(&err, "nas.local", "/srv/share");
        assert!(
            matches!(mapped, VfsError::Io(ref msg) if msg.contains("1024") && msg.contains("insecure") && msg.contains("/etc/exports") && msg.contains("/etc/fstab")),
            "missing insecure diagnostic for {err:?}: {mapped:?}"
        );
    }
}

#[test]
fn copy_range_capability_is_gated_to_nfsv42() {
    assert!(capabilities_for_dialect(NfsDialect::V4_2, true).can_copy_range);
    assert!(!capabilities_for_dialect(NfsDialect::V4_2, false).can_copy_range);
    assert!(!capabilities_for_dialect(NfsDialect::V4_1, true).can_copy_range);
    assert!(!capabilities_for_dialect(NfsDialect::V3, true).can_copy_range);
}

#[test]
fn pseudoroot_export_entries_sanitize_names_and_skip_non_dirs() {
    let base = RemoteUri::parse("nfs://nas.local/").expect("valid nfs uri");
    let dir = build_pseudoroot_export_entry(&base, b"media", true).expect("valid dir export");
    assert_eq!(dir.name, "/media");
    assert_eq!(dir.uri, "nfs://nas.local/media");
    assert_eq!(dir.comment, "");

    assert!(build_pseudoroot_export_entry(&base, b"readme.txt", false).is_none());
    for invalid in [
        b".".as_slice(),
        b"..",
        b"a/b",
        b"",
        b"bad\0name",
        &[0xff, 0xfe],
    ] {
        assert!(
            build_pseudoroot_export_entry(&base, invalid, true).is_none(),
            "expected rejection for {invalid:?}"
        );
    }

    let ipv6 = RemoteUri::parse("nfs://[::1]:12049/").expect("valid ipv6 uri");
    let spaced = build_pseudoroot_export_entry(&ipv6, b"my share", true).expect("valid entry");
    assert_eq!(spaced.uri, "nfs://[::1]:12049/my%20share");
}

#[test]
fn v4_mount_url_sets_single_version_noresvport_port_and_ids() {
    let uri = RemoteUri::parse("nfs://alice@[::1]:12049/my%20share").expect("valid uri");
    let url = build_v4_mount_url(&uri, NfsDialect::V4_2, 1000, 1001).expect("url built");
    assert_eq!(
        url,
        "nfs://[::1]:12049/my%20share?version=4.2&noresvport=true&uid=1000&gid=1001"
    );

    let default_port = RemoteUri::parse("nfs://nas.local/export").expect("valid uri");
    let url_v41 = build_v4_mount_url(&default_port, NfsDialect::V4_1, 500, 500).expect("url built");
    assert_eq!(
        url_v41,
        "nfs://nas.local:2049/export?version=4.1&noresvport=true&uid=500&gid=500"
    );
}

#[test]
fn nfs4_handle_table_flags_verifier_mismatch_and_dirty_reconnect() {
    let mut table = Nfs4HandleTable::default();
    let (dirty, stale) = table
        .insert_write(Bytes::from_static(b"dirty"), Some(INITIAL_MOUNT_GEN), false)
        .expect("insert dirty write handle");
    assert!(!stale);
    let (clean, _) = table
        .insert_write(Bytes::from_static(b"clean"), Some(INITIAL_MOUNT_GEN), false)
        .expect("insert clean write handle");
    let (reader, _) = table
        .insert_read(Bytes::from_static(b"read"), Some(INITIAL_MOUNT_GEN))
        .expect("insert read handle");

    table
        .record_write(
            dirty,
            INITIAL_MOUNT_GEN,
            WriteOutcome::new(4, WriteCommitted::Unstable, Some([1; 8])),
        )
        .expect("first unstable write accepted");
    table
        .record_write(
            clean,
            INITIAL_MOUNT_GEN,
            WriteOutcome::new(4, WriteCommitted::FileSync, Some([1; 8])),
        )
        .expect("sync write accepted");

    let next_gen = INITIAL_MOUNT_GEN + 1;
    table.mark_reconnected(next_gen);
    assert!(matches!(
        table.prepare_commit(dirty, false),
        Err(VfsError::Io(_))
    ));
    let clean_target = table
        .write_target(clean)
        .expect("clean handle stays usable");
    assert_eq!(clean_target.open_gen, None);
    assert_eq!(
        table
            .read_entry(reader)
            .expect("read handle stays usable")
            .open_gen,
        None
    );

    let (verf_handle, _) = table
        .insert_write(Bytes::from_static(b"verf"), Some(next_gen), false)
        .expect("insert handle");
    table
        .record_write(
            verf_handle,
            next_gen,
            WriteOutcome::new(8, WriteCommitted::Unstable, Some([3; 8])),
        )
        .expect("initial write accepted");
    assert!(matches!(
        table.record_write(
            verf_handle,
            next_gen,
            WriteOutcome::new(8, WriteCommitted::Unstable, Some([4; 8])),
        ),
        Err(VfsError::Io(_))
    ));
    assert!(matches!(
        table.prepare_commit(verf_handle, false),
        Err(VfsError::Io(_))
    ));
}

#[test]
fn overlapping_nfs4_commits_preserve_writes_appended_mid_flight() {
    let mut table = Nfs4HandleTable::default();
    let (handle, _) = table
        .insert_write(
            Bytes::from_static(b"overlap"),
            Some(INITIAL_MOUNT_GEN),
            false,
        )
        .expect("insert write handle");
    for _ in 0..3 {
        table
            .record_write(
                handle,
                INITIAL_MOUNT_GEN,
                WriteOutcome::new(4, WriteCommitted::Unstable, Some([9; 8])),
            )
            .expect("record initial write");
    }

    let commit_a = table
        .prepare_commit(handle, false)
        .expect("prepare commit A")
        .expect("pending batch A");
    let commit_b = table
        .prepare_commit(handle, false)
        .expect("prepare commit B")
        .expect("pending batch B");
    assert_eq!(commit_a.end_seq, 3);
    assert_eq!(commit_b.end_seq, 3);

    table
        .complete_commit(handle, commit_a.end_seq, Ok(()))
        .expect("commit A finishes cleanly");
    for _ in 0..2 {
        table
            .record_write(
                handle,
                INITIAL_MOUNT_GEN,
                WriteOutcome::new(4, WriteCommitted::Unstable, Some([9; 8])),
            )
            .expect("record mid-flight write");
    }

    table
        .complete_commit(handle, commit_b.end_seq, Ok(()))
        .expect("commit B drains zero newer entries");
    let remaining = table
        .prepare_commit(handle, false)
        .expect("prepare commit C")
        .expect("two mid-flight writes remain pending");
    assert_eq!(remaining.batch.len(), 2);
    assert_eq!(remaining.end_seq, 5);

    table
        .complete_commit(handle, remaining.end_seq, Ok(()))
        .expect("commit C clears remaining writes");
    assert!(
        table
            .prepare_commit(handle, false)
            .expect("post-commit state healthy")
            .is_none()
    );
}

#[test]
fn stale_generation_nfs4_open_clears_open_gen() {
    let mut table = Nfs4HandleTable::default();
    let next_gen = INITIAL_MOUNT_GEN + 1;
    table.mark_reconnected(next_gen);

    let (stale_read, read_was_stale) = table
        .insert_read(Bytes::from_static(b"r"), Some(INITIAL_MOUNT_GEN))
        .expect("insert stale read");
    assert!(read_was_stale);
    assert_eq!(
        table.read_entry(stale_read).expect("read entry").open_gen,
        None
    );

    let (stale_write, write_was_stale) = table
        .insert_write(Bytes::from_static(b"w"), Some(INITIAL_MOUNT_GEN), false)
        .expect("insert stale write");
    assert!(write_was_stale);
    assert_eq!(
        table
            .write_target(stale_write)
            .expect("write target")
            .open_gen,
        None
    );

    let (current_read, read_stale) = table
        .insert_read(Bytes::from_static(b"r2"), Some(next_gen))
        .expect("insert current read");
    assert!(!read_stale);
    assert_eq!(
        table.read_entry(current_read).expect("read entry").open_gen,
        Some(next_gen)
    );

    let (current_write, write_stale) = table
        .insert_write(Bytes::from_static(b"w2"), Some(next_gen), false)
        .expect("insert current write");
    assert!(!write_stale);
    assert_eq!(
        table
            .write_target(current_write)
            .expect("write target")
            .open_gen,
        Some(next_gen)
    );

    assert!(matches!(
        table.record_write(
            current_write,
            INITIAL_MOUNT_GEN,
            WriteOutcome::new(4, WriteCommitted::Unstable, Some([1; 8])),
        ),
        Err(VfsError::Io(_))
    ));
    assert!(matches!(
        table.prepare_commit(current_write, false),
        Err(VfsError::Io(_))
    ));
}

#[test]
fn transfer_limits_respect_server_maximums() {
    let info = FSINFO3resok {
        obj_attributes: post_op_attr::None,
        rtmax: 8192,
        rtpref: 65536,
        rtmult: 4096,
        wtmax: 4096,
        wtpref: 0,
        wtmult: 4096,
        dtpref: 16384,
        maxfilesize: u64::MAX,
        time_delta: nfstime3::default(),
        properties: 0,
    };
    let limits = TransferLimits::from_fsinfo(&info);
    assert_eq!(limits.read_chunk, 8192);
    assert_eq!(limits.write_chunk, 4096);
    assert_eq!(limits.dir_pref, 16384);
    assert_eq!(limits.dir_max, 32768);
}

#[tokio::test]
async fn connect_v4_dials_fallback_ip_when_hostname_lookup_fails() {
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind tcp listener");
    let port = listener.local_addr().expect("listener addr").port();
    let accepted = Arc::new(AtomicBool::new(false));
    let accepted_task = Arc::clone(&accepted);
    let server = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            accepted_task.store(true, Ordering::SeqCst);
            drop(stream);
        }
    });

    let uri = RemoteUri::parse(&format!("nfs://nas-fallback.invalid:{port}/bak")).expect("uri");
    let outcome = crate::nfs4::connect::connect_v4(&uri, &[IpAddr::V4(Ipv4Addr::LOCALHOST)]).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), server).await;
    assert!(
        accepted.load(Ordering::SeqCst),
        "NFSv4 dialer must reach the fallback IP when hostname lookup fails"
    );
    assert!(matches!(
        outcome,
        crate::nfs4::V4ConnectOutcome::FallbackToV3(_) | crate::nfs4::V4ConnectOutcome::Failed(_)
    ));
}
