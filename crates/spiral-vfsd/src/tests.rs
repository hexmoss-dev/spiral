use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs::{self, File, Permissions};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use spiral_vfs_common::{
    AuthScope, BootstrapPayload, Credentials, DiscoveredEntry, HostKeyStatus, MountRecord,
    PromptReply, PromptRequest, RemoteUri, Scheme, WorkerCapabilities, WorkerMode,
    ensure_private_dir, list_mount_records, process_start_ticks, write_mount_record,
};

use crate::discovery::{
    DiscoveryHub, DiscoveryRecord, LeaseTracker, PRIORITY_MDNS, PRIORITY_WSDD, deduplicate_records,
};
use crate::error::VfsdError;
use crate::known_hosts::{
    MAX_KNOWN_HOSTS_BYTES, format_hashed_entry, format_host_pattern, hmac_sha1,
    record_accepted_host_key, sha256_fingerprint,
};
use crate::manager::lifecycle::{
    build_mount_info, load_valid_or_prune_records, parse_mountable_uri,
};
use crate::manager::{ActivitySnapshot, SupervisorState};
use crate::proc_mount::{
    cleanup_mount_artifacts, is_record_process_alive, parse_mountinfo_has_path,
};
use crate::usb_mtp::{InterfaceSummary, format_mtp_uri, is_probable_mtp_interface};
use crate::worker_spawn::{
    BootstrapOutcome, reap_or_kill_child, resolve_worker_binary_from, run_bootstrap_session,
    spawn_worker_process,
};
use crate::wsdd::{
    MAX_MEX_BODY_BYTES, MAX_XADDRS_PER_MATCH, is_allowed_lan_ip, parse_mex_computer_name,
    parse_probe_matches, read_capped_utf8, validate_xaddr,
};

const TEST_KEY_B64: &str = "AAAAC3NzaC1lZDI1NTE5AAAA";
const TEST_KEY_BYTES: &[u8] = b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00";

const FAKE_WORKER_SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, socket, struct, sys

assert len(sys.argv) == 3 and sys.argv[1] == "--bootstrap-fd", sys.argv
fd = int(sys.argv[2])
assert "initial-secret" not in " ".join(sys.argv)
assert all("initial-secret" not in v for v in os.environ.values())
open_fds = {int(name) for name in os.listdir("/proc/self/fd")}
extra_fds = open_fds - {0, 1, 2, fd}
assert len(extra_fds) == 1, f"leaked fds: {open_fds}"
try:
    os.fstat(next(iter(extra_fds)))
    raise AssertionError(f"unexpected persistent fd: {extra_fds}")
except OSError:
    pass

sock = socket.fromfd(fd, socket.AF_UNIX, socket.SOCK_STREAM)
os.close(fd)

def recv_frame():
    hdr = b""
    while len(hdr) < 4:
        chunk = sock.recv(4 - len(hdr))
        assert chunk, "eof header"
        hdr += chunk
    (length,) = struct.unpack(">I", hdr)
    body = b""
    while len(body) < length:
        chunk = sock.recv(length - len(body))
        assert chunk, "eof body"
        body += chunk
    return json.loads(body.decode("utf-8"))

def send_frame(obj):
    raw = json.dumps(obj).encode("utf-8")
    sock.sendall(struct.pack(">I", len(raw)) + raw)

boot = recv_frame()
assert boot["type"] == "bootstrap"
assert boot["credentials"]["password"] == "initial-secret"

send_frame({
    "type": "prompt",
    "request": {
        "kind": "credentials",
        "uri": boot["uri"],
        "message": "Password?",
        "username": "alice",
        "domain": "",
        "host": "",
        "port": 0,
        "host_key_status": "unknown",
        "algorithm": "",
        "public_key": "",
        "sha256_fingerprint": "",
        "subject": "",
        "issuer": "",
        "device_name": "",
        "allow_anonymous": False,
        "show_domain": False,
        "default_scope": "session",
    },
})
reply = recv_frame()
assert reply["type"] == "prompt_reply"
assert reply["reply"]["password"] == "prompted-secret"

send_frame({
    "type": "ready",
    "capabilities": {
        "can_copy_range": True,
        "has_random_write": True,
        "has_xattrs": False,
        "is_read_only": False,
    },
})
"#;

fn fake_record(
    scheme: Scheme,
    host: &str,
    ips: Vec<IpAddr>,
    port: u16,
    path: &str,
    display_name: &str,
    priority: u8,
) -> DiscoveryRecord {
    let authority = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let uri =
        RemoteUri::parse(&format!("{}://{authority}{path}", scheme.as_str())).expect("valid uri");
    DiscoveryRecord {
        scheme,
        canonical_host: uri.host().to_owned(),
        resolved_ips: ips,
        effective_port: uri.effective_port(),
        path: uri.path().to_owned(),
        entry: DiscoveredEntry {
            id: uri.mount_id(),
            uri: uri.as_str().to_owned(),
            display_name: display_name.to_owned(),
            icon_name: scheme.icon_name().to_owned(),
            protocol_tag: scheme.protocol_tag().to_owned(),
            is_removable: false,
            bus_device: String::new(),
        },
        priority,
    }
}

