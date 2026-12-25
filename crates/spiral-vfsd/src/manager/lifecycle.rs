use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_io::{Async, Timer};
use async_process::Child;
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use spiral_vfs_common::{
    ControlRequest, ControlResponse, MountInfo, MountRecord, RemoteUri, WorkerCapabilities,
    is_remote_path, read_mount_record,
};
use tracing::warn;

use super::{ActiveMount, Supervisor, UnmountGuard};
use crate::error::VfsdError;
use crate::proc_mount::{
    cleanup_mount_artifacts, is_enotconn, is_path_mounted, is_pid_instance_alive,
    is_record_process_alive, remove_empty_mount_dir, run_fusermount, send_control_request,
    terminate_pid_instance, wait_for_pid_exit,
};

const CONTROL_STATUS_TIMEOUT: Duration = Duration::from_secs(2);
const CONTROL_UNMOUNT_TIMEOUT: Duration = Duration::from_secs(5);
const FORCE_UNMOUNT_RPC_TIMEOUT: Duration = Duration::from_secs(1);
const CLEAN_EXIT_WAIT: Duration = Duration::from_secs(3);
const FORCE_TERM_GRACE: Duration = Duration::from_secs(2);
const FALLBACK_EXIT_POLL: Duration = Duration::from_secs(2);

impl Supervisor {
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

    pub(super) fn spawn_child_watcher(self: &Arc<Self>, record: MountRecord, mut child: Child) {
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

pub(super) fn empty_mount_record(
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
