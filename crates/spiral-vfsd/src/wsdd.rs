use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, ToSocketAddrs, UdpSocket,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use roxmltree::{Document, Node, ParsingOptions};
use rustix::net::sockopt;
use rustls::crypto::ring;
use spiral_vfs_common::{DiscoveredEntry, RemoteUri, Scheme};
use tracing::debug;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use url::{Host, Url};

use crate::discovery::{DiscoveryHub, DiscoveryRecord, PRIORITY_WSDD};

pub const MAX_MEX_BODY_BYTES: usize = 256 * 1024;
pub const MAX_XADDRS_PER_MATCH: usize = 8;
const WSDD_PORT: u16 = 3702;
const WSDD_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const WSDD_MULTICAST_V6: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0x000c);
const MAX_CONCURRENT_MEX: usize = 16;
const MAX_RESOLVED_ADDRS: usize = 16;
const MAX_ENDPOINTS_PER_CYCLE: usize = 128;
const MAX_DATAGRAM_BYTES: usize = 65_535;
const MEX_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_LISTEN_WINDOW: Duration = Duration::from_secs(3);
const REPROBE_INTERVAL: Duration = Duration::from_secs(30);
const SOCKET_POLL_TIMEOUT: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeMatch {
    pub endpoint_id: String,
    pub xaddrs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedXAddr {
    pub url: String,
    pub host: String,
    pub addrs: Vec<SocketAddr>,
}

#[derive(Debug, Default)]
struct ActiveInterfaces {
    ipv4: Vec<Ipv4Addr>,
    ipv6_indices: Vec<u32>,
}

struct MexSemaphore {
    active: Mutex<usize>,
    ready: Condvar,
}

impl MexSemaphore {
    const fn new() -> Self {
        Self {
            active: Mutex::new(0),
            ready: Condvar::new(),
        }
    }

    fn acquire(self: &Arc<Self>, stop: &AtomicBool) -> Option<MexPermit> {
        let mut guard = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while *guard >= MAX_CONCURRENT_MEX && !stop.load(Ordering::Relaxed) {
            guard = self
                .ready
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        *guard += 1;
        Some(MexPermit {
            semaphore: Arc::clone(self),
        })
    }

    fn notify_all(&self) {
        let _guard = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.ready.notify_all();
    }
}

struct MexPermit {
    semaphore: Arc<MexSemaphore>,
}

impl Drop for MexPermit {
    fn drop(&mut self) {
        let mut guard = self
            .semaphore
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = guard.saturating_sub(1);
        self.semaphore.ready.notify_one();
    }
}

#[derive(Debug)]
struct PinnedResolver {
    addrs: Vec<SocketAddr>,
}

impl Resolver for PinnedResolver {
    fn resolve(
        &self,
        _uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut resolved = self.empty();
        for addr in self.addrs.iter().copied().take(MAX_RESOLVED_ADDRS) {
            resolved.push(addr);
        }
        if resolved.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(resolved)
    }
}

#[derive(Clone)]
struct ProbeContext {
    hub: Arc<DiscoveryHub>,
    stop: Arc<AtomicBool>,
    semaphore: Arc<MexSemaphore>,
    generation: u64,
    cycle_keys: Arc<Mutex<HashSet<String>>>,
}

pub struct WsddBrowser {
    semaphore: Arc<MexSemaphore>,
    thread: Option<JoinHandle<()>>,
}

impl WsddBrowser {
    pub fn start(hub: Arc<DiscoveryHub>, stop: Arc<AtomicBool>, generation: u64) -> Self {
        let semaphore = Arc::new(MexSemaphore::new());
        let sem_ref = Arc::clone(&semaphore);
        let thread = thread::Builder::new()
            .name("vfsd-wsdd".to_owned())
            .spawn(move || run_probe_loop(&hub, &stop, &sem_ref, generation))
            .ok();
        Self { semaphore, thread }
    }

    pub fn signal_stop(&self) {
        self.semaphore.notify_all();
    }

    pub fn stop(self) {
        self.signal_stop();
        if let Some(handle) = self.thread {
            let _ = handle.join();
        }
    }
}

fn run_probe_loop(
    hub: &Arc<DiscoveryHub>,
    stop: &Arc<AtomicBool>,
    semaphore: &Arc<MexSemaphore>,
    generation: u64,
) {
    while !stop.load(Ordering::Relaxed) {
        let ctx = ProbeContext {
            hub: Arc::clone(hub),
            stop: Arc::clone(stop),
            semaphore: Arc::clone(semaphore),
            generation,
            cycle_keys: Arc::new(Mutex::new(HashSet::new())),
        };
        run_probe_cycle(&ctx);
        let pause_until = Instant::now() + REPROBE_INTERVAL;
        while !stop.load(Ordering::Relaxed) && Instant::now() < pause_until {
            thread::sleep(SOCKET_POLL_TIMEOUT);
        }
    }
}

fn run_probe_cycle(ctx: &ProbeContext) {
    let probe = build_probe_envelope(&random_uuid_v4());
    let interfaces = enumerate_interfaces();
    let mut sockets = open_v4_sockets(&interfaces.ipv4, probe.as_bytes());
    sockets.extend(open_v6_sockets(&interfaces.ipv6_indices, probe.as_bytes()));
    let mut seen = HashSet::new();
    let mut workers = Vec::new();
    let deadline = Instant::now() + PROBE_LISTEN_WINDOW;
    let mut buf = vec![0_u8; MAX_DATAGRAM_BYTES];

    while !ctx.stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        for socket in &sockets {
            if ctx.stop.load(Ordering::Relaxed) {
                break;
            }
            let Ok((len, peer)) = socket.recv_from(&mut buf) else {
                continue;
            };
            let Ok(xml) = std::str::from_utf8(&buf[..len]) else {
                continue;
            };
            let scope_id = match peer {
                SocketAddr::V6(v6) => v6.scope_id(),
                SocketAddr::V4(_) => 0,
            };
            dispatch_matches(xml, scope_id, &mut seen, &mut workers, ctx);
        }
    }
    for worker in workers {
        if ctx.stop.load(Ordering::Relaxed) {
            return;
        }
        let _ = worker.join();
    }
    if !ctx.stop.load(Ordering::Relaxed) {
        let active_keys = ctx
            .cycle_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        ctx.hub.retain_wsdd(ctx.generation, &active_keys);
    }
}

fn dispatch_matches(
    xml: &str,
    scope_id: u32,
    seen: &mut HashSet<String>,
    workers: &mut Vec<JoinHandle<()>>,
    ctx: &ProbeContext,
) {
    for entry in parse_probe_matches(xml) {
        if ctx.stop.load(Ordering::Relaxed) || seen.len() >= MAX_ENDPOINTS_PER_CYCLE {
            break;
        }
        if !seen.insert(entry.endpoint_id.clone()) {
            continue;
        }
        let worker_ctx = ctx.clone();
        let key = entry.endpoint_id;
        let xaddrs = entry.xaddrs;
        if let Ok(handle) = thread::Builder::new()
            .name("vfsd-wsdd-mex".to_owned())
            .spawn(move || resolve_and_record(&worker_ctx, key, &xaddrs, scope_id))
        {
            workers.push(handle);
        }
    }
}

fn resolve_and_record(ctx: &ProbeContext, key: String, xaddrs: &[String], scope_id: u32) {
    let Some(_permit) = ctx.semaphore.acquire(&ctx.stop) else {
        return;
    };
    let Some(target) = xaddrs.iter().take(MAX_XADDRS_PER_MATCH).find_map(|raw| {
        if ctx.stop.load(Ordering::Relaxed) {
            return None;
        }
        validate_xaddr(raw, scope_id, system_resolve)
    }) else {
        return;
    };
    if ctx.stop.load(Ordering::Relaxed) {
        return;
    }
    let name = fetch_computer_name(&target, &key);
    if !ctx.stop.load(Ordering::Relaxed)
        && let Some(record) = build_wsdd_record(&target, name.as_deref())
    {
        ctx.cycle_keys
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.clone());
        ctx.hub.upsert_wsdd(ctx.generation, key, record);
    }
}

