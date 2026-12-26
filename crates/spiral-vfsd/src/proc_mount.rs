use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use async_io::{Async, Timer};
use async_process::{Command, Stdio};
use futures_util::future::{Either, select};
use futures_util::pin_mut;
use rustix::process::{Pid, Signal, kill_process};
use spiral_vfs_common::{
    ControlRequest, ControlResponse, MountRecord, is_remote_path, process_start_ticks,
    remove_mount_record,
};
use tracing::{debug, warn};

use crate::error::VfsdError;
use crate::worker_spawn::{read_async_frame, write_async_frame};

const FUSERMOUNT_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// Covers kernel `/proc/self/mountinfo` tables with thousands of mounts.
const MAX_MOUNTINFO_BYTES: u64 = 4 * 1024 * 1024;

pub fn is_record_process_alive(record: &MountRecord) -> bool {
    is_pid_instance_alive(record.pid, record.start_ticks)
}

pub fn is_pid_instance_alive(pid: u32, start_ticks: u64) -> bool {
    if pid == 0 {
        return false;
    }
    process_start_ticks(pid).is_ok_and(|observed| observed == start_ticks)
}

pub fn is_enotconn(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .err()
        .and_then(|err| err.raw_os_error())
        == Some(libc::ENOTCONN)
}

pub fn is_path_mounted(target: &Path) -> bool {
    match spiral_vfs_common::read_to_string_bounded(
        Path::new("/proc/self/mountinfo"),
        MAX_MOUNTINFO_BYTES,
    ) {
        Ok(contents) => parse_mountinfo_has_path(&contents, target),
        Err(err) => {
            warn!(%err, "failed to read /proc/self/mountinfo");
            false
        }
    }
}

pub fn parse_mountinfo_has_path(contents: &str, target: &Path) -> bool {
    let target_bytes = target.as_os_str().as_encoded_bytes();
    contents.lines().any(|line| {
        line.split(' ').nth(4).is_some_and(|raw_point| {
            unescape_mount_field(raw_point).as_encoded_bytes() == target_bytes
        })
    })
}

