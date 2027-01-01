use std::env;
use std::future::Future;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::{Duration, Instant};

use async_io::{Async, Timer};
use async_process::{Child, Command, Stdio};
use futures_util::future::{Either, select};
use futures_util::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, pin_mut};
use serde::Serialize;
use serde::de::DeserializeOwned;
use spiral_vfs_common::{
    AuthScope, BOOTSTRAP_FD_FLAG, BootstrapPayload, Credentials, ExportEntry, PromptReply,
    PromptRequest, SupervisorToWorker, WorkerCapabilities, WorkerToSupervisor,
    create_bootstrap_socketpair, decode_frame, encode_frame, parse_frame_len,
};
use tracing::debug;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::VfsdError;

const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
const SHUTDOWN_FRAME_TIMEOUT: Duration = Duration::from_millis(500);
const CHILD_KILL_WAIT: Duration = Duration::from_secs(2);
const LIBEXECDIR: &str = env!("SPIRAL_LIBEXECDIR");

pub enum BootstrapOutcome {
    Ready { capabilities: WorkerCapabilities },
    Exports { entries: Vec<ExportEntry> },
}

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct PromptedCredentials {
    pub credentials: Credentials,
    pub scope: AuthScope,
}

pub struct BootstrapReport {
    pub outcome: BootstrapOutcome,
    pub saw_credentials_prompt: bool,
    pub prompted_credentials: Option<PromptedCredentials>,
}

pub fn resolve_worker_binary(binary_name: &str) -> PathBuf {
    resolve_worker_binary_from(
        env::current_exe().ok().as_deref(),
        Path::new(LIBEXECDIR),
        binary_name,
    )
}

pub fn resolve_worker_binary_from(
    current_exe: Option<&Path>,
    fallback_dir: &Path,
    binary_name: &str,
) -> PathBuf {
    if let Some(sibling) = current_exe
        .and_then(Path::parent)
        .map(|dir| dir.join(binary_name))
        && sibling.is_file()
    {
        return sibling;
    }
    fallback_dir.join(binary_name)
}

pub fn spawn_worker_process(binary: &Path) -> Result<(Child, Async<StdUnixStream>), VfsdError> {
    let (supervisor_sock, worker_sock) = create_bootstrap_socketpair()?;
    supervisor_sock
        .set_nonblocking(true)
        .map_err(|source| VfsdError::Spawn {
            path: binary.to_path_buf(),
            source,
        })?;
    let async_stream = Async::new(supervisor_sock).map_err(|source| VfsdError::Spawn {
        path: binary.to_path_buf(),
        source,
    })?;
    let worker_raw_fd = worker_sock.as_raw_fd();
    let mut std_command = StdCommand::new(binary);
    std_command
        .arg(BOOTSTRAP_FD_FLAG)
        .arg(worker_raw_fd.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    configure_child_bootstrap_fd(&mut std_command, worker_raw_fd);
    let mut command = Command::from(std_command);
    let child = command.spawn().map_err(|source| VfsdError::Spawn {
        path: binary.to_path_buf(),
        source,
    })?;
    drop(worker_sock);
    Ok((child, async_stream))
}

#[expect(
    unsafe_code,
    reason = "pre_exec requires unsafe to clear CLOEXEC solely on the dedicated bootstrap socketpair fd"
)]
fn configure_child_bootstrap_fd(command: &mut StdCommand, worker_raw_fd: libc::c_int) {
    // SAFETY: The closure runs only async-signal-safe libc syscalls with no allocation or locking.
    unsafe {
        command.pre_exec(move || {
            let Ok(target_fd) = libc::c_uint::try_from(worker_raw_fd) else {
                return Err(io::Error::from_raw_os_error(libc::EBADF));
            };
            if target_fd <= 2 {
                return Err(io::Error::from_raw_os_error(libc::EBADF));
            }
            let flags = libc::fcntl(worker_raw_fd, libc::F_GETFD);
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::fcntl(worker_raw_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(io::Error::last_os_error());
            }
            // Mark all other non-stdio descriptors close-on-exec without breaking spawn's error pipe.
            if target_fd > 3 {
                set_close_range_cloexec(3, target_fd - 1)?;
            }
            set_close_range_cloexec(target_fd + 1, libc::c_uint::MAX)
        });
    }
}

#[expect(
    unsafe_code,
    reason = "invoking async-signal-safe Linux close_range syscall inside fork pre_exec hook"
)]
fn set_close_range_cloexec(first: libc::c_uint, last: libc::c_uint) -> io::Result<()> {
    // SAFETY: close_range with CLOSE_RANGE_CLOEXEC mutates only fd flags in the child process.
    let rc = unsafe { libc::syscall(libc::SYS_close_range, first, last, CLOSE_RANGE_CLOEXEC) };
    if rc == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
        return Ok(());
    }
    Err(err)
}

