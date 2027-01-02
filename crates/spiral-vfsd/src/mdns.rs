use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mdns_sd::{
    HostnameResolutionEvent, Receiver, ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent,
    instance_name_unescaped,
};
use spiral_vfs_common::{DiscoveredEntry, RemoteUri, Scheme};
use tracing::{debug, warn};

use crate::discovery::{DiscoveryHub, DiscoveryRecord, PRIORITY_MDNS};
use crate::wsdd::is_allowed_lan_ip;

const RECV_POLL_TIMEOUT: Duration = Duration::from_millis(250);

const SERVICE_TYPES: [(&str, Scheme); 5] = [
    ("_smb._tcp.local.", Scheme::Smb),
    ("_nfs._tcp.local.", Scheme::Nfs),
    ("_sftp-ssh._tcp.local.", Scheme::Sftp),
    ("_webdav._tcp.local.", Scheme::Dav),
    ("_webdavs._tcp.local.", Scheme::Davs),
];

pub struct MdnsBrowser {
    daemon: ServiceDaemon,
    threads: Vec<JoinHandle<()>>,
}

impl MdnsBrowser {
    pub fn start(hub: &Arc<DiscoveryHub>, stop: &Arc<AtomicBool>, generation: u64) -> Option<Self> {
        let daemon = match ServiceDaemon::new() {
            Ok(daemon) => daemon,
            Err(err) => {
                warn!(%err, "failed to start mDNS service browser");
                return None;
            }
        };
        let mut threads = Vec::with_capacity(SERVICE_TYPES.len());
        for (service_type, scheme) in SERVICE_TYPES {
            let receiver = match daemon.browse(service_type) {
                Ok(rx) => rx,
                Err(err) => {
                    warn!(service_type, %err, "failed to browse mDNS service type");
                    continue;
                }
            };
            let hub_ref = Arc::clone(hub);
            let stop_ref = Arc::clone(stop);
            if let Ok(handle) = thread::Builder::new()
                .name(format!("vfsd-mdns-{}", scheme.as_str()))
                .spawn(move || pump_events(scheme, &receiver, &hub_ref, &stop_ref, generation))
            {
                threads.push(handle);
            }
        }
        Some(Self { daemon, threads })
    }

    pub fn stop(self) {
        for (service_type, _) in SERVICE_TYPES {
            if let Err(err) = self.daemon.stop_browse(service_type) {
                debug!(service_type, %err, "failed to stop mDNS browse");
            }
        }
        if let Err(err) = self.daemon.shutdown() {
            debug!(%err, "failed to shut down mDNS daemon");
        }
        for handle in self.threads {
            let _ = handle.join();
        }
    }
}