fn open_v4_sockets(addrs: &[Ipv4Addr], payload: &[u8]) -> Vec<UdpSocket> {
    let target = SocketAddrV4::new(WSDD_MULTICAST_V4, WSDD_PORT);
    addrs
        .iter()
        .filter_map(|&iface_ip| {
            let socket = UdpSocket::bind(SocketAddrV4::new(iface_ip, 0)).ok()?;
            let _ = sockopt::set_ip_multicast_if(&socket, &iface_ip);
            let _ = socket.set_multicast_ttl_v4(4);
            socket.set_read_timeout(Some(SOCKET_POLL_TIMEOUT)).ok()?;
            socket.send_to(payload, target).ok()?;
            Some(socket)
        })
        .collect()
}

fn open_v6_sockets(indices: &[u32], payload: &[u8]) -> Vec<UdpSocket> {
    indices
        .iter()
        .filter_map(|&index| {
            let socket = UdpSocket::bind(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, 0, 0, 0)).ok()?;
            let _ = sockopt::set_ipv6_multicast_if(&socket, index);
            let _ = sockopt::set_ipv6_multicast_hops(&socket, 4);
            socket.set_read_timeout(Some(SOCKET_POLL_TIMEOUT)).ok()?;
            let target = SocketAddrV6::new(WSDD_MULTICAST_V6, WSDD_PORT, 0, index);
            socket.send_to(payload, target).ok()?;
            Some(socket)
        })
        .collect()
}