#[test]
fn parses_wsdd_probe_matches_and_mex_name_while_rejecting_dtd() {
    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
    <s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
                xmlns:a="http://schemas.xmlsoap.org/ws/2004/08/addressing"
                xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery">
      <s:Body>
        <d:ProbeMatches>
          <d:ProbeMatch>
            <a:EndpointReference><a:Address>urn:uuid:1111</a:Address></a:EndpointReference>
            <d:XAddrs>http://192.168.1.42:5357/wsdd http://[fe80::1]:5357/wsdd</d:XAddrs>
          </d:ProbeMatch>
          <d:ProbeMatch>
            <a:EndpointReference><a:Address>urn:uuid:empty</a:Address></a:EndpointReference>
            <d:XAddrs>   </d:XAddrs>
          </d:ProbeMatch>
        </d:ProbeMatches>
      </s:Body>
    </s:Envelope>"#;
    let matches = parse_probe_matches(xml);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].endpoint_id, "urn:uuid:1111");
    assert_eq!(
        matches[0].xaddrs,
        vec![
            "http://192.168.1.42:5357/wsdd",
            "http://[fe80::1]:5357/wsdd",
        ]
    );

    let with_dtd = r#"<!DOCTYPE foo [<!ENTITY xxe "bad">]><ProbeMatch><EndpointReference><Address>a</Address></EndpointReference><XAddrs>http://10.0.0.1/</XAddrs></ProbeMatch>"#;
    assert_eq!(parse_probe_matches(with_dtd), Vec::new());

    let mex = r"<Envelope><Body><Metadata><MetadataSection><Host>
        <Computer>WORKSTATION/Workgroup:HOME</Computer>
        <FriendlyName>Fallback Name</FriendlyName>
    </Host></MetadataSection></Metadata></Body></Envelope>";
    assert_eq!(parse_mex_computer_name(mex).as_deref(), Some("WORKSTATION"));

    let mex_friendly = r"<Envelope><FriendlyName>NAS Box</FriendlyName></Envelope>";
    assert_eq!(
        parse_mex_computer_name(mex_friendly).as_deref(),
        Some("NAS Box")
    );
}

#[test]
fn discovery_hub_retains_resolved_host_ips_for_worker_fallback() {
    let hub = DiscoveryHub::new(Arc::new(|| {}));
    let gen_id = hub.seed_lease_for_test(":1.42");
    let v6: IpAddr = "fd00::55".parse().expect("ipv6");
    let v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));
    hub.upsert_mdns(
        gen_id,
        "nas._smb._tcp.local.".to_owned(),
        fake_record(
            Scheme::Smb,
            "nas.local",
            vec![v6, v4],
            445,
            "/",
            "nas",
            PRIORITY_MDNS,
        ),
    );
    assert_eq!(hub.resolved_ips_for_host("NAS.LOCAL."), vec![v4, v6]);

    hub.stop_lease(":1.42");
    assert_eq!(hub.list(), Vec::<DiscoveredEntry>::new());
    assert_eq!(hub.resolved_ips_for_host("nas.local"), vec![v4, v6]);
    assert_eq!(
        hub.resolved_ips_for_host("192.168.1.77"),
        Vec::<IpAddr>::new()
    );

    assert!(crate::mdns::is_mdns_hostname("nas.local"));
    assert!(crate::mdns::is_mdns_hostname("NAS.LOCAL."));
    assert!(!crate::mdns::is_mdns_hostname(".local"));
    assert!(!crate::mdns::is_mdns_hostname("local"));
    assert!(!crate::mdns::is_mdns_hostname("example.com"));
    assert!(!crate::mdns::is_mdns_hostname("192.168.1.77"));
}

#[test]
fn wsdd_ssrf_filter_rejects_loopback_public_mixed_dns_and_bad_schemes() {
    assert!(is_allowed_lan_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5))));
    assert!(is_allowed_lan_ip(IpAddr::V4(Ipv4Addr::new(172, 16, 4, 2))));
    assert!(is_allowed_lan_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9))));
    assert!(is_allowed_lan_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 8, 1))));
    assert!(is_allowed_lan_ip(IpAddr::V6(
        "fe80::1234".parse().expect("ipv6 link-local")
    )));
    assert!(is_allowed_lan_ip(IpAddr::V6(
        "fd12:3456::1".parse().expect("ipv6 ula")
    )));

    for forbidden in [
        "127.0.0.1",
        "127.0.1.1",
        "0.0.0.0",
        "8.8.8.8",
        "100.64.0.1",
        "239.255.255.250",
        "::1",
        "::",
        "ff02::c",
        "::ffff:127.0.0.1",
        "::ffff:192.168.1.1",
        "2606:4700:4700::1111",
    ] {
        let ip: IpAddr = forbidden.parse().expect("ip literal");
        assert!(!is_allowed_lan_ip(ip), "expected rejection for {forbidden}");
    }

    let ok_resolve = |_: &str, port: u16| {
        Ok(vec![SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
            port,
        )])
    };
    assert!(validate_xaddr("http://192.168.1.20:5357/dev", 0, ok_resolve).is_some());
    assert!(validate_xaddr("https://nas.local/dev", 0, ok_resolve).is_some());
    assert!(validate_xaddr("file:///etc/passwd", 0, ok_resolve).is_none());
    assert!(validate_xaddr("ftp://192.168.1.20/dev", 0, ok_resolve).is_none());
    assert!(validate_xaddr("http://user:pw@192.168.1.20/dev", 0, ok_resolve).is_none());

    let loopback =
        |_: &str, port: u16| Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)]);
    assert!(validate_xaddr("http://127.0.0.1:5357/", 0, loopback).is_none());

    let public = |_: &str, port: u16| {
        Ok(vec![SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            port,
        )])
    };
    assert!(validate_xaddr("http://example.com/", 0, public).is_none());

    let mixed = |_: &str, port: u16| {
        Ok(vec![
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)), port),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), port),
        ])
    };
    assert!(validate_xaddr("http://dual.local/", 0, mixed).is_none());

    let link_local = |_: &str, port: u16| {
        Ok(vec![SocketAddr::new(
            IpAddr::V6(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0x42)),
            port,
        )])
    };
    let scoped = validate_xaddr("http://[fe80::42]:5357/dev", 7, link_local).expect("scoped ipv6");
    assert!(matches!(scoped.addrs[0], SocketAddr::V6(v6) if v6.scope_id() == 7));
}