fn unescape_mount_field(raw: &str) -> OsString {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && let Some(decoded) = parse_octal_escape(&bytes[index + 1..index + 4])
        {
            out.push(decoded);
            index += 4;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    OsString::from_vec(out)
}

fn parse_octal_escape(digits: &[u8]) -> Option<u8> {
    let d0 = digits[0].checked_sub(b'0').filter(|&d| d < 8)?;
    let d1 = digits[1].checked_sub(b'0').filter(|&d| d < 8)?;
    let d2 = digits[2].checked_sub(b'0').filter(|&d| d < 8)?;
    d0.checked_mul(64)?.checked_add(d1 * 8)?.checked_add(d2)
}

pub(crate) fn classify_fusermount_failure(
    mount_path: &Path,
    stderr: &[u8],
    exit_status: impl std::fmt::Display,
) -> VfsdError {
    let text = String::from_utf8_lossy(stderr).trim().to_owned();
    let message = if text.is_empty() {
        format!("fusermount3 exited with {exit_status}")
    } else {
        text
    };
    if message.to_ascii_lowercase().contains("busy") {
        VfsdError::DeviceBusy {
            path: mount_path.to_path_buf(),
            message,
        }
    } else {
        VfsdError::UnmountFailed {
            path: mount_path.to_path_buf(),
            message,
        }
    }
}

pub async fn run_fusermount(mount_path: &Path, lazy: bool) -> Result<(), VfsdError> {
    let flag = if lazy { "-uz" } else { "-u" };
    let child = Command::new("fusermount3")
        .env("LC_ALL", "C")
        .arg(flag)
        .arg("--")
        .arg(mount_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|source| VfsdError::Io {
            path: mount_path.to_path_buf(),
            source,
        })?;
    let wait_fut = child.output();
    let timer = Timer::after(FUSERMOUNT_TIMEOUT);
    pin_mut!(wait_fut, timer);
    let output = match select(wait_fut, timer).await {
        Either::Left((result, _)) => result.map_err(|source| VfsdError::Io {
            path: mount_path.to_path_buf(),
            source,
        })?,
        Either::Right((_, _)) => {
            return Err(VfsdError::Timeout {
                stage: "fusermount3",
            });
        }
    };
    if output.status.success() {
        return Ok(());
    }
    Err(classify_fusermount_failure(
        mount_path,
        &output.stderr,
        output.status,
    ))
}

pub async fn wait_for_pid_exit(pid: u32, start_ticks: u64, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if !is_pid_instance_alive(pid, start_ticks) {
            return true;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        Timer::after(remaining.min(POLL_INTERVAL)).await;
    }
}

pub async fn terminate_pid_instance(pid: u32, start_ticks: u64, grace: Duration) {
    signal_pid_instance(pid, start_ticks, Signal::TERM);
    if !wait_for_pid_exit(pid, start_ticks, grace).await {
        signal_pid_instance(pid, start_ticks, Signal::KILL);
        let _ = wait_for_pid_exit(pid, start_ticks, Duration::from_secs(1)).await;
    }
}

fn signal_pid_instance(pid: u32, start_ticks: u64, signal: Signal) {
    if !is_pid_instance_alive(pid, start_ticks) {
        return;
    }
    let Ok(raw_pid) = i32::try_from(pid) else {
        return;
    };
    let Some(target) = Pid::from_raw(raw_pid) else {
        return;
    };
    if let Err(err) = kill_process(target, signal)
        && err != rustix::io::Errno::SRCH
    {
        debug!(pid, ?signal, %err, "failed to signal worker process");
    }
}

pub async fn send_control_request(
    socket_path: &Path,
    request: ControlRequest,
    timeout: Duration,
) -> Result<ControlResponse, VfsdError> {
    let exchange = async {
        let mut stream = Async::<StdUnixStream>::connect(socket_path)
            .await
            .map_err(|err| VfsdError::Control {
                path: socket_path.to_path_buf(),
                message: err.to_string(),
            })?;
        write_async_frame(&mut stream, &request).await?;
        read_async_frame(&mut stream).await
    };
    let timer = Timer::after(timeout);
    pin_mut!(exchange, timer);
    match select(exchange, timer).await {
        Either::Left((outcome, _)) => outcome,
        Either::Right((_, _)) => Err(VfsdError::Timeout {
            stage: "control socket",
        }),
    }
}

pub async fn cleanup_mount_artifacts(
    mount_root: &Path,
    state_dir: &Path,
    record: &MountRecord,
    force_lazy_unmount: bool,
) {
    if is_remote_path(&record.mount_path, mount_root) {
        if (force_lazy_unmount
            || is_enotconn(&record.mount_path)
            || is_path_mounted(&record.mount_path))
            && let Err(err) = run_fusermount(&record.mount_path, true).await
        {
            debug!(%err, path = %record.mount_path.display(), "lazy unmount returned error");
        }
        remove_empty_mount_dir(&record.mount_path);
    } else {
        warn!(
            path = %record.mount_path.display(),
            "skipping mount path outside runtime mount root"
        );
    }
    if let Err(err) = fs::remove_file(&record.control_socket)
        && err.kind() != io::ErrorKind::NotFound
    {
        warn!(%err, path = %record.control_socket.display(), "failed to remove control socket");
    }
    if let Err(err) = remove_mount_record(state_dir, &record.id) {
        warn!(%err, id = record.id, "failed to remove mount state record");
    }
}

pub fn remove_empty_mount_dir(mount_path: &Path) {
    if let Err(err) = fs::remove_dir(mount_path)
        && err.kind() != io::ErrorKind::NotFound
    {
        warn!(%err, path = %mount_path.display(), "failed to remove empty mount directory");
    }
}