pub async fn run_bootstrap_session<F, Fut>(
    stream: &mut Async<StdUnixStream>,
    payload: BootstrapPayload,
    worker_timeout: Duration,
    mut on_prompt: F,
) -> Result<BootstrapReport, VfsdError>
where
    F: FnMut(PromptRequest) -> Fut,
    Fut: Future<Output = PromptReply>,
{
    let initial = SupervisorToWorker::Bootstrap(Box::new(payload));
    with_timeout(
        worker_timeout,
        "bootstrap send",
        write_async_frame(stream, &initial),
    )
    .await?;
    drop(initial);

    let mut remaining = worker_timeout;
    let mut saw_credentials_prompt = false;
    let mut prompted_credentials = None;

    loop {
        let wait_started = Instant::now();
        let incoming: WorkerToSupervisor =
            with_timeout(remaining, "worker handshake", read_async_frame(stream)).await?;
        remaining = remaining.saturating_sub(wait_started.elapsed());

        match incoming {
            WorkerToSupervisor::Prompt { request } => {
                if matches!(request, PromptRequest::Credentials { .. }) {
                    saw_credentials_prompt = true;
                }
                let reply = on_prompt(request).await;
                capture_prompted_credentials(&reply, &mut prompted_credentials);
                let frame = SupervisorToWorker::PromptReply { reply };
                with_timeout(
                    remaining.max(Duration::from_secs(5)),
                    "prompt reply send",
                    write_async_frame(stream, &frame),
                )
                .await?;
            }
            WorkerToSupervisor::Ready { capabilities } => {
                return Ok(BootstrapReport {
                    outcome: BootstrapOutcome::Ready { capabilities },
                    saw_credentials_prompt,
                    prompted_credentials,
                });
            }
            WorkerToSupervisor::Exports { entries } => {
                return Ok(BootstrapReport {
                    outcome: BootstrapOutcome::Exports { entries },
                    saw_credentials_prompt,
                    prompted_credentials,
                });
            }
            WorkerToSupervisor::Error { code, message } => {
                return Err(VfsdError::Worker { code, message });
            }
        }
    }
}

fn capture_prompted_credentials(reply: &PromptReply, slot: &mut Option<PromptedCredentials>) {
    if let PromptReply::Credentials {
        username,
        domain,
        password,
        anonymous,
        scope,
    } = reply
    {
        *slot = Some(PromptedCredentials {
            credentials: Credentials {
                username: username.clone(),
                domain: domain.clone(),
                password: password.clone(),
                anonymous: *anonymous,
            },
            scope: *scope,
        });
    }
}

pub async fn abort_worker_child(stream: &mut Async<StdUnixStream>, child: &mut Child) {
    let _ = with_timeout(
        SHUTDOWN_FRAME_TIMEOUT,
        "shutdown frame",
        write_async_frame(stream, &SupervisorToWorker::Shutdown),
    )
    .await;
    reap_or_kill_child(child, Duration::from_millis(200)).await;
}

pub async fn reap_or_kill_child(child: &mut Child, grace: Duration) {
    let exited = with_timeout(grace, "worker exit", async {
        child.status().await.map_err(|err| VfsdError::Control {
            path: PathBuf::from("worker"),
            message: err.to_string(),
        })
    })
    .await;
    if exited.is_ok() {
        return;
    }
    if let Err(err) = child.kill()
        && err.kind() != io::ErrorKind::InvalidInput
    {
        debug!(%err, pid = child.id(), "failed to kill lingering worker child");
    }
    let _ = with_timeout(CHILD_KILL_WAIT, "worker reap", async {
        child.status().await.map_err(|err| VfsdError::Control {
            path: PathBuf::from("worker"),
            message: err.to_string(),
        })
    })
    .await;
}

async fn with_timeout<T, Fut>(
    duration: Duration,
    stage: &'static str,
    future: Fut,
) -> Result<T, VfsdError>
where
    Fut: Future<Output = Result<T, VfsdError>>,
{
    let timer = Timer::after(duration);
    pin_mut!(future, timer);
    match select(future, timer).await {
        Either::Left((result, _)) => result,
        Either::Right((_, _)) => Err(VfsdError::Timeout { stage }),
    }
}

pub async fn write_async_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), VfsdError> {
    let frame = encode_frame(message)?;
    writer
        .write_all(&frame)
        .await
        .map_err(spiral_vfs_common::IpcError::Io)?;
    writer
        .flush()
        .await
        .map_err(spiral_vfs_common::IpcError::Io)?;
    Ok(())
}

pub async fn read_async_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
) -> Result<T, VfsdError> {
    let mut header = [0_u8; 4];
    reader
        .read_exact(&mut header)
        .await
        .map_err(spiral_vfs_common::IpcError::Io)?;
    let len = parse_frame_len(header)?;
    let mut payload = Zeroizing::new(vec![0_u8; len]);
    reader
        .read_exact(&mut payload)
        .await
        .map_err(spiral_vfs_common::IpcError::Io)?;
    Ok(decode_frame(&payload)?)
}