#[test]
fn wsdd_body_reader_rejects_oversized_response() {
    let exact = vec![b'a'; MAX_MEX_BODY_BYTES];
    assert_eq!(
        read_capped_utf8(exact.as_slice(), MAX_MEX_BODY_BYTES).map(|s| s.len()),
        Some(MAX_MEX_BODY_BYTES)
    );
    let oversized = vec![b'a'; MAX_MEX_BODY_BYTES + 1];
    assert!(read_capped_utf8(oversized.as_slice(), MAX_MEX_BODY_BYTES).is_none());
}

#[test]
fn discovery_deduplicates_mdns_and_wsdd_by_resolved_ip_port_and_path() {
    let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 10, 50));
    let mdns = fake_record(
        Scheme::Smb,
        "files.local",
        vec![ip],
        445,
        "/",
        "Files NAS",
        PRIORITY_MDNS,
    );
    let wsdd = fake_record(
        Scheme::Smb,
        "192.168.10.50",
        vec![ip],
        445,
        "/",
        "FILES",
        PRIORITY_WSDD,
    );
    let sftp = fake_record(
        Scheme::Sftp,
        "files.local",
        vec![ip],
        22,
        "/",
        "Files SSH",
        PRIORITY_MDNS,
    );
    let alt_port = fake_record(
        Scheme::Smb,
        "files.local",
        vec![ip],
        1445,
        "/",
        "Files Alt",
        PRIORITY_MDNS,
    );
    let dav_a = fake_record(
        Scheme::Davs,
        "files.local",
        vec![ip],
        443,
        "/a",
        "DAV A",
        PRIORITY_MDNS,
    );
    let dav_b = fake_record(
        Scheme::Davs,
        "files.local",
        vec![ip],
        443,
        "/b",
        "DAV B",
        PRIORITY_MDNS,
    );

    let deduped = deduplicate_records(&[wsdd, mdns, sftp, alt_port, dav_b, dav_a]);
    assert_eq!(deduped.len(), 5);
    assert!(
        deduped
            .iter()
            .any(|entry| entry.uri == "smb://files.local/" && entry.display_name == "Files NAS")
    );
    assert!(
        !deduped
            .iter()
            .any(|entry| entry.uri == "smb://192.168.10.50/")
    );
}

#[test]
fn lease_tracker_transitions_only_at_zero_boundary_and_clears_on_vanish() {
    let mut tracker = LeaseTracker::default();
    assert!(tracker.acquire(":1.10"));
    assert!(!tracker.acquire(":1.10"));
    assert!(!tracker.acquire(":1.20"));
    assert_eq!(tracker.len(), 2);
    assert!(!tracker.release(":1.99"));
    assert!(!tracker.release(":1.10"));
    assert_eq!(tracker.len(), 1);
    assert!(tracker.release(":1.20"));
    assert_eq!(tracker.len(), 0);
    assert!(!tracker.release(":1.20"));

    let changes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&changes);
    let hub = DiscoveryHub::new(Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    hub.replace_mtp(HashMap::from([(
        "phone".to_owned(),
        fake_record(Scheme::Mtp, "usb-001-002", Vec::new(), 1, "/", "Phone", 3),
    )]));
    assert_eq!(hub.list().len(), 1);
    assert_eq!(changes.load(Ordering::Relaxed), 1);
    hub.release_vanished(":1.44");
    assert_eq!(hub.list().len(), 1);
}

#[test]
fn stale_mount_record_detection_and_cleanup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mount_root = dir.path().join("spiral-vfs");
    let state_dir = mount_root.join(".state");
    ensure_private_dir(&state_dir).expect("state dir");

    let uri = RemoteUri::parse("smb://nas.local/media").expect("valid uri");
    let mount_path = mount_root.join(uri.mount_dir_name());
    ensure_private_dir(&mount_path).expect("mount dir");
    let sock_path = state_dir.join(format!("{}.sock", uri.mount_id()));
    drop(UnixListener::bind(&sock_path).expect("bind test socket"));

    let my_pid = std::process::id();
    let real_ticks = process_start_ticks(my_pid).expect("self start ticks");
    let live_record = MountRecord {
        id: uri.mount_id(),
        pid: my_pid,
        start_ticks: real_ticks,
        uri,
        mount_path: mount_path.clone(),
        control_socket: sock_path.clone(),
    };
    assert!(is_record_process_alive(&live_record));

    let stale_record = MountRecord {
        start_ticks: real_ticks.wrapping_add(1),
        ..live_record
    };
    assert!(!is_record_process_alive(&stale_record));
    write_mount_record(&state_dir, &stale_record).expect("write record");
    fs::write(state_dir.join("corrupt.toml"), "not valid = [").expect("write corrupt record");
    assert_eq!(
        load_valid_or_prune_records(&state_dir),
        vec![stale_record.clone()]
    );
    assert!(!state_dir.join("corrupt.toml").exists());

    async_io::block_on(cleanup_mount_artifacts(
        &mount_root,
        &state_dir,
        &stale_record,
        false,
    ));
    assert!(!mount_path.exists());
    assert!(!sock_path.exists());
    assert_eq!(list_mount_records(&state_dir).expect("list"), Vec::new());

    let outside = dir.path().join("do-not-delete");
    ensure_private_dir(&outside).expect("outside dir");
    let escape_record = MountRecord {
        mount_path: outside.clone(),
        ..stale_record
    };
    async_io::block_on(cleanup_mount_artifacts(
        &mount_root,
        &state_dir,
        &escape_record,
        false,
    ));
    assert!(outside.exists());
}