#[expect(
    unsafe_code,
    reason = "POSIX getifaddrs/freeifaddrs enumerates active non-loopback interfaces for multicast probes"
)]
fn enumerate_interfaces() -> ActiveInterfaces {
    let mut result = ActiveInterfaces::default();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs writes a valid linked list head pointer on return code 0.
    if unsafe { libc::getifaddrs(&raw mut head) } != 0 || head.is_null() {
        return result;
    }
    let mut cursor = head;
    let mut seen_v6 = HashSet::new();
    while !cursor.is_null() {
        // SAFETY: cursor points to a node owned by the getifaddrs list until freeifaddrs below.
        let entry = unsafe { &*cursor };
        cursor = entry.ifa_next;
        collect_interface_entry(entry, &mut result, &mut seen_v6);
    }
    // SAFETY: head was returned by getifaddrs with exit status 0 and is freed exactly once.
    unsafe { libc::freeifaddrs(head) };
    result
}

#[expect(
    unsafe_code,
    reason = "reading typed sockaddr_in/if_nametoindex fields produced by getifaddrs"
)]
fn collect_interface_entry(
    entry: &libc::ifaddrs,
    out: &mut ActiveInterfaces,
    seen_v6: &mut HashSet<u32>,
) {
    let flags = entry.ifa_flags.cast_signed();
    let required = libc::IFF_UP | libc::IFF_MULTICAST;
    if (flags & required) != required
        || (flags & libc::IFF_LOOPBACK) != 0
        || entry.ifa_addr.is_null()
    {
        return;
    }
    // SAFETY: ifa_addr is non-null and initialized by the kernel with its address family.
    let family = i32::from(unsafe { (*entry.ifa_addr).sa_family });
    if family == libc::AF_INET {
        // SAFETY: sa_family == AF_INET guarantees readable sockaddr_in bytes; read_unaligned avoids alignment assumptions.
        let sockaddr = unsafe { entry.ifa_addr.cast::<libc::sockaddr_in>().read_unaligned() };
        let ip = Ipv4Addr::from(u32::from_be(sockaddr.sin_addr.s_addr));
        if !ip.is_loopback() && !out.ipv4.contains(&ip) {
            out.ipv4.push(ip);
        }
    } else if family == libc::AF_INET6 && !entry.ifa_name.is_null() {
        // SAFETY: ifa_name is a valid NUL-terminated C interface name string from getifaddrs.
        let index = unsafe { libc::if_nametoindex(entry.ifa_name) };
        if index != 0 && seen_v6.insert(index) {
            out.ipv6_indices.push(index);
        }
    }
}

