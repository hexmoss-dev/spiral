use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use mdns_sd::{ScopedIp, ServiceInfo};
use spiral_vfs_common::Scheme;

use super::{filter_lan_ips, record_from_resolved};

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