#[test]
fn parses_mountinfo_with_octal_spaces() {
    let sample = "42 29 0:38 / /run/user/1000/spiral-vfs/my\\040share rw,nosuid,nodev,noexec - fuse.spiral-smb smb://nas/my%20share rw\n";
    assert!(parse_mountinfo_has_path(
        sample,
        Path::new("/run/user/1000/spiral-vfs/my share")
    ));
    assert!(!parse_mountinfo_has_path(
        sample,
        Path::new("/run/user/1000/spiral-vfs/other")
    ));
}

#[test]
fn formats_hashed_known_hosts_patterns_and_hmac() {
    // RFC 2202 test case 2.
    let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
    let mut hex = String::with_capacity(40);
    for byte in mac {
        let _ = write!(hex, "{byte:02x}");
    }
    assert_eq!(hex, "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");

    assert_eq!(
        format_host_pattern("Example.COM", 22).expect("default port"),
        "example.com"
    );
    assert_eq!(
        format_host_pattern("Example.COM", 2222).expect("custom port"),
        "[example.com]:2222"
    );
    assert_eq!(
        format_host_pattern("[2001:DB8::1]", 22).expect("ipv6 default"),
        "2001:db8::1"
    );
    assert_eq!(
        format_host_pattern("[2001:DB8::1]", 2200).expect("ipv6 custom"),
        "[2001:db8::1]:2200"
    );
    assert!(format_host_pattern("bad host", 22).is_err());
    assert!(format_host_pattern("host", 0).is_err());

    let line = format_hashed_entry("example.com", &[1_u8; 20], "ssh-ed25519", TEST_KEY_B64);
    assert!(line.starts_with("|1|"));
    assert!(line.ends_with(&format!(" ssh-ed25519 {TEST_KEY_B64}\n")));
}

#[test]
fn persists_unknown_host_key_and_rejects_changed_mismatch_and_symlink() {
    let fp = sha256_fingerprint(TEST_KEY_BYTES);
    let dir = tempfile::tempdir().expect("tempdir");
    let ssh_dir = dir.path().join(".ssh");

    assert!(matches!(
        record_accepted_host_key(
            &ssh_dir,
            "git.example.org",
            2222,
            HostKeyStatus::Changed,
            "ssh-ed25519",
            TEST_KEY_B64,
            &fp,
        ),
        Err(VfsdError::ChangedHostKey)
    ));
    assert!(!ssh_dir.exists());

    assert!(matches!(
        record_accepted_host_key(
            &ssh_dir,
            "git.example.org",
            2222,
            HostKeyStatus::Unknown,
            "ssh-ed25519",
            TEST_KEY_B64,
            "SHA256:wrong",
        ),
        Err(VfsdError::InvalidHostKey(_))
    ));
    assert!(matches!(
        record_accepted_host_key(
            &ssh_dir,
            "git.example.org",
            2222,
            HostKeyStatus::Unknown,
            "ssh-ed25519",
            &format!("ssh-ed25519 {TEST_KEY_B64}"),
            &fp,
        ),
        Err(VfsdError::InvalidHostKey(_))
    ));

    record_accepted_host_key(
        &ssh_dir,
        "git.example.org",
        2222,
        HostKeyStatus::Unknown,
        "ssh-ed25519",
        TEST_KEY_B64,
        &fp,
    )
    .expect("write known_hosts");
    let kh_path = ssh_dir.join("known_hosts");
    assert_eq!(
        fs::metadata(&ssh_dir)
            .expect("dir meta")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&kh_path)
            .expect("file meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let written = fs::read_to_string(&kh_path).expect("read known_hosts");
    let parts: Vec<&str> = written.trim_end().split(' ').collect();
    assert_eq!(parts.len(), 3);
    assert!(parts[0].starts_with("|1|"));
    assert_eq!(parts[1], "ssh-ed25519");
    assert_eq!(parts[2], TEST_KEY_B64);

    let link_dir = dir.path().join("symlink-ssh");
    ensure_private_dir(&link_dir).expect("link dir");
    symlink(dir.path().join("target"), link_dir.join("known_hosts")).expect("symlink");
    assert!(
        record_accepted_host_key(
            &link_dir,
            "git.example.org",
            22,
            HostKeyStatus::Unknown,
            "ssh-ed25519",
            TEST_KEY_B64,
            &fp,
        )
        .is_err()
    );
}

#[test]
fn validates_mountable_uris_worker_resolution_and_mtp_descriptors() {
    assert!(matches!(
        parse_mountable_uri("smb://nas.local/"),
        Err(VfsdError::HostOnlyMount { scheme: "smb" })
    ));
    assert!(matches!(
        parse_mountable_uri("nfs://nas.local"),
        Err(VfsdError::HostOnlyMount { scheme: "nfs" })
    ));
    assert!(matches!(
        parse_mountable_uri("ftp://example.com/pub"),
        Err(VfsdError::Uri(_))
    ));
    assert!(parse_mountable_uri("smb://nas.local/media").is_ok());
    assert!(parse_mountable_uri("sftp://box.local/").is_ok());

    let dir = tempfile::tempdir().expect("tempdir");
    let exe_path = dir.path().join("spiral-vfsd");
    let sibling = dir.path().join("spiral-vfs-smb");
    File::create(&sibling).expect("sibling file");
    assert_eq!(
        resolve_worker_binary_from(Some(&exe_path), Path::new("/usr/libexec"), "spiral-vfs-smb"),
        sibling
    );
    assert_eq!(
        resolve_worker_binary_from(Some(&exe_path), Path::new("/usr/libexec"), "spiral-vfs-nfs"),
        Path::new("/usr/libexec/spiral-vfs-nfs")
    );

    assert!(is_probable_mtp_interface(InterfaceSummary {
        class: 6,
        subclass: 1,
        protocol: 1,
        name: None,
    }));
    assert!(is_probable_mtp_interface(InterfaceSummary {
        class: 0xff,
        subclass: 0xff,
        protocol: 0,
        name: Some("Mobile MTP"),
    }));
    assert!(!is_probable_mtp_interface(InterfaceSummary {
        class: 8,
        subclass: 6,
        protocol: 80,
        name: Some("Mass Storage"),
    }));
    assert_eq!(
        format_mtp_uri(1, 2, Some("R58M123ABC"))
            .expect("serial mtp uri")
            .as_str(),
        "mtp://r58m123abc/"
    );
    assert_eq!(
        format_mtp_uri(1, 2, None).expect("bus mtp uri").as_str(),
        "mtp://usb-001-002/"
    );
    assert_eq!(
        format_mtp_uri(1, 2, Some("usb-spoof"))
            .expect("fallback mtp uri")
            .as_str(),
        "mtp://usb-001-002/"
    );
    assert!(format_mtp_uri(0, 2, None).is_none());
}

#[test]
fn bootstrap_spawn_passes_only_socketpair_fd_and_relays_prompt() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let script_path = dir.path().join("fake-worker");
    fs::write(&script_path, FAKE_WORKER_SCRIPT)?;
    fs::set_permissions(&script_path, Permissions::from_mode(0o700))?;

    let extra_fd = File::open("/dev/null")?;
    let (mut child, mut stream) = spawn_worker_process(&script_path).expect("spawn worker");
    drop(extra_fd);

    let payload = BootstrapPayload {
        uri: RemoteUri::parse("smb://nas.local/media").expect("valid uri"),
        mode: WorkerMode::Mount {
            mount_path: dir.path().join("mnt"),
            control_socket: dir.path().join("ctl.sock"),
            spool_dir: dir.path().join("spool"),
        },
        credentials: Some(Credentials {
            username: "alice".to_owned(),
            domain: String::new(),
            password: "initial-secret".to_owned(),
            anonymous: false,
        }),
        options: BTreeMap::new(),
        resolved_addrs: Vec::new(),
    };
    let report = async_io::block_on(async {
        let outcome = run_bootstrap_session(
            &mut stream,
            payload,
            Duration::from_secs(5),
            |req| async move {
                assert!(matches!(req, PromptRequest::Credentials { .. }));
                PromptReply::Credentials {
                    username: "alice".to_owned(),
                    domain: "HOME".to_owned(),
                    password: "prompted-secret".to_owned(),
                    anonymous: false,
                    scope: AuthScope::Session,
                }
            },
        )
        .await;
        reap_or_kill_child(&mut child, Duration::from_secs(2)).await;
        outcome
    })
    .expect("bootstrap succeeded");

    assert!(report.saw_credentials_prompt);
    let prompted = report
        .prompted_credentials
        .as_ref()
        .expect("captured creds");
    assert_eq!(prompted.scope, AuthScope::Session);
    assert_eq!(prompted.credentials.password, "prompted-secret");
    assert!(matches!(
        report.outcome,
        BootstrapOutcome::Ready {
            capabilities: WorkerCapabilities {
                can_copy_range: true,
                has_random_write: true,
                has_xattrs: false,
                is_read_only: false,
            }
        }
    ));
    Ok(())
}