pub fn is_allowed_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let head = v6.segments()[0];
            (head & 0xffc0) == 0xfe80 || (head & 0xfe00) == 0xfc00
        }
    }
}

pub fn validate_xaddr<F>(raw_url: &str, scope_id: u32, resolve: F) -> Option<ValidatedXAddr>
where
    F: FnOnce(&str, u16) -> io::Result<Vec<SocketAddr>>,
{
    let parsed = Url::parse(raw_url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let port = parsed.port_or_known_default()?;
    let (host, lookup_host) = match parsed.host()? {
        Host::Domain(domain) => (domain.to_ascii_lowercase(), domain.to_owned()),
        Host::Ipv4(v4) => {
            let text = v4.to_string();
            (text.clone(), text)
        }
        Host::Ipv6(v6) => {
            let text = v6.to_string();
            (text.clone(), text)
        }
    };
    let resolved = resolve(&lookup_host, port).ok()?;
    if resolved.is_empty() || !resolved.iter().all(|addr| is_allowed_lan_ip(addr.ip())) {
        return None;
    }
    let addrs = resolved
        .into_iter()
        .map(|addr| attach_link_local_scope(addr, scope_id))
        .collect();
    Some(ValidatedXAddr {
        url: parsed.into(),
        host,
        addrs,
    })
}

fn attach_link_local_scope(addr: SocketAddr, scope_id: u32) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) if v6.scope_id() == 0 && (v6.ip().segments()[0] & 0xffc0) == 0xfe80 => {
            SocketAddr::V6(SocketAddrV6::new(
                *v6.ip(),
                v6.port(),
                v6.flowinfo(),
                scope_id,
            ))
        }
        other => other,
    }
}

fn system_resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    (host, port).to_socket_addrs().map(Iterator::collect)
}

pub fn parse_probe_matches(xml: &str) -> Vec<ProbeMatch> {
    let options = ParsingOptions {
        allow_dtd: false,
        ..ParsingOptions::default()
    };
    let Ok(doc) = Document::parse_with_options(xml, options) else {
        return Vec::new();
    };
    doc.descendants()
        .filter(|node| node.is_element() && node.tag_name().name() == "ProbeMatch")
        .filter_map(|node| {
            let endpoint_id = child_text_recursive(node, "EndpointReference", "Address")?;
            let xaddrs_raw = direct_descendant_text(node, "XAddrs")?;
            let xaddrs: Vec<String> = xaddrs_raw
                .split_ascii_whitespace()
                .take(MAX_XADDRS_PER_MATCH)
                .map(str::to_owned)
                .collect();
            (!xaddrs.is_empty()).then_some(ProbeMatch {
                endpoint_id,
                xaddrs,
            })
        })
        .collect()
}

pub fn parse_mex_computer_name(xml: &str) -> Option<String> {
    let options = ParsingOptions {
        allow_dtd: false,
        ..ParsingOptions::default()
    };
    let doc = Document::parse_with_options(xml, options).ok()?;
    let root = doc.root();
    if let Some(computer) = direct_descendant_text(root, "Computer") {
        let host = computer.split('/').next().unwrap_or(&computer).trim();
        if !host.is_empty() {
            return Some(host.to_owned());
        }
    }
    direct_descendant_text(root, "FriendlyName")
}

pub fn read_capped_utf8<R: Read>(reader: R, limit: usize) -> Option<String> {
    let cap = u64::try_from(limit).ok()?.saturating_add(1);
    let mut buf = Vec::new();
    reader.take(cap).read_to_end(&mut buf).ok()?;
    if buf.len() > limit {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn fetch_computer_name(target: &ValidatedXAddr, endpoint_id: &str) -> Option<String> {
    #[expect(
        deprecated,
        reason = "workspace rustls enables ring as its sole crypto provider"
    )]
    let provider = Arc::new(ring::default_provider());
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(MEX_TIMEOUT))
        .max_redirects(0)
        .proxy(None)
        .tls_config(tls)
        .http_status_as_error(true)
        .build();
    let resolver = PinnedResolver {
        addrs: target.addrs.clone(),
    };
    let agent = ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        resolver,
    );
    let body = build_mex_envelope(&random_uuid_v4(), endpoint_id);
    let response = match agent
        .post(&target.url)
        .header("Content-Type", "application/soap+xml; charset=utf-8")
        .send(&body)
    {
        Ok(resp) => resp,
        Err(err) => {
            debug!(url = target.url, %err, "WS-Discovery metadata request failed");
            return None;
        }
    };
    let xml = read_capped_utf8(response.into_body().into_reader(), MAX_MEX_BODY_BYTES)?;
    parse_mex_computer_name(&xml)
}

