use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_io::{Async, Timer};
use async_process::Child;
use futures_channel::oneshot;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use futures_util::pin_mut;
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use spiral_vfs_common::{
    BootstrapPayload, ControlRequest, ControlResponse, DiscoveredEntry, ExportEntry, HostKeyStatus,
    MountInfo, MountRecord, OBJECT_PATH, PROMPT_INTERFACE, PromptReply, PromptRequest, RemoteUri,
    Scheme, WorkerCapabilities, WorkerMode, ensure_private_dir, is_remote_path,
    process_start_ticks, read_mount_record, write_mount_record,
};
use tracing::{debug, warn};
use zbus::fdo::{self, DBusProxy};
use zbus::names::{BusName, OwnedUniqueName};
use zbus::object_server::SignalEmitter;
use zbus::{Connection, interface};
use zvariant::ObjectPath;

use crate::discovery::DiscoveryHub;
use crate::error::{SharedError, VfsdDbusError, VfsdError};
use crate::known_hosts::{default_ssh_dir, record_accepted_host_key};
use crate::proc_mount::{
    cleanup_mount_artifacts, is_enotconn, is_path_mounted, is_pid_instance_alive,
    is_record_process_alive, remove_empty_mount_dir, run_fusermount, send_control_request,
    terminate_pid_instance, wait_for_pid_exit,
};
use crate::secrets::{CredentialStore, SavedLookup};
use crate::worker_spawn::{
    BootstrapOutcome, BootstrapReport, abort_worker_child, reap_or_kill_child,
    resolve_worker_binary, run_bootstrap_session, spawn_worker_process,
};

const WORKER_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(45);
const PROMPT_TIMEOUT: Duration = Duration::from_mins(5);
const CONTROL_STATUS_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_UNMOUNT_TIMEOUT: Duration = Duration::from_secs(5);
const FORCE_UNMOUNT_RPC_TIMEOUT: Duration = Duration::from_secs(1);
const CLEAN_EXIT_WAIT: Duration = Duration::from_secs(3);
const FORCE_TERM_GRACE: Duration = Duration::from_secs(2);
const EXPORTS_EXIT_GRACE: Duration = Duration::from_secs(1);
const FALLBACK_EXIT_POLL: Duration = Duration::from_secs(2);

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