#[test]
fn unmounting_blocks_concurrent_mount_and_remove_checks_pid_instance() {
    let uri = RemoteUri::parse("smb://nas.local/media").expect("valid uri");
    let mount_id = uri.mount_id();
    let mount_path = PathBuf::from("/run/user/1000/spiral-vfs/smb-nas-media");
    let original = MountRecord {
        id: mount_id.clone(),
        pid: 100,
        start_ticks: 11,
        uri: uri.clone(),
        mount_path: mount_path.clone(),
        control_socket: PathBuf::from("/run/user/1000/spiral-vfs/.state/ctl.sock"),
    };
    let replacement = MountRecord {
        pid: 200,
        start_ticks: 22,
        ..original.clone()
    };
    let info = build_mount_info(&uri, &mount_path, WorkerCapabilities::default());
    let mut state = SupervisorState::default();
    state.insert_mount_for_test(original.clone(), info.clone());
    state.mark_unmounting_for_test(&mount_id);

    let err = state
        .begin_or_join_mount(&mount_id)
        .err()
        .expect("mount blocked while unmounting");
    assert!(err.message.contains("unmount already in progress"));

    state.insert_mount_for_test(replacement.clone(), info);
    assert!(!state.remove_matching_mount(&original));
    let same_pid_old_ticks = MountRecord {
        pid: replacement.pid,
        start_ticks: original.start_ticks,
        ..replacement.clone()
    };
    let old_pid_same_ticks = MountRecord {
        pid: original.pid,
        start_ticks: replacement.start_ticks,
        ..replacement.clone()
    };
    assert!(!state.remove_matching_mount(&same_pid_old_ticks));
    assert!(!state.remove_matching_mount(&old_pid_same_ticks));
    assert!(state.remove_matching_mount(&replacement));
}

