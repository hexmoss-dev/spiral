use std::os::fd::{AsFd, IntoRawFd};

use rfuse3::raw::{Filesystem, Request};
use rustix::io::{FdFlags, fcntl_getfd};
use spiral_vfs_common::{IpcError, create_bootstrap_socketpair, set_cloexec};

use super::{DeferredAdapter, WorkerError, adopt_bootstrap_stream};
use crate::backend::{
    BackendCapabilities, DirEntry, FsStats, NodeAttr, OpenHandle, ReadHandle, RemoteId, SetAttr,
    VfsBackend, WriteHandle,
};
use crate::error::{VfsError, VfsResult};
use crate::inode::ROOT_INO;

struct DummyBackend;

#[async_trait::async_trait]
impl VfsBackend for DummyBackend {
    fn root_id(&self) -> RemoteId {
        RemoteId::from_u64(1)
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::default()
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        Err(VfsError::Unsupported)
    }

    async fn lookup(&self, _parent: &RemoteId, _name: &str) -> VfsResult<NodeAttr> {
        Err(VfsError::Unsupported)
    }

    async fn getattr(&self, _id: &RemoteId) -> VfsResult<NodeAttr> {
        Err(VfsError::Unsupported)
    }

    async fn readdir(&self, _id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        Err(VfsError::Unsupported)
    }

    async fn open_read(&self, _id: &RemoteId) -> VfsResult<ReadHandle> {
        Err(VfsError::Unsupported)
    }

    async fn read(&self, _handle: ReadHandle, _offset: u64, _size: u32) -> VfsResult<bytes::Bytes> {
        Err(VfsError::Unsupported)
    }

    async fn open_write(&self, _id: &RemoteId, _flags: u32) -> VfsResult<WriteHandle> {
        Err(VfsError::Unsupported)
    }

    async fn write(
        &self,
        _handle: WriteHandle,
        _offset: u64,
        _data: bytes::Bytes,
    ) -> VfsResult<u32> {
        Err(VfsError::Unsupported)
    }

    async fn flush(&self, _handle: WriteHandle) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    async fn fsync(&self, _handle: WriteHandle, _datasync: bool) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    async fn release(&self, _handle: OpenHandle) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    async fn create(
        &self,
        _parent: &RemoteId,
        _name: &str,
        _mode: u32,
        _flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)> {
        Err(VfsError::Unsupported)
    }

    async fn setattr(&self, _id: &RemoteId, _attr: SetAttr) -> VfsResult<NodeAttr> {
        Err(VfsError::Unsupported)
    }

    async fn unlink(&self, _parent: &RemoteId, _name: &str) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    async fn mkdir(&self, _parent: &RemoteId, _name: &str, _mode: u32) -> VfsResult<NodeAttr> {
        Err(VfsError::Unsupported)
    }

    async fn rmdir(&self, _parent: &RemoteId, _name: &str) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }

    async fn rename(
        &self,
        _old_parent: &RemoteId,
        _old_name: &str,
        _new_parent: &RemoteId,
        _new_name: &str,
        _flags: u32,
    ) -> VfsResult<()> {
        Err(VfsError::Unsupported)
    }
}

#[tokio::test]
async fn adopt_bootstrap_stream_validates_descriptor_and_sets_cloexec() {
    let invalid = adopt_bootstrap_stream(-1);
    assert!(matches!(invalid, Err(WorkerError::Ipc(IpcError::Errno(_)))));

    let (_peer_a, worker_clear) = create_bootstrap_socketpair().expect("socketpair");
    set_cloexec(worker_clear.as_fd(), false).expect("clear cloexec");
    let raw_clear = worker_clear.into_raw_fd();
    let adopted_clear = adopt_bootstrap_stream(raw_clear).expect("valid fd without cloexec adopts");
    assert!(
        fcntl_getfd(&adopted_clear)
            .expect("getfd")
            .contains(FdFlags::CLOEXEC)
    );

    let (_peer_b, worker_cloexec) = create_bootstrap_socketpair().expect("socketpair");
    let raw_cloexec = worker_cloexec.into_raw_fd();
    let adopted_cloexec =
        adopt_bootstrap_stream(raw_cloexec).expect("valid fd with cloexec adopts");
    assert!(
        fcntl_getfd(&adopted_cloexec)
            .expect("getfd")
            .contains(FdFlags::CLOEXEC)
    );
}

#[tokio::test]
async fn deferred_adapter_serves_root_getattr_only_before_attach() {
    let deferred = DeferredAdapter::<DummyBackend>::new(1000, 1000);
    let req = Request {
        unique: 1,
        uid: 1000,
        gid: 1000,
        pid: 1000,
    };

    let root_attr = deferred
        .getattr(req, ROOT_INO, None, 0)
        .await
        .expect("root getattr succeeds before attach");
    assert_eq!(root_attr.attr.ino, ROOT_INO);
    assert_eq!(root_attr.attr.perm, 0o500);

    assert_eq!(
        deferred
            .getattr(req, ROOT_INO + 1, None, 0)
            .await
            .expect_err("non-root getattr returns EAGAIN before attach"),
        libc::EAGAIN.into()
    );
}
