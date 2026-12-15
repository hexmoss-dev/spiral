use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use spiral_vfs_common::WorkerCapabilities;
use tokio::sync::mpsc;

use crate::error::{VfsError, VfsResult};

/// Opaque per-object backend identifier.
///
/// Identifiers must be unique per underlying object, remain stable across renames,
/// and never be reused for a distinct newly created object. Path-addressed protocols
/// should map paths to internal monotonic IDs instead of encoding mutable paths here.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct RemoteId(pub Vec<u8>);

impl RemoteId {
    pub fn root() -> Self {
        Self(b"/".to_vec())
    }

    pub fn from_bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    pub fn from_u64(value: u64) -> Self {
        Self(value.to_le_bytes().to_vec())
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.0).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    File,
    Directory,
    Symlink,
}

impl NodeKind {
    pub(crate) const fn to_fuse(self) -> rfuse3::FileType {
        match self {
            Self::File => rfuse3::FileType::RegularFile,
            Self::Directory => rfuse3::FileType::Directory,
            Self::Symlink => rfuse3::FileType::Symlink,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timestamp {
    pub secs: i64,
    pub nanos: u32,
}

impl Timestamp {
    pub const fn new(secs: i64, nanos: u32) -> Self {
        Self { secs, nanos }
    }

    pub(crate) fn to_fuse(self) -> rfuse3::Timestamp {
        rfuse3::Timestamp::new(self.secs, self.nanos)
    }

    pub(crate) const fn from_fuse(ts: rfuse3::Timestamp) -> Self {
        Self {
            secs: ts.sec,
            nanos: ts.nsec,
        }
    }
}

impl From<SystemTime> for Timestamp {
    fn from(time: SystemTime) -> Self {
        match time.duration_since(UNIX_EPOCH) {
            Ok(delta) => Self {
                secs: i64::try_from(delta.as_secs()).unwrap_or(i64::MAX),
                nanos: delta.subsec_nanos(),
            },
            Err(err) => {
                let delta = err.duration();
                let secs = i64::try_from(delta.as_secs()).unwrap_or(i64::MAX);
                if delta.subsec_nanos() == 0 {
                    Self {
                        secs: secs.saturating_neg(),
                        nanos: 0,
                    }
                } else {
                    Self {
                        secs: secs.saturating_neg().saturating_sub(1),
                        nanos: 1_000_000_000 - delta.subsec_nanos(),
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeAttr {
    pub id: RemoteId,
    pub kind: NodeKind,
    pub size: u64,
    pub perm: u16,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub atime: Timestamp,
    pub mtime: Timestamp,
    pub ctime: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub attr: NodeAttr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FsStats {
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub bsize: u32,
    pub namelen: u32,
    pub frsize: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SetAttr {
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub size: Option<u64>,
    pub atime: Option<Timestamp>,
    pub mtime: Option<Timestamp>,
    pub ctime: Option<Timestamp>,
}

impl From<rfuse3::SetAttr> for SetAttr {
    fn from(raw: rfuse3::SetAttr) -> Self {
        Self {
            mode: raw.mode,
            uid: raw.uid,
            gid: raw.gid,
            size: raw.size,
            atime: raw.atime.map(Timestamp::from_fuse),
            mtime: raw.mtime.map(Timestamp::from_fuse),
            ctime: raw.ctime.map(Timestamp::from_fuse),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReadHandle(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WriteHandle(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenHandle {
    Read(ReadHandle),
    Write(WriteHandle),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub can_copy_range: bool,
    pub has_random_write: bool,
    pub has_xattrs: bool,
    pub is_read_only: bool,
}

impl From<BackendCapabilities> for WorkerCapabilities {
    fn from(caps: BackendCapabilities) -> Self {
        Self {
            can_copy_range: caps.can_copy_range,
            has_random_write: caps.has_random_write,
            has_xattrs: caps.has_xattrs,
            is_read_only: caps.is_read_only,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendEvent {
    InvalidateInode { id: RemoteId },
    InvalidateEntry { parent: RemoteId, name: String },
    InvalidateDir { id: RemoteId },
    FatalDisconnect { reason: String },
}

pub type EventSender = mpsc::UnboundedSender<BackendEvent>;
pub type EventReceiver = mpsc::UnboundedReceiver<BackendEvent>;

pub fn event_channel() -> (EventSender, EventReceiver) {
    mpsc::unbounded_channel()
}

/// Async protocol backend wrapped by [`crate::FuseAdapter`].
///
/// Every returned [`NodeAttr::id`] must obey the stability and non-reuse contract on [`RemoteId`].
#[async_trait]
pub trait VfsBackend: Send + Sync + 'static {
    fn root_id(&self) -> RemoteId;
    fn capabilities(&self) -> BackendCapabilities;
    async fn statfs(&self) -> VfsResult<FsStats>;
    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr>;
    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr>;
    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>>;
    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle>;
    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes>;
    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle>;
    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32>;
    async fn flush(&self, handle: WriteHandle) -> VfsResult<()>;
    async fn fsync(&self, handle: WriteHandle, datasync: bool) -> VfsResult<()>;
    async fn release(&self, handle: OpenHandle) -> VfsResult<()>;
    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        mode: u32,
        flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)>;
    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr>;
    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()>;
    async fn mkdir(&self, parent: &RemoteId, name: &str, mode: u32) -> VfsResult<NodeAttr>;
    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()>;
    async fn rename(
        &self,
        old_parent: &RemoteId,
        old_name: &str,
        new_parent: &RemoteId,
        new_name: &str,
        flags: u32,
    ) -> VfsResult<()>;

    async fn readlink(&self, _id: &RemoteId) -> VfsResult<Bytes> {
        Err(VfsError::Unsupported)
    }

    fn forget_node(&self, _id: &RemoteId) {}

    async fn copy_file_range(
        &self,
        _src: ReadHandle,
        _src_off: u64,
        _dst: WriteHandle,
        _dst_off: u64,
        _len: u64,
    ) -> VfsResult<u64> {
        Err(VfsError::Unsupported)
    }
}