#[test]
fn concurrent_known_hosts_appends_preserve_every_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ssh_dir = Arc::new(dir.path().join(".ssh"));
    let fp = Arc::new(sha256_fingerprint(TEST_KEY_BYTES));
    let handles: Vec<_> = (0..8_u16)
        .map(|idx| {
            let ssh_ref = Arc::clone(&ssh_dir);
            let fp_ref = Arc::clone(&fp);
            thread::spawn(move || {
                record_accepted_host_key(
                    &ssh_ref,
                    &format!("host-{idx}.example.org"),
                    2200 + idx,
                    HostKeyStatus::Unknown,
                    "ssh-ed25519",
                    TEST_KEY_B64,
                    &fp_ref,
                )
                .expect("concurrent known_hosts write");
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("writer thread joined");
    }
    let contents = fs::read_to_string(ssh_dir.join("known_hosts")).expect("read known_hosts");
    let lines: Vec<&str> = contents.lines().collect();
    assert_eq!(lines.len(), 8);
    assert!(
        lines
            .iter()
            .all(|line| line.starts_with("|1|") && line.ends_with(TEST_KEY_B64))
    );
}

#[test]
fn wsdd_parse_caps_xaddrs_and_hub_retains_active_cycle_only() {
    let urls: Vec<String> = (0..(MAX_XADDRS_PER_MATCH + 5))
        .map(|idx| format!("http://192.168.1.{idx}:5357/dev"))
        .collect();
    let xml = format!(
        "<ProbeMatch><EndpointReference><Address>urn:uuid:many</Address></EndpointReference><XAddrs>{}</XAddrs></ProbeMatch>",
        urls.join(" ")
    );
    let matches = parse_probe_matches(&xml);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].xaddrs.len(), MAX_XADDRS_PER_MATCH);

    let changes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&changes);
    let hub = DiscoveryHub::new(Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    let generation = hub.seed_lease_for_test(":1.55");
    let ip_a = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
    let ip_b = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 11));
    hub.upsert_wsdd(
        generation,
        "ep-a".to_owned(),
        fake_record(
            Scheme::Smb,
            "192.168.1.10",
            vec![ip_a],
            445,
            "/",
            "A",
            PRIORITY_WSDD,
        ),
    );
    hub.upsert_wsdd(
        generation,
        "ep-b".to_owned(),
        fake_record(
            Scheme::Smb,
            "192.168.1.11",
            vec![ip_b],
            445,
            "/",
            "B",
            PRIORITY_WSDD,
        ),
    );
    hub.upsert_wsdd(
        generation.wrapping_sub(1),
        "ep-stale".to_owned(),
        fake_record(
            Scheme::Smb,
            "192.168.1.12",
            Vec::new(),
            445,
            "/",
            "Stale",
            PRIORITY_WSDD,
        ),
    );
    assert_eq!(hub.list().len(), 2);

    let active = HashSet::from(["ep-b".to_owned()]);
    hub.retain_wsdd(generation.wrapping_sub(1), &HashSet::new());
    assert_eq!(hub.list().len(), 2);
    hub.retain_wsdd(generation, &active);
    let remaining = hub.list();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].display_name, "B");
    assert_eq!(changes.load(Ordering::Relaxed), 3);
}

#[test]
fn unmount_clean_preserves_live_worker_when_mount_is_busy() {
    use crate::manager::lifecycle::unmount_clean_ordered;

    let stop_called = Arc::new(AtomicUsize::new(0));
    let stop_counter = Arc::clone(&stop_called);
    let err = async_io::block_on(unmount_clean_ordered(
        true,
        true,
        || async {
            Err(VfsdError::UnmountFailed {
                path: PathBuf::from("/run/user/1000/spiral-vfs/test"),
                message: "Device or resource busy".to_owned(),
            })
        },
        || async { panic!("wait_exit must not run after busy detach") },
        || {
            let stop_counter = Arc::clone(&stop_counter);
            async move {
                stop_counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        },
    ))
    .expect_err("busy detach must return error");
    assert!(err.1, "busy flag must be set on fusermount failure");
    assert_eq!(
        stop_called.load(Ordering::SeqCst),
        0,
        "worker must stay alive when fusermount reports busy"
    );
}

#[test]
fn unmount_clean_detaches_before_waiting_or_stopping_worker() {
    use crate::manager::lifecycle::unmount_clean_ordered;

    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let o1 = Arc::clone(&order);
    let o2 = Arc::clone(&order);
    let o3 = Arc::clone(&order);
    async_io::block_on(unmount_clean_ordered(
        true,
        true,
        move || async move {
            o1.lock().expect("lock").push("detach");
            Ok(())
        },
        move || async move {
            o2.lock().expect("lock").push("wait");
            false
        },
        move || async move {
            o3.lock().expect("lock").push("stop");
            Ok(())
        },
    ))
    .expect("clean unmount should succeed");
    assert_eq!(*order.lock().expect("lock"), vec!["detach", "wait", "stop"]);
}

#[test]
fn fusermount_busy_stderr_maps_to_device_busy_dbus_error() {
    use zbus::DBusError;

    use crate::error::VfsdDbusError;
    use crate::proc_mount::classify_fusermount_failure;

    let path = PathBuf::from("/run/user/1000/spiral-vfs/mtp-1");
    let busy_err = classify_fusermount_failure(
        &path,
        b"fusermount3: failed to unmount /run/user/1000/spiral-vfs/mtp-1: Device or resource busy\n",
        "exit status: 1",
    );
    assert!(matches!(busy_err, VfsdError::DeviceBusy { .. }));
    let dbus_busy: VfsdDbusError = busy_err.into();
    assert_eq!(
        dbus_busy.name().as_str(),
        "org.hexmoss.Spiral.Vfs1.Error.DeviceBusy"
    );

    let other_err =
        classify_fusermount_failure(&path, b"fusermount3: entry not found\n", "exit status: 1");
    assert!(matches!(other_err, VfsdError::UnmountFailed { .. }));
    let dbus_other: VfsdDbusError = other_err.into();
    assert_eq!(
        dbus_other.name().as_str(),
        "org.freedesktop.DBus.Error.Failed"
    );
}

#[test]
fn begin_or_join_mount_rejects_past_max_active_mounts() {
    let mut state = SupervisorState::default();
    for idx in 0..32 {
        let res = state.begin_or_join_mount(&format!("mount-{idx}"));
        assert!(res.is_ok(), "mount {idx} within cap must succeed");
    }
    let over = state.begin_or_join_mount("mount-overflow");
    assert!(
        over.is_err(),
        "mount exceeding MAX_ACTIVE_MOUNTS (32) must be rejected"
    );

    // Joining an already in-flight mount must still succeed when at capacity.
    assert!(state.begin_or_join_mount("mount-0").is_ok());

    for idx in 0..8 {
        assert!(
            state.try_begin_export().is_ok(),
            "export {idx} within cap must succeed"
        );
    }
    assert!(
        matches!(
            state.try_begin_export(),
            Err(VfsdError::TooManyRequests("export listing"))
        ),
        "export listing exceeding MAX_IN_FLIGHT_EXPORTS must be rejected"
    );
    state.finish_export();
    assert!(state.try_begin_export().is_ok());
}

#[test]
fn known_hosts_rejects_fifo_without_blocking() {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::mpsc;

    let dir = tempfile::tempdir().expect("tempdir");
    let ssh_dir = dir.path().join(".ssh");
    ensure_private_dir(&ssh_dir).expect("ssh dir");
    let kh_path = ssh_dir.join("known_hosts");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &kh_path,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .expect("create known_hosts fifo");

    let fp = sha256_fingerprint(TEST_KEY_BYTES);
    let ssh_worker = ssh_dir.clone();
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        let outcome = record_accepted_host_key(
            &ssh_worker,
            "fifo.example.org",
            22,
            HostKeyStatus::Unknown,
            "ssh-ed25519",
            TEST_KEY_B64,
            &fp,
        );
        let _ = tx.send(outcome);
    });

    let outcome = rx.recv_timeout(Duration::from_millis(500));
    if outcome.is_err() {
        let _unblock = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&kh_path);
        panic!("record_accepted_host_key blocked on FIFO known_hosts");
    }
    worker.join().expect("worker thread");
    assert!(matches!(
        outcome.expect("channel result"),
        Err(VfsdError::Io { .. })
    ));
}