fn pump_events(
    scheme: Scheme,
    receiver: &Receiver<ServiceEvent>,
    hub: &DiscoveryHub,
    stop: &AtomicBool,
    generation: u64,
) {
    while !stop.load(Ordering::Relaxed) {
        match receiver.recv_timeout(RECV_POLL_TIMEOUT) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                if let Some(record) = record_from_resolved(scheme, &info) {
                    hub.upsert_mdns(generation, info.fullname, record);
                }
            }
            Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                hub.remove_mdns(generation, &fullname);
            }
            Ok(_) | Err(mdns_sd::RecvTimeoutError::Timeout) => {}
            Err(mdns_sd::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn record_from_resolved(scheme: Scheme, info: &ResolvedService) -> Option<DiscoveryRecord> {
    if !info.is_valid() || info.port == 0 {
        return None;
    }
    let resolved_ips = filter_lan_ips(&info.addresses);
    if resolved_ips.is_empty() {
        return None;
    }
    let raw_host = info.host.trim_end_matches('.');
    let raw_path = info
        .txt_properties
        .get_property_val_str("path")
        .unwrap_or("/");
    let uri = build_service_uri(scheme, raw_host, &resolved_ips, info.port, raw_path)?;
    let instance = instance_name_unescaped(&info.fullname);
    let display_name = if instance.is_empty() {
        uri.display_label()
    } else {
        instance
    };
    let entry = DiscoveredEntry {
        id: uri.mount_id(),
        uri: uri.as_str().to_owned(),
        display_name,
        icon_name: scheme.icon_name().to_owned(),
        protocol_tag: scheme.protocol_tag().to_owned(),
        is_removable: false,
        bus_device: String::new(),
    };
    Some(DiscoveryRecord {
        scheme,
        canonical_host: uri.host().to_owned(),
        resolved_ips,
        effective_port: uri.effective_port(),
        path: uri.path().to_owned(),
        entry,
        priority: PRIORITY_MDNS,
    })
}

fn build_service_uri(
    scheme: Scheme,
    host: &str,
    fallback_ips: &[IpAddr],
    port: u16,
    raw_path: &str,
) -> Option<RemoteUri> {
    let path = if raw_path.starts_with('/') {
        raw_path.to_owned()
    } else {
        format!("/{raw_path}")
    };
    if !host.is_empty()
        && let Some(parsed) = parse_host_port_path(scheme, host, port, &path)
    {
        return Some(parsed);
    }
    let preferred_ip = fallback_ips
        .iter()
        .copied()
        .find(IpAddr::is_ipv4)
        .or_else(|| fallback_ips.first().copied())?;
    parse_host_port_path(scheme, &preferred_ip.to_string(), port, &path)
}

fn parse_host_port_path(scheme: Scheme, host: &str, port: u16, path: &str) -> Option<RemoteUri> {
    let authority = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    RemoteUri::parse(&format!("{}://{authority}{path}", scheme.as_str())).ok()
}

pub fn is_mdns_hostname(host: &str) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.parse::<IpAddr>().is_ok() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower
        .strip_suffix(".local")
        .is_some_and(|prefix| !prefix.is_empty() && !prefix.ends_with('.'))
}

pub fn resolve_local_hostname(host: &str, timeout: Duration) -> Vec<IpAddr> {
    if !is_mdns_hostname(host) {
        return Vec::new();
    }
    let fqdn = format!("{}.", host.trim().trim_end_matches('.'));
    let daemon = match ServiceDaemon::new() {
        Ok(daemon) => daemon,
        Err(err) => {
            debug!(host, %err, "failed to start mDNS daemon for hostname lookup");
            return Vec::new();
        }
    };
    let timeout_ms = u64::try_from(timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let resolved = match daemon.resolve_hostname(&fqdn, Some(timeout_ms)) {
        Ok(receiver) => collect_hostname_addrs(&receiver, timeout),
        Err(err) => {
            debug!(host, %err, "failed to query mDNS hostname");
            Vec::new()
        }
    };
    let _ = daemon.stop_resolve_hostname(&fqdn);
    let _ = daemon.shutdown();
    resolved
}

fn collect_hostname_addrs(
    receiver: &Receiver<HostnameResolutionEvent>,
    timeout: Duration,
) -> Vec<IpAddr> {
    let deadline = Instant::now() + timeout;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        if remaining.is_zero() {
            break;
        }
        match receiver.recv_timeout(remaining.min(RECV_POLL_TIMEOUT)) {
            Ok(HostnameResolutionEvent::AddressesFound(_, addrs)) => {
                let ips = filter_lan_ips(&addrs);
                if !ips.is_empty() {
                    return ips;
                }
            }
            Ok(
                HostnameResolutionEvent::SearchTimeout(_)
                | HostnameResolutionEvent::SearchStopped(_),
            )
            | Err(mdns_sd::RecvTimeoutError::Disconnected) => break,
            Ok(_) | Err(mdns_sd::RecvTimeoutError::Timeout) => {}
        }
    }
    Vec::new()
}

fn filter_lan_ips<'a>(addrs: impl IntoIterator<Item = &'a ScopedIp>) -> Vec<IpAddr> {
    addrs
        .into_iter()
        .map(ScopedIp::to_ip_addr)
        .filter(|&ip| is_allowed_lan_ip(ip))
        .collect()
}

#[cfg(test)]
mod tests;
