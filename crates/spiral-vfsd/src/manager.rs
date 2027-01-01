pub(crate) mod dbus;
pub(crate) mod lifecycle;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use async_process::Child;
use futures_channel::oneshot;
use spiral_vfs_common::{
    BootstrapPayload, DiscoveredEntry, ExportEntry, MountInfo, MountRecord, OBJECT_PATH, RemoteUri,
    Scheme, WorkerMode, ensure_private_dir, process_start_ticks, write_mount_record,
};
use tracing::debug;
use zbus::Connection;
use zbus::fdo::DBusProxy;
use zbus::names::{BusName, OwnedUniqueName};
use zbus::object_server::SignalEmitter;
use zbus::{ObjectPath, OwnedObjectPath};

use self::dbus::{VfsManager, relay_prompt};
use self::lifecycle::{build_mount_info, empty_mount_record, parse_mountable_uri};
use crate::discovery::DiscoveryHub;
use crate::error::{SharedError, VfsdError};
use crate::mdns::{is_mdns_hostname, resolve_local_hostname};
use crate::proc_mount::{cleanup_mount_artifacts, is_record_process_alive, terminate_pid_instance};
use crate::secrets::{CredentialStore, SavedLookup};
use crate::worker_spawn::{
    BootstrapOutcome, BootstrapReport, abort_worker_child, reap_or_kill_child,
    resolve_worker_binary, run_bootstrap_session, spawn_worker_process,
};

const WORKER_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(45);
const EXPORTS_EXIT_GRACE: Duration = Duration::from_secs(1);
const MDNS_HOST_RESOLVE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct RuntimePaths {
    pub mount_root: PathBuf,
    pub state_dir: PathBuf,
    pub spool_root: PathBuf,
}

#[derive(Debug, Clone)]
struct ActiveMount {
    record: MountRecord,
    info: MountInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivitySnapshot {
    pub active_mounts: usize,
    pub discovery_leases: usize,
    pub in_flight_ops: usize,
}

impl ActivitySnapshot {
    pub const fn is_idle(self) -> bool {
        self.active_mounts == 0 && self.discovery_leases == 0 && self.in_flight_ops == 0
    }
}

/// Maximum concurrent active + in-flight remote mounts managed by `spiral-vfsd`.
pub(crate) const MAX_ACTIVE_MOUNTS: usize = 32;
/// Maximum concurrent `ListExports` worker processes spawned by `spiral-vfsd`.
pub(crate) const MAX_IN_FLIGHT_EXPORTS: usize = 8;

#[derive(Default)]
pub(crate) struct SupervisorState {
    mounts: HashMap<String, ActiveMount>,
    in_flight_mounts: HashMap<String, Vec<oneshot::Sender<Result<MountInfo, SharedError>>>>,
    unmounting: HashSet<String>,
    in_flight_ops: usize,
    in_flight_exports: usize,
    spawning_workers: HashMap<u32, u64>,
}

impl SupervisorState {
    pub(crate) fn begin_or_join_mount(
        &mut self,
        mount_id: &str,
    ) -> Result<(Option<MountRecord>, Option<MountWaiter>), SharedError> {
        if self.unmounting.contains(mount_id) {
            return Err(VfsdError::UnmountInProgress(mount_id.to_owned()).to_shared());
        }
        let mut stale = None;
        if let Some(active) = self.mounts.get(mount_id) {
            if is_record_process_alive(&active.record) {
                return Ok((None, Some(MountWaiter::Ready(active.info.clone()))));
            }
            stale = self.mounts.remove(mount_id).map(|entry| entry.record);
        }
        if let Some(waiters) = self.in_flight_mounts.get_mut(mount_id) {
            let (tx, rx) = oneshot::channel();
            waiters.push(tx);
            return Ok((stale, Some(MountWaiter::Pending(rx))));
        }
        if self.mounts.len() + self.in_flight_mounts.len() >= MAX_ACTIVE_MOUNTS {
            return Err(VfsdError::TooManyRequests("mount").to_shared());
        }
        self.in_flight_mounts
            .insert(mount_id.to_owned(), Vec::new());
        Ok((stale, None))
    }

    pub(crate) fn try_begin_export(&mut self) -> Result<(), VfsdError> {
        if self.in_flight_exports >= MAX_IN_FLIGHT_EXPORTS {
            return Err(VfsdError::TooManyRequests("export listing"));
        }
        self.in_flight_exports += 1;
        self.in_flight_ops += 1;
        Ok(())
    }

    pub(crate) fn finish_export(&mut self) {
        self.in_flight_exports = self.in_flight_exports.saturating_sub(1);
        self.in_flight_ops = self.in_flight_ops.saturating_sub(1);
    }