#[test]
fn known_hosts_rejects_oversized_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ssh_dir = dir.path().join(".ssh");
    ensure_private_dir(&ssh_dir).expect("ssh dir");
    let kh_path = ssh_dir.join("known_hosts");
    let oversized = File::create(&kh_path).expect("create oversized known_hosts");
    oversized
        .set_len(MAX_KNOWN_HOSTS_BYTES + 1)
        .expect("set oversized len");

    let fp = sha256_fingerprint(TEST_KEY_BYTES);
    let outcome = record_accepted_host_key(
        &ssh_dir,
        "oversized.example.org",
        22,
        HostKeyStatus::Unknown,
        "ssh-ed25519",
        TEST_KEY_B64,
        &fp,
    );
    assert!(
        matches!(outcome, Err(VfsdError::Io { .. })),
        "oversized known_hosts must be rejected, got {outcome:?}"
    );
}

#[test]
fn discovery_deduplication_prefers_hostname_over_ip_and_merges_transitive_ips() {
    let ip1 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5));
    let ip2 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 6));

    // Equal priority: IP-literal URI sorts before hostname URI, yet hostname must outrank IP.
    let by_ip = fake_record(
        Scheme::Smb,
        "10.0.0.5",
        Vec::new(),
        445,
        "/",
        "IP Record",
        PRIORITY_MDNS,
    );
    let by_name = fake_record(
        Scheme::Smb,
        "nas.local",
        vec![ip1],
        445,
        "/",
        "NAS Name",
        PRIORITY_MDNS,
    );
    let ip_vs_name = deduplicate_records(&[by_ip.clone(), by_name.clone()]);
    assert_eq!(ip_vs_name.len(), 1);
    assert_eq!(ip_vs_name[0].uri, "smb://nas.local/");

    // Reverse priority: higher-priority IP-host without resolved_ips still conflicts with lower-priority hostname carrying that IP.
    let high_ip = fake_record(
        Scheme::Smb,
        "10.0.0.5",
        Vec::new(),
        445,
        "/",
        "High IP",
        PRIORITY_MDNS,
    );
    let low_name = fake_record(
        Scheme::Smb,
        "nas.local",
        vec![ip1],
        445,
        "/",
        "Low Name",
        PRIORITY_WSDD,
    );
    let cross_match = deduplicate_records(&[high_ip, low_name]);
    assert_eq!(cross_match.len(), 1);
    assert_eq!(cross_match[0].uri, "smb://10.0.0.5/");

    // Equal priority hostnames sharing an IP pick the lexicographically smaller URI deterministically.
    let alpha = fake_record(
        Scheme::Smb,
        "alpha.local",
        vec![ip1],
        445,
        "/",
        "Alpha",
        PRIORITY_MDNS,
    );
    let zeta = fake_record(
        Scheme::Smb,
        "zeta.local",
        vec![ip1],
        445,
        "/",
        "Zeta",
        PRIORITY_MDNS,
    );
    let tie = deduplicate_records(&[zeta, alpha]);
    assert_eq!(tie.len(), 1);
    assert_eq!(tie[0].uri, "smb://alpha.local/");

    // Transitive merge across [ip1], [ip1, ip2], [ip2] relies on combining IPs during deduplication.
    let first = fake_record(
        Scheme::Smb,
        "a-first.local",
        vec![ip1],
        445,
        "/",
        "First",
        PRIORITY_MDNS,
    );
    let bridge = fake_record(
        Scheme::Smb,
        "b-bridge.local",
        vec![ip1, ip2],
        445,
        "/",
        "Bridge",
        PRIORITY_WSDD,
    );
    let third = fake_record(
        Scheme::Smb,
        "c-third.local",
        vec![ip2],
        445,
        "/",
        "Third",
        PRIORITY_WSDD,
    );
    let transitive = deduplicate_records(&[first, bridge, third]);
    assert_eq!(transitive.len(), 1);
    assert_eq!(transitive[0].uri, "smb://a-first.local/");
}

