use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use mdns_sd::{ScopedIp, ServiceInfo};
use spiral_vfs_common::Scheme;

use super::{build_service_uri, filter_lan_ips, parse_host_port_path, record_from_resolved};

#[test]
fn filter_lan_ips_rejects_mapped_ipv4_loopback_unspecified_link_local_and_public() {
    let allowed: Vec<IpAddr> = vec![
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 4, 2)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 8, 1)),
        IpAddr::V6("fe80::1234".parse().expect("ipv6 link-local")),
        IpAddr::V6("fd00::50".parse().expect("ipv6 ula")),
    ];
    let rejected: Vec<IpAddr> = [
        "127.0.0.1",
        "::1",
        "0.0.0.0",
        "::",
        "224.0.0.251",
        "ff02::fb",
        "8.8.8.8",
        "100.64.0.1",
        "2606:4700:4700::1111",
        "::ffff:127.0.0.1",
        "::ffff:0.0.0.0",
        "::ffff:169.254.169.254",
        "::ffff:224.0.0.251",
        "::ffff:192.168.1.1",
    ]
    .into_iter()
    .map(|raw| raw.parse().expect("ip literal"))
    .collect();

    let candidates: Vec<ScopedIp> = rejected
        .into_iter()
        .chain(allowed.iter().copied())
        .map(ScopedIp::from)
        .collect();
    assert_eq!(filter_lan_ips(&candidates), allowed);

    let mapped_loopback: Ipv6Addr = "::ffff:127.0.0.1".parse().expect("mapped loopback");
    let spoofed = ServiceInfo::new(
        "_smb._tcp.local.",
        "Spoofed",
        "spoofed.local.",
        IpAddr::V6(mapped_loopback),
        445,
        None,
    )
    .expect("service info")
    .as_resolved_service();
    assert!(record_from_resolved(Scheme::Smb, &spoofed).is_none());
}

#[test]
fn filter_lan_ips_rejects_loopback_unspecified_and_multicast() {
    let lan_v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let lan_v6 = IpAddr::V6("fd00::50".parse().expect("ipv6"));
    let candidates: Vec<ScopedIp> = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)),
        IpAddr::V6("ff02::fb".parse().expect("multicast v6")),
        lan_v4,
        lan_v6,
    ]
    .into_iter()
    .map(ScopedIp::from)
    .collect();

    let filtered = filter_lan_ips(&candidates);
    assert_eq!(filtered, vec![lan_v4, lan_v6]);
}

#[test]
fn record_from_resolved_validates_port_validity_path_and_instance_name() {
    let lan_v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 10, 40));

    let valid = ServiceInfo::new(
        "_smb._tcp.local.",
        "Office.NAS",
        "nas.local.",
        lan_v4,
        445,
        &[("path", "media")][..],
    )
    .expect("service info")
    .as_resolved_service();
    let record = record_from_resolved(Scheme::Smb, &valid).expect("valid mDNS record");
    assert_eq!(record.canonical_host, "nas.local");
    assert_eq!(record.resolved_ips, vec![lan_v4]);
    assert_eq!(record.path, "/media");
    assert_eq!(record.entry.display_name, "Office.NAS");
    assert_eq!(record.entry.uri, "smb://nas.local/media");

    let zero_port = ServiceInfo::new(
        "_smb._tcp.local.",
        "ZeroPort",
        "nas.local.",
        lan_v4,
        0,
        None,
    )
    .expect("zero-port service info")
    .as_resolved_service();
    assert!(record_from_resolved(Scheme::Smb, &zero_port).is_none());

    let mut invalid_host = valid.clone();
    invalid_host.host.clear();
    assert!(record_from_resolved(Scheme::Smb, &invalid_host).is_none());

    let loopback_only = ServiceInfo::new(
        "_smb._tcp.local.",
        "Loopback",
        "loop.local.",
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        445,
        None,
    )
    .expect("loopback service info")
    .as_resolved_service();
    assert!(record_from_resolved(Scheme::Smb, &loopback_only).is_none());
}

#[test]
fn build_service_uri_prefers_hostname_and_falls_back_to_ipv4_or_bracketed_ipv6() {
    let v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 25));
    let v6 = IpAddr::V6("fd00::25".parse().expect("ipv6"));

    let with_host =
        build_service_uri(Scheme::Smb, "files.local", &[v6, v4], 445, "share").expect("host uri");
    assert_eq!(with_host.as_str(), "smb://files.local/share");

    let empty_host =
        build_service_uri(Scheme::Smb, "", &[v6, v4], 445, "/docs").expect("ipv4 fallback");
    assert_eq!(empty_host.as_str(), "smb://192.168.1.25/docs");

    let ipv6_only =
        build_service_uri(Scheme::Sftp, "", &[v6], 2222, "/home").expect("ipv6 fallback");
    assert_eq!(ipv6_only.as_str(), "sftp://[fd00::25]:2222/home");

    assert_eq!(
        parse_host_port_path(Scheme::Dav, "fd00::1", 8080, "/files")
            .expect("bracketed ipv6")
            .as_str(),
        "dav://[fd00::1]:8080/files"
    );
}