    pub(crate) fn remove_matching_mount(&mut self, record: &MountRecord) -> bool {
        let same_instance = self.mounts.get(&record.id).is_some_and(|active| {
            active.record.pid == record.pid && active.record.start_ticks == record.start_ticks
        });
        if same_instance {
            self.mounts.remove(&record.id);
        }
        same_instance
    }

    #[cfg(test)]
    pub(crate) fn insert_mount_for_test(&mut self, record: MountRecord, info: MountInfo) {
        self.mounts
            .insert(record.id.clone(), ActiveMount { record, info });
    }

    #[cfg(test)]
    pub(crate) fn mark_unmounting_for_test(&mut self, mount_id: &str) {
        self.unmounting.insert(mount_id.to_owned());
    }
}

type ActivityHook = Arc<dyn Fn(ActivitySnapshot) + Send + Sync>;
type SpawnHook = Arc<dyn Fn(Pin<Box<dyn Future<Output = ()> + Send + 'static>>) + Send + Sync>;

pub struct Supervisor {
    paths: RuntimePaths,
    connection: Connection,
    discovery: Arc<DiscoveryHub>,
    secrets: CredentialStore,
    state: Mutex<SupervisorState>,
    on_activity: ActivityHook,
    spawn_task: SpawnHook,
}

impl Supervisor {
    pub fn new(
        paths: RuntimePaths,
        connection: Connection,
        discovery: Arc<DiscoveryHub>,
        on_activity: ActivityHook,
        spawn_task: SpawnHook,
    ) -> Arc<Self> {
        Arc::new(Self {
            paths,
            connection,
            discovery,
            secrets: CredentialStore::new(),
            state: Mutex::new(SupervisorState::default()),
            on_activity,
            spawn_task,
        })
    }

    pub(super) fn spawn_background(&self, future: impl Future<Output = ()> + Send + 'static) {
        (self.spawn_task)(Box::pin(future));
    }

    pub fn activity_snapshot(&self) -> ActivitySnapshot {
        let guard = self.lock_state();
        ActivitySnapshot {
            active_mounts: guard.mounts.len(),
            discovery_leases: self.discovery.lease_count(),
            in_flight_ops: guard.in_flight_ops + guard.in_flight_mounts.len(),
        }
    }

    pub fn notify_activity(&self) {
        (self.on_activity)(self.activity_snapshot());
    }

    pub async fn shutdown(&self) {
        self.discovery.shutdown();
        let pending: Vec<(u32, u64)> = self.lock_state().spawning_workers.drain().collect();
        for (pid, start_ticks) in pending {
            terminate_pid_instance(pid, start_ticks, Duration::from_millis(500)).await;
        }
    }

    pub async fn mount(
        self: &Arc<Self>,
        raw_uri: &str,
        options: BTreeMap<String, String>,
        prompt_path: ObjectPath<'_>,
        sender: OwnedUniqueName,
    ) -> Result<MountInfo, SharedError> {
        let uri = parse_mountable_uri(raw_uri).map_err(|err| err.to_shared())?;
        let mount_id = uri.mount_id();
        let (stale, waiter) = self.begin_or_join_mount(&mount_id)?;
        if let Some(existing) = waiter {
            return existing.await_result().await;
        }
        let mut guard = MountFlightGuard::new(Arc::clone(self), mount_id);
        if let Some(dead_record) = stale {
            cleanup_mount_artifacts(
                &self.paths.mount_root,
                &self.paths.state_dir,
                &dead_record,
                false,
            )
            .await;
        }
        let outcome = self
            .execute_mount(uri, options, prompt_path.to_owned().into(), sender)
            .await
            .map_err(|err| err.to_shared());
        guard.finish(&outcome);
        if outcome.is_ok() {
            self.emit_changed().await;
        }
        outcome
    }

    pub fn list_mounts(&self) -> Vec<MountInfo> {
        let mut entries: Vec<MountInfo> = self
            .lock_state()
            .mounts
            .values()
            .map(|active| active.info.clone())
            .collect();
        entries.sort_by(|left, right| left.uri.cmp(&right.uri));
        entries
    }

    pub async fn list_exports(
        self: &Arc<Self>,
        raw_uri: &str,
        prompt_path: ObjectPath<'_>,
        sender: OwnedUniqueName,
    ) -> Result<Vec<ExportEntry>, VfsdError> {
        let parsed = RemoteUri::parse(raw_uri)?;
        if !matches!(parsed.scheme(), Scheme::Smb | Scheme::Nfs) {
            return Err(VfsdError::ExportsUnsupported {
                scheme: parsed.scheme().as_str(),
            });
        }
        let host_uri = parsed.host_only_uri();
        let _op_guard = ExportOpGuard::try_new(Arc::clone(self))?;
        let saved = self.secrets.lookup(&host_uri).await;
        let initial_user = saved.as_ref().map(|item| item.username.clone());
        let resolved_addrs = self.resolve_fallback_addrs(host_uri.host()).await;
        let payload = BootstrapPayload {
            uri: host_uri.clone(),
            mode: WorkerMode::ListExports,
            credentials: saved.map(|item| item.credentials.clone()),
            options: BTreeMap::new(),
            resolved_addrs,
        };
        let binary = resolve_worker_binary(host_uri.scheme().worker_binary());
        let (mut child, mut stream) = spawn_worker_process(&binary)?;
        let _spawn_guard = self.track_spawning(&child);
        let owned_path: OwnedObjectPath = prompt_path.to_owned().into();
        let conn = self.connection.clone();
        let report = run_bootstrap_session(&mut stream, payload, WORKER_HANDSHAKE_TIMEOUT, |req| {
            relay_prompt(conn.clone(), sender.clone(), owned_path.clone(), req)
        })
        .await;
        let report = match report {
            Ok(report) => {
                reap_or_kill_child(&mut child, EXPORTS_EXIT_GRACE).await;
                report
            }
            Err(err) => {
                abort_worker_child(&mut stream, &mut child).await;
                return Err(err);
            }
        };
        self.apply_credentials(&host_uri, initial_user.as_deref(), &report)
            .await;
        match report.outcome {
            BootstrapOutcome::Exports { entries } => Ok(entries),
            BootstrapOutcome::Ready { .. } => Err(VfsdError::UnexpectedMessage {
                stage: "list exports",
            }),
        }
    }

    pub async fn forget_credentials(&self, raw_uri: &str) -> Result<(), VfsdError> {
        let uri = RemoteUri::parse(raw_uri)?;
        self.secrets.forget(&uri).await;
        Ok(())
    }

    pub async fn start_discovery(&self, sender: &OwnedUniqueName) {
        self.discovery.start_lease(sender.as_str());
        // Drop the lease immediately if the caller disconnected before NameOwnerChanged arrived.
        let still_owned = match DBusProxy::new(&self.connection).await {
            Ok(proxy) => proxy
                .name_has_owner(BusName::from(sender.clone()))
                .await
                .unwrap_or(true),
            Err(_) => true,
        };
        if !still_owned {
            self.discovery.release_vanished(sender.as_str());
        }
        self.notify_activity();
    }

    pub fn stop_discovery(&self, sender: &OwnedUniqueName) {
        self.discovery.stop_lease(sender.as_str());
        self.notify_activity();
    }

    pub fn handle_name_lost(&self, name: &str) {
        self.discovery.release_vanished(name);
        self.notify_activity();
    }

    pub fn list_discovered(&self) -> Vec<DiscoveredEntry> {
        self.discovery.list()
    }

    fn begin_or_join_mount(
        &self,
        mount_id: &str,
    ) -> Result<(Option<MountRecord>, Option<MountWaiter>), SharedError> {
        let result = self.lock_state().begin_or_join_mount(mount_id)?;
        if result.1.is_none() {
            self.notify_activity();
        }
        Ok(result)
    }

    async fn execute_mount(
        self: &Arc<Self>,
        uri: RemoteUri,
        options: BTreeMap<String, String>,
        prompt_path: OwnedObjectPath,
        sender: OwnedUniqueName,
    ) -> Result<MountInfo, VfsdError> {
        let (mount_id, mount_path, control_socket, spool_dir) = self.prepare_mount_paths(&uri)?;
        let saved = self.lookup_initial_credentials(&uri, &options).await;
        let initial_user = saved.as_ref().map(|item| item.username.clone());
        let resolved_addrs = self.resolve_fallback_addrs(uri.host()).await;
        let payload = BootstrapPayload {
            uri: uri.clone(),
            mode: WorkerMode::Mount {
                mount_path: mount_path.clone(),
                control_socket: control_socket.clone(),
                spool_dir,
            },
            credentials: saved.map(|item| item.credentials.clone()),
            options,
            resolved_addrs,
        };
        let binary = resolve_worker_binary(uri.scheme().worker_binary());
        let (mut child, mut stream) = spawn_worker_process(&binary)?;
        let _spawn_guard = self.track_spawning(&child);
        let conn = self.connection.clone();
        let session =
            run_bootstrap_session(&mut stream, payload, WORKER_HANDSHAKE_TIMEOUT, |req| {
                relay_prompt(conn.clone(), sender.clone(), prompt_path.clone(), req)
            })
            .await;
        let report = match session {
            Ok(report) => report,
            Err(err) => {
                abort_worker_child(&mut stream, &mut child).await;
                self.cleanup_failed_mount(mount_id, uri, mount_path, control_socket)
                    .await;
                return Err(err);
            }
        };
        drop(stream);
        self.finalize_mount(
            uri,
            mount_path,
            control_socket,
            child,
            initial_user.as_deref(),
            &report,
        )
        .await
    }

    fn prepare_mount_paths(
        &self,
        uri: &RemoteUri,
    ) -> Result<(String, PathBuf, PathBuf, PathBuf), VfsdError> {
        ensure_private_dir(&self.paths.mount_root).map_err(|source| VfsdError::Io {
            path: self.paths.mount_root.clone(),
            source,
        })?;
        ensure_private_dir(&self.paths.state_dir).map_err(|source| VfsdError::Io {
            path: self.paths.state_dir.clone(),
            source,
        })?;
        let mount_id = uri.mount_id();
        let dir_name = uri.mount_dir_name();
        Ok((
            mount_id.clone(),
            self.paths.mount_root.join(&dir_name),
            self.paths.state_dir.join(format!("{mount_id}.sock")),
            self.paths.spool_root.join(&dir_name),
        ))
    }

    async fn cleanup_failed_mount(
        &self,
        mount_id: String,
        uri: RemoteUri,
        mount_path: PathBuf,
        control_socket: PathBuf,
    ) {
        let placeholder = empty_mount_record(mount_id, uri, mount_path, control_socket);
        cleanup_mount_artifacts(
            &self.paths.mount_root,
            &self.paths.state_dir,
            &placeholder,
            true,
        )
        .await;
    }

    async fn finalize_mount(
        self: &Arc<Self>,
        uri: RemoteUri,
        mount_path: PathBuf,
        control_socket: PathBuf,
        mut child: Child,
        initial_user: Option<&str>,
        report: &BootstrapReport,
    ) -> Result<MountInfo, VfsdError> {
        let capabilities = match report.outcome {
            BootstrapOutcome::Ready { capabilities } => capabilities,
            BootstrapOutcome::Exports { .. } => {
                reap_or_kill_child(&mut child, Duration::from_millis(200)).await;
                self.cleanup_failed_mount(uri.mount_id(), uri, mount_path, control_socket)
                    .await;
                return Err(VfsdError::UnexpectedMessage { stage: "mount" });
            }
        };
        let pid = child.id();
        let start_ticks = match process_start_ticks(pid) {
            Ok(ticks) => ticks,
            Err(err) => {
                reap_or_kill_child(&mut child, Duration::from_millis(200)).await;
                self.cleanup_failed_mount(uri.mount_id(), uri, mount_path, control_socket)
                    .await;
                return Err(err.into());
            }
        };
        let record = MountRecord {
            id: uri.mount_id(),
            pid,
            start_ticks,
            uri: uri.clone(),
            mount_path: mount_path.clone(),
            control_socket,
        };
        if let Err(err) = write_mount_record(&self.paths.state_dir, &record) {
            reap_or_kill_child(&mut child, Duration::from_millis(200)).await;
            cleanup_mount_artifacts(&self.paths.mount_root, &self.paths.state_dir, &record, true)
                .await;
            return Err(err.into());
        }
        self.apply_credentials(&uri, initial_user, report).await;
        let info = build_mount_info(&uri, &mount_path, capabilities);
        let active = ActiveMount {
            record: record.clone(),
            info: info.clone(),
        };
        self.lock_state().mounts.insert(record.id.clone(), active);
        self.spawn_child_watcher(record, child);
        Ok(info)
    }

    async fn lookup_initial_credentials(
        &self,
        uri: &RemoteUri,
        options: &BTreeMap<String, String>,
    ) -> Option<SavedLookup> {
        let skip = options
            .get("ignore_saved_credentials")
            .is_some_and(|value| value == "true" || value == "1");
        if skip {
            return None;
        }
        self.secrets.lookup(uri).await
    }

    async fn resolve_fallback_addrs(&self, host: &str) -> Vec<IpAddr> {
        let cached = self.discovery.resolved_ips_for_host(host);
        if !cached.is_empty() || !is_mdns_hostname(host) {
            return cached;
        }
        let host_owned = host.to_owned();
        let discovery = Arc::clone(&self.discovery);
        let (tx, rx) = oneshot::channel();
        let spawned = thread::Builder::new()
            .name("vfsd-mdns-resolve".to_owned())
            .spawn(move || {
                // Skip multicast query when system NSS resolves the .local hostname directly.
                let system_resolved = (host_owned.as_str(), 0)
                    .to_socket_addrs()
                    .is_ok_and(|mut addrs| addrs.next().is_some());
                let ips = if system_resolved {
                    Vec::new()
                } else {
                    let found = resolve_local_hostname(&host_owned, MDNS_HOST_RESOLVE_TIMEOUT);
                    discovery.cache_host_ips(&host_owned, &found);
                    found
                };
                let _ = tx.send(ips);
            });
        if spawned.is_err() {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    async fn apply_credentials(
        &self,
        uri: &RemoteUri,
        initial_user: Option<&str>,
        report: &BootstrapReport,
    ) {
        self.secrets
            .reconcile_after_success(
                uri,
                initial_user,
                report.saw_credentials_prompt,
                report.prompted_credentials.as_ref(),
            )
            .await;
    }

    fn track_spawning(self: &Arc<Self>, child: &Child) -> SpawningGuard {
        let pid = child.id();
        if let Ok(ticks) = process_start_ticks(pid) {
            self.lock_state().spawning_workers.insert(pid, ticks);
        }
        SpawningGuard {
            supervisor: Arc::clone(self),
            pid,
        }
    }

    async fn emit_changed(&self) {
        if let Ok(emitter) = SignalEmitter::new(&self.connection, OBJECT_PATH)
            && let Err(err) = VfsManager::changed(&emitter).await
        {
            debug!(%err, "failed to emit Changed signal");
        }
    }

    async fn emit_mount_lost(&self, mount_id: &str, reason: &str) {
        if let Ok(emitter) = SignalEmitter::new(&self.connection, OBJECT_PATH)
            && let Err(err) = VfsManager::mount_lost(&emitter, mount_id, reason).await
        {
            debug!(%err, mount_id, "failed to emit MountLost signal");
        }
    }

    pub(super) fn connection(&self) -> &Connection {
        &self.connection
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SupervisorState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

pub(crate) enum MountWaiter {
    Ready(MountInfo),
    Pending(oneshot::Receiver<Result<MountInfo, SharedError>>),
}

impl MountWaiter {
    async fn await_result(self) -> Result<MountInfo, SharedError> {
        match self {
            Self::Ready(info) => Ok(info),
            Self::Pending(rx) => rx
                .await
                .unwrap_or_else(|_| Err(VfsdError::Canceled.to_shared())),
        }
    }
}

struct MountFlightGuard {
    supervisor: Arc<Supervisor>,
    mount_id: String,
    finished: bool,
}

impl MountFlightGuard {
    const fn new(supervisor: Arc<Supervisor>, mount_id: String) -> Self {
        Self {
            supervisor,
            mount_id,
            finished: false,
        }
    }

    fn finish(&mut self, outcome: &Result<MountInfo, SharedError>) {
        self.finished = true;
        let waiters = self
            .supervisor
            .lock_state()
            .in_flight_mounts
            .remove(&self.mount_id)
            .unwrap_or_default();
        for waiter in waiters {
            let _ = waiter.send(outcome.clone());
        }
        self.supervisor.notify_activity();
    }
}

impl Drop for MountFlightGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.finish(&Err(VfsdError::Canceled.to_shared()));
        }
    }
}

struct UnmountGuard<'a> {
    supervisor: &'a Supervisor,
    mount_id: String,
}

impl<'a> UnmountGuard<'a> {
    const fn new(supervisor: &'a Supervisor, mount_id: String) -> Self {
        Self {
            supervisor,
            mount_id,
        }
    }
}

impl Drop for UnmountGuard<'_> {
    fn drop(&mut self) {
        self.supervisor
            .lock_state()
            .unmounting
            .remove(&self.mount_id);
    }
}

struct ExportOpGuard {
    supervisor: Arc<Supervisor>,
}

impl ExportOpGuard {
    fn try_new(supervisor: Arc<Supervisor>) -> Result<Self, VfsdError> {
        supervisor.lock_state().try_begin_export()?;
        supervisor.notify_activity();
        Ok(Self { supervisor })
    }
}

impl Drop for ExportOpGuard {
    fn drop(&mut self) {
        self.supervisor.lock_state().finish_export();
        self.supervisor.notify_activity();
    }
}

struct SpawningGuard {
    supervisor: Arc<Supervisor>,
    pid: u32,
}

impl Drop for SpawningGuard {
    fn drop(&mut self) {
        self.supervisor
            .lock_state()
            .spawning_workers
            .remove(&self.pid);
    }
}