#[test]
fn discovery_hub_isolates_hosts_and_enforces_mdns_generations() {
    let changes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&changes);
    let hub = DiscoveryHub::new(Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    }));

    let gen_id = hub.seed_lease_for_test(":1.10");
    let _ = hub.seed_lease_for_test(":1.20");
    assert_eq!(hub.lease_count(), 2);

    let ip_nas = IpAddr::V4(Ipv4Addr::new(192, 168, 2, 10));
    let ip_other = IpAddr::V4(Ipv4Addr::new(192, 168, 2, 20));
    hub.upsert_mdns(
        gen_id,
        "nas._smb._tcp.local.".to_owned(),
        fake_record(
            Scheme::Smb,
            "nas.local",
            vec![ip_nas],
            445,
            "/",
            "NAS",
            PRIORITY_MDNS,
        ),
    );
    hub.upsert_mdns(
        gen_id,
        "other._smb._tcp.local.".to_owned(),
        fake_record(
            Scheme::Smb,
            "other.local",
            vec![ip_other],
            445,
            "/",
            "Other",
            PRIORITY_MDNS,
        ),
    );
    hub.upsert_mdns(
        gen_id.wrapping_sub(1),
        "stale._smb._tcp.local.".to_owned(),
        fake_record(
            Scheme::Smb,
            "stale.local",
            vec![IpAddr::V4(Ipv4Addr::new(192, 168, 2, 99))],
            445,
            "/",
            "Stale",
            PRIORITY_MDNS,
        ),
    );
    assert_eq!(hub.list().len(), 2);
    assert_eq!(hub.resolved_ips_for_host("nas.local"), vec![ip_nas]);
    assert_eq!(hub.resolved_ips_for_host("other.local"), vec![ip_other]);

    let before_remove = changes.load(Ordering::Relaxed);
    hub.remove_mdns(gen_id.wrapping_sub(1), "other._smb._tcp.local.");
    assert_eq!(hub.list().len(), 2);
    assert_eq!(changes.load(Ordering::Relaxed), before_remove);

    hub.remove_mdns(gen_id, "nonexistent._smb._tcp.local.");
    assert_eq!(changes.load(Ordering::Relaxed), before_remove);

    hub.remove_mdns(gen_id, "other._smb._tcp.local.");
    assert_eq!(hub.list().len(), 1);
    assert_eq!(changes.load(Ordering::Relaxed), before_remove + 1);

    assert_eq!(hub.release_vanished(":1.10"), 1);
    assert_eq!(hub.lease_count(), 1);
    assert_eq!(hub.release_vanished(":1.20"), 0);
    assert_eq!(hub.lease_count(), 0);
}

#[test]
fn discovery_hub_caps_host_ip_cache_without_evicting_updates() {
    let hub = DiscoveryHub::new(Arc::new(|| {}));
    let v6: IpAddr = "fd00::12".parse().expect("ipv6");
    let v4 = IpAddr::V4(Ipv4Addr::new(10, 10, 0, 12));
    hub.cache_host_ips("", &[v4]);
    hub.cache_host_ips("   .", &[v4]);
    assert_eq!(hub.resolved_ips_for_host(""), Vec::<IpAddr>::new());
    assert_eq!(hub.resolved_ips_for_host("   ."), Vec::<IpAddr>::new());
    hub.cache_host_ips("cached.local", &[v6, v4]);
    assert_eq!(hub.resolved_ips_for_host("cached.local"), vec![v4, v6]);

    let bounded_hub = DiscoveryHub::new(Arc::new(|| {}));
    for idx in 0..256_u16 {
        let host = format!("host-{idx:03}.local");
        let ip = IpAddr::V4(Ipv4Addr::new(10, 20, (idx / 256) as u8, (idx % 256) as u8));
        bounded_hub.cache_host_ips(&host, &[ip]);
    }
    let count_present = |limit: u16| -> usize {
        (0..limit)
            .filter(|idx| {
                !bounded_hub
                    .resolved_ips_for_host(&format!("host-{idx:03}.local"))
                    .is_empty()
            })
            .count()
    };
    assert_eq!(count_present(256), 256);

    bounded_hub.cache_host_ips("host-000.local", &[IpAddr::V4(Ipv4Addr::new(10, 21, 0, 1))]);
    assert_eq!(
        count_present(256),
        256,
        "updating an existing host must not evict another entry"
    );

    bounded_hub.cache_host_ips("host-256.local", &[IpAddr::V4(Ipv4Addr::new(10, 21, 0, 2))]);
    assert_eq!(
        count_present(257),
        256,
        "inserting past MAX_CACHED_HOSTS must evict one entry"
    );
}

#[test]
fn activity_snapshot_is_idle_only_when_all_counters_are_zero() {
    assert!(
        ActivitySnapshot {
            active_mounts: 0,
            discovery_leases: 0,
            in_flight_ops: 0,
        }
        .is_idle()
    );
    for busy in [
        ActivitySnapshot {
            active_mounts: 1,
            discovery_leases: 0,
            in_flight_ops: 0,
        },
        ActivitySnapshot {
            active_mounts: 0,
            discovery_leases: 1,
            in_flight_ops: 0,
        },
        ActivitySnapshot {
            active_mounts: 0,
            discovery_leases: 0,
            in_flight_ops: 1,
        },
        ActivitySnapshot {
            active_mounts: 1,
            discovery_leases: 1,
            in_flight_ops: 1,
        },
    ] {
        assert!(!busy.is_idle(), "expected non-idle snapshot: {busy:?}");
    }
}
