use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use spiral_vfs_common::{DiscoveredEntry, Scheme};

use crate::mdns::MdnsBrowser;
use crate::wsdd::WsddBrowser;

pub const PRIORITY_WSDD: u8 = 1;
pub const PRIORITY_MDNS: u8 = 2;
pub const PRIORITY_USB: u8 = 3;
// Bounds cached LAN hostname-to-IP mappings retained across discovery lease lifetimes.
const MAX_CACHED_HOSTS: usize = 256;

#[derive(Debug, Default)]
pub struct LeaseTracker {
    holders: HashSet<String>,
}

impl LeaseTracker {
    pub fn acquire(&mut self, sender: &str) -> bool {
        let was_empty = self.holders.is_empty();
        self.holders.insert(sender.to_owned());
        was_empty && !self.holders.is_empty()
    }

    pub fn release(&mut self, sender: &str) -> bool {
        self.holders.remove(sender) && self.holders.is_empty()
    }

    pub fn len(&self) -> usize {
        self.holders.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryRecord {
    pub scheme: Scheme,
    pub canonical_host: String,
    pub resolved_ips: Vec<IpAddr>,
    pub effective_port: Option<u16>,
    pub path: String,
    pub entry: DiscoveredEntry,
    pub priority: u8,
}

impl DiscoveryRecord {
    fn conflicts_with(&self, other: &Self) -> bool {
        if self.scheme != other.scheme
            || self.effective_port != other.effective_port
            || self.path != other.path
        {
            return false;
        }
        if self.canonical_host == other.canonical_host {
            return true;
        }
        self.resolved_ips
            .iter()
            .any(|ip| other.resolved_ips.contains(ip))
            || host_matches_ip(&self.canonical_host, &other.resolved_ips)
            || host_matches_ip(&other.canonical_host, &self.resolved_ips)
    }

    fn outranks(&self, other: &Self) -> bool {
        if self.priority != other.priority {
            return self.priority > other.priority;
        }
        let self_is_ip = self.canonical_host.parse::<IpAddr>().is_ok();
        let other_is_ip = other.canonical_host.parse::<IpAddr>().is_ok();
        if self_is_ip != other_is_ip {
            return !self_is_ip;
        }
        self.entry.uri < other.entry.uri
    }
}

fn host_matches_ip(host: &str, ips: &[IpAddr]) -> bool {
    host.parse::<IpAddr>().is_ok_and(|addr| ips.contains(&addr))
}

pub fn deduplicate_records(records: &[DiscoveryRecord]) -> Vec<DiscoveredEntry> {
    let mut ordered: Vec<&DiscoveryRecord> = records.iter().collect();
    ordered.sort_by(|left, right| {
        right
            .priority
            .cmp(&left.priority)
            .then_with(|| left.entry.uri.cmp(&right.entry.uri))
    });
    let mut merged: Vec<DiscoveryRecord> = Vec::new();
    for candidate in ordered {
        if let Some(existing) = merged
            .iter_mut()
            .find(|item| item.conflicts_with(candidate))
        {
            let mut combined_ips = existing.resolved_ips.clone();
            for &ip in &candidate.resolved_ips {
                if !combined_ips.contains(&ip) {
                    combined_ips.push(ip);
                }
            }
            if candidate.outranks(existing) {
                *existing = candidate.clone();
            }
            existing.resolved_ips = combined_ips;
        } else {
            merged.push(candidate.clone());
        }
    }
    let mut entries: Vec<DiscoveredEntry> = merged.into_iter().map(|item| item.entry).collect();
    entries.sort_by(|left, right| {
        left.is_removable
            .cmp(&right.is_removable)
            .then_with(|| {
                left.display_name
                    .to_ascii_lowercase()
                    .cmp(&right.display_name.to_ascii_lowercase())
            })
            .then_with(|| left.uri.cmp(&right.uri))
    });
    entries
}

struct LanHandle {
    stop: Arc<AtomicBool>,
    mdns: Option<MdnsBrowser>,
    wsdd: WsddBrowser,
}

impl LanHandle {
    fn signal_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.wsdd.signal_stop();
    }

    fn shutdown(self) {
        self.signal_stop();
        if let Some(mdns) = self.mdns {
            mdns.stop();
        }
        self.wsdd.stop();
    }
}

fn shutdown_lan_detached(lan: LanHandle) {
    lan.signal_stop();
    if thread::Builder::new()
        .name("vfsd-lan-stop".to_owned())
        .spawn(move || lan.shutdown())
        .is_err()
    {
        tracing::warn!("failed to spawn discovery shutdown thread");
    }
}

#[derive(Default)]
struct DiscoveryState {
    leases: LeaseTracker,
    lan_generation: u64,
    mdns: HashMap<String, DiscoveryRecord>,
    wsdd: HashMap<String, DiscoveryRecord>,
    mtp: HashMap<String, DiscoveryRecord>,
    recent_hosts: HashMap<String, Vec<IpAddr>>,
    snapshot: Vec<DiscoveredEntry>,
    lan: Option<LanHandle>,
}

type ChangeHook = Arc<dyn Fn() + Send + Sync>;

pub struct DiscoveryHub {
    state: Mutex<DiscoveryState>,
    on_change: ChangeHook,
}

impl DiscoveryHub {
    pub fn new(on_change: ChangeHook) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(DiscoveryState::default()),
            on_change,
        })
    }

    pub fn start_lease(self: &Arc<Self>, sender: &str) -> usize {
        let (start_gen, count) = {
            let mut state = self.lock_state();
            let started = state.leases.acquire(sender);
            let generation = if started {
                state.lan_generation = state.lan_generation.wrapping_add(1);
                Some(state.lan_generation)
            } else {
                None
            };
            (generation, state.leases.len())
        };
        if let Some(generation) = start_gen {
            self.activate_lan(generation);
        }
        count
    }

    pub fn stop_lease(&self, sender: &str) -> usize {
        let (handle, changed, count) = {
            let mut state = self.lock_state();
            let stopped = state.leases.release(sender);
            let handle = if stopped {
                state.lan_generation = state.lan_generation.wrapping_add(1);
                state.mdns.clear();
                state.wsdd.clear();
                state.lan.take()
            } else {
                None
            };
            if let Some(lan) = handle.as_ref() {
                lan.signal_stop();
            }
            let changed = stopped && refresh_snapshot(&mut state);
            (handle, changed, state.leases.len())
        };
        if let Some(lan) = handle {
            shutdown_lan_detached(lan);
        }
        if changed {
            (self.on_change)();
        }
        count
    }

    pub fn release_vanished(&self, name: &str) -> usize {
        self.stop_lease(name)
    }

    pub fn lease_count(&self) -> usize {
        self.lock_state().leases.len()
    }

    pub fn list(&self) -> Vec<DiscoveredEntry> {
        self.lock_state().snapshot.clone()
    }

    pub fn cache_host_ips(&self, host: &str, ips: &[IpAddr]) {
        let mut state = self.lock_state();
        record_host_ips(&mut state.recent_hosts, host, ips);
    }

    pub fn resolved_ips_for_host(&self, host: &str) -> Vec<IpAddr> {
        let Some(key) = normalize_host_key(host) else {
            return Vec::new();
        };
        let state = self.lock_state();
        let mut collected = Vec::new();
        for record in state.mdns.values().chain(state.wsdd.values()) {
            if normalize_host_key(&record.canonical_host).as_deref() == Some(key.as_str()) {
                merge_ordered_ips(&mut collected, &record.resolved_ips);
            }
        }
        if let Some(cached) = state.recent_hosts.get(&key) {
            merge_ordered_ips(&mut collected, cached);
        }
        collected
    }

    pub fn upsert_mdns(&self, generation: u64, key: String, record: DiscoveryRecord) {
        let changed = {
            let mut state = self.lock_state();
            if state.leases.len() == 0 || state.lan_generation != generation {
                return;
            }
            record_host_ips(
                &mut state.recent_hosts,
                &record.canonical_host,
                &record.resolved_ips,
            );
            state.mdns.insert(key, record);
            refresh_snapshot(&mut state)
        };
        if changed {
            (self.on_change)();
        }
    }

    pub fn remove_mdns(&self, generation: u64, key: &str) {
        let changed = {
            let mut state = self.lock_state();
            state.lan_generation == generation
                && state.mdns.remove(key).is_some()
                && refresh_snapshot(&mut state)
        };
        if changed {
            (self.on_change)();
        }
    }

    pub fn upsert_wsdd(&self, generation: u64, key: String, record: DiscoveryRecord) {
        let changed = {
            let mut state = self.lock_state();
            if state.leases.len() == 0 || state.lan_generation != generation {
                return;
            }
            record_host_ips(
                &mut state.recent_hosts,
                &record.canonical_host,
                &record.resolved_ips,
            );
            state.wsdd.insert(key, record);
            refresh_snapshot(&mut state)
        };
        if changed {
            (self.on_change)();
        }
    }

    pub fn retain_wsdd(&self, generation: u64, active_keys: &HashSet<String>) {
        let changed = {
            let mut state = self.lock_state();
            if state.leases.len() == 0 || state.lan_generation != generation {
                return;
            }
            let before = state.wsdd.len();
            state.wsdd.retain(|key, _| active_keys.contains(key));
            state.wsdd.len() != before && refresh_snapshot(&mut state)
        };
        if changed {
            (self.on_change)();
        }
    }

    #[cfg(test)]
    pub fn seed_lease_for_test(&self, sender: &str) -> u64 {
        let mut state = self.lock_state();
        if state.leases.acquire(sender) {
            state.lan_generation = state.lan_generation.wrapping_add(1);
        }
        state.lan_generation
    }

    pub fn replace_mtp(&self, devices: HashMap<String, DiscoveryRecord>) {
        let changed = {
            let mut state = self.lock_state();
            state.mtp = devices;
            refresh_snapshot(&mut state)
        };
        if changed {
            (self.on_change)();
        }
    }

    pub fn shutdown(&self) {
        let handle = {
            let mut state = self.lock_state();
            state.lan_generation = state.lan_generation.wrapping_add(1);
            state.lan.take()
        };
        if let Some(lan) = handle {
            lan.shutdown();
        }
    }

    fn activate_lan(self: &Arc<Self>, generation: u64) {
        let stop = Arc::new(AtomicBool::new(false));
        let mdns = MdnsBrowser::start(self, &stop, generation);
        let wsdd = WsddBrowser::start(Arc::clone(self), Arc::clone(&stop), generation);
        let candidate = LanHandle { stop, mdns, wsdd };
        let discard = {
            let mut state = self.lock_state();
            if state.leases.len() == 0 || state.lan_generation != generation || state.lan.is_some()
            {
                Some(candidate)
            } else {
                state.lan = Some(candidate);
                None
            }
        };
        if let Some(unused) = discard {
            shutdown_lan_detached(unused);
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, DiscoveryState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn refresh_snapshot(state: &mut DiscoveryState) -> bool {
    let mut all = Vec::with_capacity(state.mdns.len() + state.wsdd.len() + state.mtp.len());
    all.extend(state.mdns.values().cloned());
    all.extend(state.wsdd.values().cloned());
    all.extend(state.mtp.values().cloned());
    let next = deduplicate_records(&all);
    if next == state.snapshot {
        return false;
    }
    state.snapshot = next;
    true
}

fn normalize_host_key(host: &str) -> Option<String> {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.parse::<IpAddr>().is_ok() {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn merge_ordered_ips(target: &mut Vec<IpAddr>, ips: &[IpAddr]) {
    for ip in ips
        .iter()
        .copied()
        .filter(IpAddr::is_ipv4)
        .chain(ips.iter().copied().filter(IpAddr::is_ipv6))
    {
        if !target.contains(&ip) {
            target.push(ip);
        }
    }
}

fn record_host_ips(cache: &mut HashMap<String, Vec<IpAddr>>, host: &str, ips: &[IpAddr]) {
    if ips.is_empty() {
        return;
    }
    let Some(key) = normalize_host_key(host) else {
        return;
    };
    let mut ordered = Vec::with_capacity(ips.len());
    merge_ordered_ips(&mut ordered, ips);
    if !cache.contains_key(&key)
        && cache.len() >= MAX_CACHED_HOSTS
        && let Some(evict) = cache.keys().next().cloned()
    {
        cache.remove(&evict);
    }
    cache.insert(key, ordered);
}