#[derive(Default)]
pub(crate) struct SupervisorState {
    mounts: HashMap<String, ActiveMount>,
    in_flight_mounts: HashMap<String, Vec<oneshot::Sender<Result<MountInfo, SharedError>>>>,
    unmounting: HashSet<String>,
    in_flight_ops: usize,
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
        self.in_flight_mounts
            .insert(mount_id.to_owned(), Vec::new());
        Ok((stale, None))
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

pub struct Supervisor {
    paths: RuntimePaths,
    connection: Connection,
    discovery: Arc<DiscoveryHub>,
    secrets: CredentialStore,
    state: Mutex<SupervisorState>,
    on_activity: ActivityHook,
}

impl Supervisor {
    pub fn new(
        paths: RuntimePaths,
        connection: Connection,
        discovery: Arc<DiscoveryHub>,
        on_activity: ActivityHook,
    ) -> Arc<Self> {
        Arc::new(Self {
            paths,
            connection,
            discovery,
            secrets: CredentialStore::new(),
            state: Mutex::new(SupervisorState::default()),
            on_activity,
        })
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

    pub async fn recover_mounts(self: &Arc<Self>) {
        let records = load_valid_or_prune_records(&self.paths.state_dir);
        let mut recovered = Vec::new();
        for record in records {
            if let Some(active) = probe_live_record(&self.paths.mount_root, record.clone()).await {
                recovered.push(active);
            } else {
                cleanup_mount_artifacts(
                    &self.paths.mount_root,
                    &self.paths.state_dir,
                    &record,
                    false,
                )
                .await;
            }
        }
        {
            let mut guard = self.lock_state();
            for active in &recovered {
                guard
                    .mounts
                    .insert(active.record.id.clone(), active.clone());
            }
        }
        for active in recovered {
            self.spawn_adopted_watcher(active.record);
        }
        self.notify_activity();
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

    pub async fn unmount(&self, mount_id: &str, force: bool) -> Result<(), VfsdError> {
        let record = self.begin_unmount(mount_id)?;
        let unmount_guard = UnmountGuard::new(self, mount_id.to_owned());
        let outcome = if force {
            self.unmount_forced(&record).await;
            Ok(())
        } else {
            self.unmount_clean(&record).await
        };
        match outcome {
            Ok(()) => {
                let removed = self.lock_state().remove_matching_mount(&record);
                drop(unmount_guard);
                if removed {
                    self.notify_activity();
                    self.emit_mount_lost(mount_id, "unmounted").await;
                    self.emit_changed().await;
                }
                Ok(())
            }
            Err((err, mount_busy)) => {
                drop(unmount_guard);
                let still_attached = is_remote_path(&record.mount_path, &self.paths.mount_root)
                    && (is_path_mounted(&record.mount_path) || is_enotconn(&record.mount_path));
                if !is_record_process_alive(&record) && (!mount_busy || !still_attached) {
                    self.handle_worker_exit(record, "worker exited".to_owned())
                        .await;
                }
                Err(err)
            }
        }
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
        let _op_guard = OpActivityGuard::new(Arc::clone(self));
        let saved = self.secrets.lookup(&host_uri).await;
        let initial_user = saved.as_ref().map(|item| item.username.clone());
        let payload = BootstrapPayload {
            uri: host_uri.clone(),
            mode: WorkerMode::ListExports,
            credentials: saved.map(|item| item.credentials.clone()),
            options: BTreeMap::new(),
        };
        let binary = resolve_worker_binary(host_uri.scheme().worker_binary());
        let (mut child, mut stream) = spawn_worker_process(&binary)?;
        let _spawn_guard = self.track_spawning(&child);
        let owned_path: zvariant::OwnedObjectPath = prompt_path.to_owned().into();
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
        prompt_path: zvariant::OwnedObjectPath,
        sender: OwnedUniqueName,
    ) -> Result<MountInfo, VfsdError> {
        let (mount_id, mount_path, control_socket, spool_dir) = self.prepare_mount_paths(&uri)?;
        let saved = self.lookup_initial_credentials(&uri, &options).await;
        let initial_user = saved.as_ref().map(|item| item.username.clone());
        let payload = BootstrapPayload {
            uri: uri.clone(),
            mode: WorkerMode::Mount {
                mount_path: mount_path.clone(),
                control_socket: control_socket.clone(),
                spool_dir,
            },
            credentials: saved.map(|item| item.credentials.clone()),
            options,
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

    fn begin_unmount(&self, mount_id: &str) -> Result<MountRecord, VfsdError> {
        let mut guard = self.lock_state();
        let record = guard
            .mounts
            .get(mount_id)
            .ok_or_else(|| VfsdError::UnknownMount(mount_id.to_owned()))?
            .record
            .clone();
        if !guard.unmounting.insert(mount_id.to_owned()) {
            return Err(VfsdError::UnmountInProgress(mount_id.to_owned()));
        }
        Ok(record)
    }

    async fn unmount_clean(&self, record: &MountRecord) -> Result<(), (VfsdError, bool)> {
        let should_detach = is_remote_path(&record.mount_path, &self.paths.mount_root)
            && (is_path_mounted(&record.mount_path) || is_enotconn(&record.mount_path));
        unmount_clean_ordered(
            should_detach,
            is_record_process_alive(record),
            || run_fusermount(&record.mount_path, false),
            || wait_for_pid_exit(record.pid, record.start_ticks, CLEAN_EXIT_WAIT),
            || self.request_worker_stop(record),
        )
        .await?;
        remove_empty_mount_dir(&record.mount_path);
        cleanup_mount_artifacts(&self.paths.mount_root, &self.paths.state_dir, record, false).await;
        Ok(())
    }

    async fn request_worker_stop(&self, record: &MountRecord) -> Result<(), VfsdError> {
        let response = match send_control_request(
            &record.control_socket,
            ControlRequest::Unmount { force: false },
            CONTROL_UNMOUNT_TIMEOUT,
        )
        .await
        {
            Ok(response) => response,
            Err(_) if !is_record_process_alive(record) => return Ok(()),
            Err(err) => return Err(err),
        };
        match response {
            ControlResponse::Ok => {}
            ControlResponse::Error { message } => {
                return Err(VfsdError::UnmountFailed {
                    path: record.mount_path.clone(),
                    message,
                });
            }
            ControlResponse::Alive { .. } => {
                return Err(VfsdError::UnexpectedMessage { stage: "unmount" });
            }
        }
        if !wait_for_pid_exit(record.pid, record.start_ticks, CLEAN_EXIT_WAIT).await {
            return Err(VfsdError::UnmountFailed {
                path: record.mount_path.clone(),
                message: "worker did not exit before clean unmount timeout".to_owned(),
            });
        }
        Ok(())
    }

    async fn unmount_forced(&self, record: &MountRecord) {
        if is_record_process_alive(record) {
            let _ = send_control_request(
                &record.control_socket,
                ControlRequest::Unmount { force: true },
                FORCE_UNMOUNT_RPC_TIMEOUT,
            )
            .await;
            terminate_pid_instance(record.pid, record.start_ticks, FORCE_TERM_GRACE).await;
        }
        cleanup_mount_artifacts(&self.paths.mount_root, &self.paths.state_dir, record, true).await;
    }

    fn spawn_child_watcher(self: &Arc<Self>, record: MountRecord, mut child: Child) {
        let supervisor = Arc::clone(self);
        self.connection
            .executor()
            .spawn(
                async move {
                    let reason = match child.status().await {
                        Ok(status) => format!("worker exited ({status})"),
                        Err(err) => format!("worker wait failed: {err}"),
                    };
                    supervisor.handle_worker_exit(record, reason).await;
                },
                "vfsd-child-watcher",
            )
            .detach();
    }

    fn spawn_adopted_watcher(self: &Arc<Self>, record: MountRecord) {
        let supervisor = Arc::clone(self);
        let pid = record.pid;
        let start_ticks = record.start_ticks;
        self.connection
            .executor()
            .spawn(
                async move {
                    wait_adopted_process(pid, start_ticks).await;
                    supervisor
                        .handle_worker_exit(record, "worker exited".to_owned())
                        .await;
                },
                "vfsd-adopted-watcher",
            )
            .detach();
    }

    async fn handle_worker_exit(&self, record: MountRecord, reason: String) {
        let should_cleanup = {
            let mut guard = self.lock_state();
            if guard.unmounting.contains(&record.id) {
                return;
            }
            guard.remove_matching_mount(&record)
        };
        if !should_cleanup {
            return;
        }
        cleanup_mount_artifacts(
            &self.paths.mount_root,
            &self.paths.state_dir,
            &record,
            false,
        )
        .await;
        self.notify_activity();
        self.emit_mount_lost(&record.id, &reason).await;
        self.emit_changed().await;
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

struct OpActivityGuard {
    supervisor: Arc<Supervisor>,
}

impl OpActivityGuard {
    fn new(supervisor: Arc<Supervisor>) -> Self {
        supervisor.lock_state().in_flight_ops += 1;
        supervisor.notify_activity();
        Self { supervisor }
    }
}

impl Drop for OpActivityGuard {
    fn drop(&mut self) {
        let mut guard = self.supervisor.lock_state();
        guard.in_flight_ops = guard.in_flight_ops.saturating_sub(1);
        drop(guard);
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

pub struct VfsManager {
    supervisor: Arc<Supervisor>,
}

impl VfsManager {
    pub const fn new(supervisor: Arc<Supervisor>) -> Self {
        Self { supervisor }
    }
}

#[interface(name = "io.github.meridian_de.Spiral.Vfs1.Manager")]
impl VfsManager {
    async fn mount(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        uri: &str,
        options: BTreeMap<String, String>,
        prompt_path: ObjectPath<'_>,
    ) -> fdo::Result<MountInfo> {
        let sender = require_unique_sender(&header)?;
        self.supervisor
            .mount(uri, options, prompt_path, sender)
            .await
            .map_err(Into::into)
    }

    async fn unmount(&self, mount_id: &str, force: bool) -> Result<(), VfsdDbusError> {
        self.supervisor
            .unmount(mount_id, force)
            .await
            .map_err(Into::into)
    }

    fn list_mounts(&self) -> Vec<MountInfo> {
        self.supervisor.list_mounts()
    }

    async fn list_exports(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
        uri: &str,
        prompt_path: ObjectPath<'_>,
    ) -> fdo::Result<Vec<ExportEntry>> {
        let sender = require_unique_sender(&header)?;
        self.supervisor
            .list_exports(uri, prompt_path, sender)
            .await
            .map_err(Into::into)
    }

    async fn forget_credentials(&self, uri: &str) -> fdo::Result<()> {
        self.supervisor
            .forget_credentials(uri)
            .await
            .map_err(Into::into)
    }

    async fn start_discovery(
        &self,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> fdo::Result<()> {
        let sender = require_unique_sender(&header)?;
        self.supervisor.start_discovery(&sender).await;
        Ok(())
    }

    #[expect(
        clippy::needless_pass_by_value,
        reason = "zbus interface macro extracts message header by value"
    )]
    fn stop_discovery(&self, #[zbus(header)] header: zbus::message::Header<'_>) -> fdo::Result<()> {
        let sender = require_unique_sender(&header)?;
        self.supervisor.stop_discovery(&sender);
        Ok(())
    }

    fn list_discovered(&self) -> Vec<DiscoveredEntry> {
        self.supervisor.list_discovered()
    }

    #[zbus(signal)]
    pub async fn changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn mount_lost(
        emitter: &SignalEmitter<'_>,
        mount_id: &str,
        reason: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn discovery_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

pub async fn watch_name_owners(connection: Connection, supervisor: Arc<Supervisor>) {
    let proxy = match DBusProxy::new(&connection).await {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!(%err, "failed to create D-Bus proxy for discovery lease tracking");
            return;
        }
    };
    let mut stream = match proxy.receive_name_owner_changed().await {
        Ok(stream) => stream,
        Err(err) => {
            warn!(%err, "failed to subscribe to NameOwnerChanged");
            return;
        }
    };
    while let Some(signal) = stream.next().await {
        if let Ok(args) = signal.args()
            && args.new_owner().is_none()
        {
            supervisor.handle_name_lost(args.name().as_str());
        }
    }
}

pub async fn emit_discovery_changed(connection: &Connection) {
    if let Ok(emitter) = SignalEmitter::new(connection, OBJECT_PATH)
        && let Err(err) = VfsManager::discovery_changed(&emitter).await
    {
        debug!(%err, "failed to emit DiscoveryChanged signal");
    }
}

fn require_unique_sender(header: &zbus::message::Header<'_>) -> fdo::Result<OwnedUniqueName> {
    header
        .sender()
        .map(|name| name.to_owned().into())
        .ok_or_else(|| fdo::Error::AccessDenied("D-Bus message is missing unique sender".into()))
}

pub fn parse_mountable_uri(raw: &str) -> Result<RemoteUri, VfsdError> {
    let uri = RemoteUri::parse(raw)?;
    if uri.is_host_only() {
        return Err(VfsdError::HostOnlyMount {
            scheme: uri.scheme().as_str(),
        });
    }
    Ok(uri)
}

async fn relay_prompt(
    connection: Connection,
    sender: OwnedUniqueName,
    prompt_path: zvariant::OwnedObjectPath,
    request: PromptRequest,
) -> PromptReply {
    if prompt_path.as_str() == "/" {
        return PromptReply::Cancel;
    }
    let destination = BusName::from(sender.clone());
    let body = (&request,);
    let call = connection.call_method(
        Some(destination),
        prompt_path.as_str(),
        Some(PROMPT_INTERFACE),
        "Ask",
        &body,
    );
    let timer = Timer::after(PROMPT_TIMEOUT);
    pin_mut!(call, timer);
    let message = match select(call, timer).await {
        Either::Left((Ok(msg), _)) => msg,
        Either::Left((Err(err), _)) => {
            debug!(%err, peer = %sender, "prompt callback failed");
            return PromptReply::Cancel;
        }
        Either::Right(_) => {
            debug!(peer = %sender, "prompt callback timed out");
            return PromptReply::Cancel;
        }
    };
    if message.header().sender() != Some(&sender.as_ref()) {
        warn!(peer = %sender, "discarding prompt reply from mismatched D-Bus sender");
        return PromptReply::Cancel;
    }
    let reply = match message.body().deserialize::<PromptReply>() {
        Ok(reply) => reply,
        Err(err) => {
            warn!(%err, peer = %sender, "failed to decode prompt reply");
            return PromptReply::Cancel;
        }
    };
    maybe_persist_host_key(&request, &reply);
    reply
}

fn maybe_persist_host_key(request: &PromptRequest, reply: &PromptReply) {
    let (
        PromptRequest::HostKey {
            host,
            port,
            status,
            algorithm,
            public_key,
            sha256_fingerprint,
            ..
        },
        PromptReply::Accept { remember: true },
    ) = (request, reply)
    else {
        return;
    };
    if *status != HostKeyStatus::Unknown {
        warn!(host, port, "refusing to replace a changed SSH host key");
        return;
    }
    let ssh_dir = match default_ssh_dir() {
        Ok(dir) => dir,
        Err(err) => {
            warn!(%err, "failed to resolve SSH directory for known_hosts");
            return;
        }
    };
    if let Err(err) = record_accepted_host_key(
        &ssh_dir,
        host,
        *port,
        *status,
        algorithm,
        public_key,
        sha256_fingerprint,
    ) {
        warn!(%err, host, port, "failed to append accepted SSH host key");
    }
}

pub fn load_valid_or_prune_records(state_dir: &Path) -> Vec<MountRecord> {
    let entries = match fs::read_dir(state_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            warn!(%err, path = %state_dir.display(), "failed to scan mount state directory");
            return Vec::new();
        }
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
            continue;
        }
        match read_mount_record(&path) {
            Ok(record) => records.push(record),
            Err(err) => {
                warn!(%err, path = %path.display(), "removing malformed mount state record");
                let _ = fs::remove_file(&path);
            }
        }
    }
    records
}

async fn probe_live_record(mount_root: &Path, record: MountRecord) -> Option<ActiveMount> {
    if !is_remote_path(&record.mount_path, mount_root) || !is_record_process_alive(&record) {
        return None;
    }
    let response = send_control_request(
        &record.control_socket,
        ControlRequest::Status,
        CONTROL_STATUS_TIMEOUT,
    )
    .await
    .ok()?;
    let ControlResponse::Alive {
        mount_id,
        uri,
        capabilities,
    } = response
    else {
        return None;
    };
    if mount_id != record.id || uri != record.uri.as_str() {
        return None;
    }
    let info = build_mount_info(&record.uri, &record.mount_path, capabilities);
    Some(ActiveMount { record, info })
}

async fn wait_adopted_process(pid: u32, start_ticks: u64) {
    if let Ok(raw_pid) = i32::try_from(pid)
        && let Some(typed_pid) = Pid::from_raw(raw_pid)
        && let Ok(pidfd) = pidfd_open(typed_pid, PidfdFlags::NONBLOCK)
    {
        if !is_pid_instance_alive(pid, start_ticks) {
            return;
        }
        if let Ok(async_fd) = Async::new(pidfd) {
            let _ = async_fd.readable().await;
            return;
        }
    }
    while is_pid_instance_alive(pid, start_ticks) {
        Timer::after(FALLBACK_EXIT_POLL).await;
    }
}

pub(crate) fn build_mount_info(
    uri: &RemoteUri,
    mount_path: &Path,
    caps: WorkerCapabilities,
) -> MountInfo {
    let scheme = uri.scheme();
    MountInfo {
        id: uri.mount_id(),
        uri: uri.as_str().to_owned(),
        mount_path: mount_path.to_string_lossy().into_owned(),
        display_name: uri.display_label(),
        icon_name: scheme.icon_name().to_owned(),
        protocol_tag: scheme.protocol_tag().to_owned(),
        is_removable: scheme.is_removable(),
        can_copy_range: caps.can_copy_range,
        has_random_write: caps.has_random_write,
        has_xattrs: caps.has_xattrs,
    }
}

pub(crate) async fn unmount_clean_ordered<Det, DetFut, Wait, WaitFut, Stop, StopFut>(
    should_detach: bool,
    worker_alive: bool,
    detach: Det,
    wait_exit: Wait,
    stop_worker: Stop,
) -> Result<(), (VfsdError, bool)>
where
    Det: FnOnce() -> DetFut,
    DetFut: std::future::Future<Output = Result<(), VfsdError>>,
    Wait: FnOnce() -> WaitFut,
    WaitFut: std::future::Future<Output = bool>,
    Stop: FnOnce() -> StopFut,
    StopFut: std::future::Future<Output = Result<(), VfsdError>>,
{
    if should_detach {
        detach().await.map_err(|err| (err, true))?;
        if worker_alive && !wait_exit().await {
            stop_worker().await.map_err(|err| (err, false))?;
        }
    } else if worker_alive {
        stop_worker().await.map_err(|err| (err, false))?;
    }
    Ok(())
}

fn empty_mount_record(
    id: String,
    uri: RemoteUri,
    mount_path: PathBuf,
    control_socket: PathBuf,
) -> MountRecord {
    MountRecord {
        id,
        pid: 0,
        start_ticks: 0,
        uri,
        mount_path,
        control_socket,
    }
}
