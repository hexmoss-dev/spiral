use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::IpAddr;
use std::os::fd::{BorrowedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use rustix::io::{FdFlags, fcntl_getfd, fcntl_setfd};
use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::dbus::{ExportEntry, PromptReply, PromptRequest};
use crate::uri::RemoteUri;

pub const BOOTSTRAP_FD_FLAG: &str = "--bootstrap-fd";
pub const MAX_FRAME_LEN: usize = 1024 * 1024;

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC frame length {len} exceeds limit of {MAX_FRAME_LEN} bytes")]
    FrameTooLarge { len: usize },
    #[error("IPC frame is empty")]
    EmptyFrame,
    #[error("IPC serialization failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("IPC I/O failed: {0}")]
    Io(#[from] io::Error),
    #[error("socket descriptor control failed: {0}")]
    Errno(#[from] rustix::io::Errno),
    #[error("missing {BOOTSTRAP_FD_FLAG} argument")]
    MissingBootstrapFd,
    #[error("duplicate {BOOTSTRAP_FD_FLAG} argument")]
    DuplicateBootstrapFd,
    #[error("invalid {BOOTSTRAP_FD_FLAG} value: {0}")]
    InvalidBootstrapFd(String),
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Credentials {
    pub username: String,
    pub domain: String,
    pub password: String,
    pub anonymous: bool,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .field("domain", &self.domain)
            .field("password", &"[redacted]")
            .field("anonymous", &self.anonymous)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerCapabilities {
    pub can_copy_range: bool,
    pub has_random_write: bool,
    pub has_xattrs: bool,
    pub is_read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum WorkerMode {
    Mount {
        mount_path: PathBuf,
        control_socket: PathBuf,
        spool_dir: PathBuf,
    },
    ListExports,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct BootstrapPayload {
    #[zeroize(skip)]
    pub uri: RemoteUri,
    #[zeroize(skip)]
    pub mode: WorkerMode,
    pub credentials: Option<Credentials>,
    #[zeroize(skip)]
    pub options: BTreeMap<String, String>,
    #[zeroize(skip)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_addrs: Vec<IpAddr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SupervisorToWorker {
    Bootstrap(Box<BootstrapPayload>),
    PromptReply { reply: PromptReply },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerToSupervisor {
    Prompt { request: PromptRequest },
    Ready { capabilities: WorkerCapabilities },
    Exports { entries: Vec<ExportEntry> },
    Error { code: String, message: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum ControlRequest {
    Unmount { force: bool },
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ControlResponse {
    Ok,
    Alive {
        mount_id: String,
        uri: String,
        capabilities: WorkerCapabilities,
    },
    Error {
        message: String,
    },
}

pub fn encode_frame<T: Serialize>(message: &T) -> Result<Zeroizing<Vec<u8>>, IpcError> {
    let payload = Zeroizing::new(serde_json::to_vec(message)?);
    if payload.len() > MAX_FRAME_LEN {
        return Err(IpcError::FrameTooLarge { len: payload.len() });
    }
    let header_len =
        u32::try_from(payload.len()).map_err(|_| IpcError::FrameTooLarge { len: payload.len() })?;
    let mut frame = Zeroizing::new(Vec::with_capacity(4 + payload.len()));
    frame.extend_from_slice(&header_len.to_be_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

pub fn decode_frame<T: DeserializeOwned>(payload: &[u8]) -> Result<T, IpcError> {
    if payload.is_empty() {
        return Err(IpcError::EmptyFrame);
    }
    if payload.len() > MAX_FRAME_LEN {
        return Err(IpcError::FrameTooLarge { len: payload.len() });
    }
    Ok(serde_json::from_slice(payload)?)
}

pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, message: &T) -> Result<(), IpcError> {
    let frame = encode_frame(message)?;
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

pub fn parse_frame_len(header: [u8; 4]) -> Result<usize, IpcError> {
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        return Err(IpcError::EmptyFrame);
    }
    if len > MAX_FRAME_LEN {
        return Err(IpcError::FrameTooLarge { len });
    }
    Ok(len)
}

pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, IpcError> {
    let mut header = [0_u8; 4];
    reader.read_exact(&mut header)?;
    let len = parse_frame_len(header)?;
    let mut payload = Zeroizing::new(vec![0_u8; len]);
    reader.read_exact(&mut payload)?;
    decode_frame(&payload)
}

pub fn create_bootstrap_socketpair() -> Result<(UnixStream, UnixStream), IpcError> {
    let (supervisor, worker) = socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    Ok((UnixStream::from(supervisor), UnixStream::from(worker)))
}

pub fn set_cloexec(fd: BorrowedFd<'_>, cloexec: bool) -> Result<(), IpcError> {
    let mut flags = fcntl_getfd(fd)?;
    flags.set(FdFlags::CLOEXEC, cloexec);
    fcntl_setfd(fd, flags)?;
    Ok(())
}

pub fn parse_bootstrap_fd<I, S>(args: I) -> Result<RawFd, IpcError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut iter = args.into_iter();
    let mut found = None;
    while let Some(arg) = iter.next() {
        let Some(text) = arg.as_ref().to_str() else {
            continue;
        };
        let raw_value = if text == BOOTSTRAP_FD_FLAG {
            let next = iter.next().ok_or(IpcError::MissingBootstrapFd)?;
            next.as_ref().to_string_lossy().into_owned()
        } else if let Some(rest) = text.strip_prefix("--bootstrap-fd=") {
            rest.to_owned()
        } else {
            continue;
        };
        if found.is_some() {
            return Err(IpcError::DuplicateBootstrapFd);
        }
        let fd: RawFd = raw_value
            .parse()
            .map_err(|_| IpcError::InvalidBootstrapFd(raw_value.clone()))?;
        if fd <= 2 {
            return Err(IpcError::InvalidBootstrapFd(raw_value));
        }
        found = Some(fd);
    }
    found.ok_or(IpcError::MissingBootstrapFd)
}

#[cfg(test)]
mod tests;