fn build_wsdd_record(
    target: &ValidatedXAddr,
    computer_name: Option<&str>,
) -> Option<DiscoveryRecord> {
    let authority = if target.host.contains(':') {
        format!("[{}]", target.host)
    } else {
        target.host.clone()
    };
    let uri = RemoteUri::parse(&format!("smb://{authority}/")).ok()?;
    let display_name = computer_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&target.host)
        .to_owned();
    let entry = DiscoveredEntry {
        id: uri.mount_id(),
        uri: uri.as_str().to_owned(),
        display_name,
        icon_name: Scheme::Smb.icon_name().to_owned(),
        protocol_tag: Scheme::Smb.protocol_tag().to_owned(),
        is_removable: false,
        bus_device: String::new(),
    };
    Some(DiscoveryRecord {
        scheme: Scheme::Smb,
        canonical_host: uri.host().to_owned(),
        resolved_ips: target.addrs.iter().map(SocketAddr::ip).collect(),
        effective_port: uri.effective_port(),
        path: uri.path().to_owned(),
        entry,
        priority: PRIORITY_WSDD,
    })
}

fn child_text_recursive(root: Node<'_, '_>, container: &str, leaf: &str) -> Option<String> {
    let parent = root
        .descendants()
        .find(|node| node.is_element() && node.tag_name().name() == container)?;
    direct_descendant_text(parent, leaf)
}

fn direct_descendant_text(root: Node<'_, '_>, name: &str) -> Option<String> {
    root.descendants()
        .find(|node| node.is_element() && node.tag_name().name() == name)
        .and_then(|node| node.text())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn build_probe_envelope(message_id: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
        <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" \
        xmlns:wsa=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\" \
        xmlns:wsd=\"http://schemas.xmlsoap.org/ws/2005/04/discovery\" \
        xmlns:wsdp=\"http://schemas.xmlsoap.org/ws/2006/02/devprof\" \
        xmlns:pub=\"http://schemas.microsoft.com/windows/pub/2005/07\">\
        <soap:Header>\
        <wsa:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</wsa:To>\
        <wsa:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</wsa:Action>\
        <wsa:MessageID>urn:uuid:{message_id}</wsa:MessageID>\
        </soap:Header>\
        <soap:Body><wsd:Probe><wsd:Types>wsdp:Device pub:Computer</wsd:Types></wsd:Probe></soap:Body>\
        </soap:Envelope>"
    )
}

fn build_mex_envelope(message_id: &str, endpoint_id: &str) -> String {
    let escaped_to = escape_xml_text(endpoint_id);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
        <soap:Envelope xmlns:soap=\"http://www.w3.org/2003/05/soap-envelope\" \
        xmlns:wsa=\"http://schemas.xmlsoap.org/ws/2004/08/addressing\">\
        <soap:Header>\
        <wsa:To>{escaped_to}</wsa:To>\
        <wsa:Action>http://schemas.xmlsoap.org/ws/2004/09/transfer/Get</wsa:Action>\
        <wsa:MessageID>urn:uuid:{message_id}</wsa:MessageID>\
        <wsa:ReplyTo><wsa:Address>http://schemas.xmlsoap.org/ws/2004/08/addressing/role/anonymous</wsa:Address></wsa:ReplyTo>\
        </soap:Header>\
        <soap:Body/>\
        </soap:Envelope>"
    )
}

fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn random_uuid_v4() -> String {
    let mut bytes = [0_u8; 16];
    if let Ok(mut urandom) = File::open("/dev/urandom") {
        let _ = urandom.read_exact(&mut bytes);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}
