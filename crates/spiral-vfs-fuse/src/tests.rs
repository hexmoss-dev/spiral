use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Read as _;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use rfuse3::raw::{Filesystem, Request, Session};
use spiral_vfs_common::{
    BootstrapPayload, ControlRequest, ControlResponse, ExportEntry, PromptReply, PromptRequest,
    RemoteUri, Scheme, SupervisorToWorker, WorkerCapabilities, WorkerMode, WorkerToSupervisor,
    create_bootstrap_socketpair, read_frame, write_frame,
};

use crate::backend::{
    BackendCapabilities, BackendEvent, DirEntry, FsStats, NodeAttr, NodeKind, OpenHandle,
    ReadHandle, RemoteId, SetAttr, Timestamp, VfsBackend, WriteHandle,
};
use crate::cache::MetadataCache;
use crate::error::{VfsError, VfsResult};
use crate::fs::{FuseAdapter, FuseConfig, build_mount_options};
use crate::inode::{InodeTable, ROOT_INO};
use crate::name::validate_entry_name;
use crate::retry::{BackoffConfig, reconnect_with_backoff};
use crate::sandbox::{SandboxError, SandboxPaths, SandboxProfile, apply_sandbox};
use crate::spool::{SpoolConfig, SpoolFile};
use crate::worker::{ConnectRequest, ConnectedBackend, PromptChannel, WorkerError, WorkerFactory};

#[derive(Clone)]
struct MemNode {
    id: u64,
    kind: NodeKind,
    perm: u16,
    data: Vec<u8>,
    children: BTreeMap<String, u64>,
}

impl MemNode {
    fn attr(&self) -> NodeAttr {
        let size = u64::try_from(self.data.len()).expect("len fits in u64");
        NodeAttr {
            id: RemoteId::from_u64(self.id),
            kind: self.kind,
            size,
            perm: self.perm,
            nlink: if self.kind == NodeKind::Directory {
                2
            } else {
                1
            },
            uid: 0,
            gid: 0,
            atime: Timestamp::default(),
            mtime: Timestamp::default(),
            ctime: Timestamp::default(),
        }
    }
}

struct MemState {
    next_id: u64,
    next_handle: u64,
    nodes: BTreeMap<u64, MemNode>,
    read_handles: BTreeMap<u64, u64>,
    write_handles: BTreeMap<u64, u64>,
    injected_entries: Vec<String>,
    lookup_error: Option<VfsError>,
    lookup_delay: Duration,
    flush_error: Option<VfsError>,
}

impl Default for MemState {
    fn default() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            1,
            MemNode {
                id: 1,
                kind: NodeKind::Directory,
                perm: 0o755,
                data: Vec::new(),
                children: BTreeMap::new(),
            },
        );
        Self {
            next_id: 2,
            next_handle: 1,
            nodes,
            read_handles: BTreeMap::new(),
            write_handles: BTreeMap::new(),
            injected_entries: Vec::new(),
            lookup_error: None,
            lookup_delay: Duration::ZERO,
            flush_error: None,
        }
    }
}

#[derive(Clone)]
struct InMemoryBackend {
    state: Arc<Mutex<MemState>>,
    caps: BackendCapabilities,
    lookup_calls: Arc<AtomicUsize>,
    getattr_calls: Arc<AtomicUsize>,
    released_handles: Arc<AtomicUsize>,
    forgotten: Arc<Mutex<Vec<RemoteId>>>,
}

impl InMemoryBackend {
    fn new(caps: BackendCapabilities) -> Self {
        Self {
            state: Arc::new(Mutex::new(MemState::default())),
            caps,
            lookup_calls: Arc::new(AtomicUsize::new(0)),
            getattr_calls: Arc::new(AtomicUsize::new(0)),
            released_handles: Arc::new(AtomicUsize::new(0)),
            forgotten: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn decode_id(id: &RemoteId) -> VfsResult<u64> {
        let bytes: [u8; 8] = id.as_bytes().try_into().map_err(|_| VfsError::Stale)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn insert_file(&self, parent: u64, name: &str, content: &[u8]) -> u64 {
        let mut state = self.state.lock().expect("lock");
        let id = state.next_id;
        state.next_id += 1;
        state.nodes.insert(
            id,
            MemNode {
                id,
                kind: NodeKind::File,
                perm: 0o644,
                data: content.to_vec(),
                children: BTreeMap::new(),
            },
        );
        state
            .nodes
            .get_mut(&parent)
            .expect("parent")
            .children
            .insert(name.to_owned(), id);
        id
    }

    fn insert_symlink(&self, parent: u64, name: &str, target: &[u8]) -> u64 {
        let mut state = self.state.lock().expect("lock");
        let id = state.next_id;
        state.next_id += 1;
        state.nodes.insert(
            id,
            MemNode {
                id,
                kind: NodeKind::Symlink,
                perm: 0o777,
                data: target.to_vec(),
                children: BTreeMap::new(),
            },
        );
        state
            .nodes
            .get_mut(&parent)
            .expect("parent")
            .children
            .insert(name.to_owned(), id);
        id
    }
}

#[async_trait]
impl VfsBackend for InMemoryBackend {
    fn root_id(&self) -> RemoteId {
        RemoteId::from_u64(1)
    }

    fn capabilities(&self) -> BackendCapabilities {
        self.caps
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        Ok(FsStats {
            blocks: 1024,
            bfree: 512,
            bavail: 512,
            files: 1024,
            ffree: 512,
            bsize: 4096,
            namelen: 255,
            frsize: 4096,
        })
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        self.lookup_calls.fetch_add(1, Ordering::SeqCst);
        let (delay, injected_err) = {
            let state = self.state.lock().expect("lock");
            (state.lookup_delay, state.lookup_error.clone())
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some(err) = injected_err {
            return Err(err);
        }
        let parent_id = Self::decode_id(parent)?;
        let state = self.state.lock().expect("lock");
        let dir = state.nodes.get(&parent_id).ok_or(VfsError::NotFound)?;
        let child_id = dir.children.get(name).ok_or(VfsError::NotFound)?;
        Ok(state.nodes.get(child_id).ok_or(VfsError::Stale)?.attr())
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        self.getattr_calls.fetch_add(1, Ordering::SeqCst);
        let node_id = Self::decode_id(id)?;
        let state = self.state.lock().expect("lock");
        Ok(state.nodes.get(&node_id).ok_or(VfsError::NotFound)?.attr())
    }

    async fn readlink(&self, id: &RemoteId) -> VfsResult<Bytes> {
        let node_id = Self::decode_id(id)?;
        let state = self.state.lock().expect("lock");
        let node = state.nodes.get(&node_id).ok_or(VfsError::NotFound)?;
        if node.kind != NodeKind::Symlink {
            return Err(VfsError::InvalidInput("not a symlink".to_owned()));
        }
        Ok(Bytes::copy_from_slice(&node.data))
    }

    fn forget_node(&self, id: &RemoteId) {
        self.forgotten.lock().expect("lock").push(id.clone());
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let dir_id = Self::decode_id(id)?;
        let state = self.state.lock().expect("lock");
        let dir = state.nodes.get(&dir_id).ok_or(VfsError::NotFound)?;
        let mut out: Vec<DirEntry> = dir
            .children
            .iter()
            .filter_map(|(name, child_id)| {
                Some(DirEntry {
                    name: name.clone(),
                    attr: state.nodes.get(child_id)?.attr(),
                })
            })
            .collect();
        for (idx, bad) in state.injected_entries.iter().enumerate() {
            out.push(DirEntry {
                name: bad.clone(),
                attr: NodeAttr {
                    id: RemoteId::from_u64(9000 + idx as u64),
                    kind: NodeKind::File,
                    size: 0,
                    perm: 0o644,
                    nlink: 1,
                    uid: 0,
                    gid: 0,
                    atime: Timestamp::default(),
                    mtime: Timestamp::default(),
                    ctime: Timestamp::default(),
                },
            });
        }
        Ok(out)
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let node_id = Self::decode_id(id)?;
        let mut state = self.state.lock().expect("lock");
        if !state.nodes.contains_key(&node_id) {
            return Err(VfsError::NotFound);
        }
        let handle = state.next_handle;
        state.next_handle += 1;
        state.read_handles.insert(handle, node_id);
        Ok(ReadHandle(handle))
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        let state = self.state.lock().expect("lock");
        let node_id = state.read_handles.get(&handle.0).ok_or(VfsError::Stale)?;
        let node = state.nodes.get(node_id).ok_or(VfsError::Stale)?;
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        if start >= node.data.len() {
            return Ok(Bytes::new());
        }
        let end = start.saturating_add(size as usize).min(node.data.len());
        Ok(Bytes::copy_from_slice(&node.data[start..end]))
    }

    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle> {
        let node_id = Self::decode_id(id)?;
        let mut state = self.state.lock().expect("lock");
        let node = state.nodes.get_mut(&node_id).ok_or(VfsError::NotFound)?;
        if flags.cast_signed() & libc::O_TRUNC != 0 {
            node.data.clear();
        }
        let handle = state.next_handle;
        state.next_handle += 1;
        state.write_handles.insert(handle, node_id);
        Ok(WriteHandle(handle))
    }

    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32> {
        let mut state = self.state.lock().expect("lock");
        let node_id = *state.write_handles.get(&handle.0).ok_or(VfsError::Stale)?;
        let node = state.nodes.get_mut(&node_id).ok_or(VfsError::Stale)?;
        let start = usize::try_from(offset).map_err(|_| VfsError::NoSpace)?;
        let end = start.checked_add(data.len()).ok_or(VfsError::NoSpace)?;
        if node.data.len() < end {
            node.data.resize(end, 0);
        }
        node.data[start..end].copy_from_slice(&data);
        u32::try_from(data.len()).map_err(|_| VfsError::InvalidInput("write too large".into()))
    }

    async fn flush(&self, _handle: WriteHandle) -> VfsResult<()> {
        let state = self.state.lock().expect("lock");
        match &state.flush_error {
            Some(err) => Err(err.clone()),
            None => Ok(()),
        }
    }

    async fn fsync(&self, _handle: WriteHandle, _datasync: bool) -> VfsResult<()> {
        Ok(())
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        let mut state = self.state.lock().expect("lock");
        match handle {
            OpenHandle::Read(rh) => {
                state.read_handles.remove(&rh.0);
            }
            OpenHandle::Write(wh) => {
                state.write_handles.remove(&wh.0);
            }
        }
        self.released_handles.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        mode: u32,
        _flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)> {
        let parent_id = Self::decode_id(parent)?;
        let mut state = self.state.lock().expect("lock");
        let id = state.next_id;
        state.next_id += 1;
        let perm = u16::try_from(mode & 0o777).unwrap_or(0o644);
        let node = MemNode {
            id,
            kind: NodeKind::File,
            perm,
            data: Vec::new(),
            children: BTreeMap::new(),
        };
        let attr = node.attr();
        state.nodes.insert(id, node);
        state
            .nodes
            .get_mut(&parent_id)
            .ok_or(VfsError::NotFound)?
            .children
            .insert(name.to_owned(), id);
        let handle = state.next_handle;
        state.next_handle += 1;
        state.write_handles.insert(handle, id);
        Ok((attr, WriteHandle(handle)))
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let node_id = Self::decode_id(id)?;
        let mut state = self.state.lock().expect("lock");
        let node = state.nodes.get_mut(&node_id).ok_or(VfsError::NotFound)?;
        if let Some(size) = attr.size {
            let len = usize::try_from(size).map_err(|_| VfsError::NoSpace)?;
            node.data.resize(len, 0);
        }
        if let Some(mode) = attr.mode {
            node.perm = u16::try_from(mode & 0o777).unwrap_or(node.perm);
        }
        Ok(node.attr())
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let parent_id = Self::decode_id(parent)?;
        let mut state = self.state.lock().expect("lock");
        state
            .nodes
            .get_mut(&parent_id)
            .ok_or(VfsError::NotFound)?
            .children
            .remove(name)
            .ok_or(VfsError::NotFound)?;
        Ok(())
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, mode: u32) -> VfsResult<NodeAttr> {
        let parent_id = Self::decode_id(parent)?;
        let mut state = self.state.lock().expect("lock");
        if state
            .nodes
            .get(&parent_id)
            .ok_or(VfsError::NotFound)?
            .children
            .contains_key(name)
        {
            return Err(VfsError::AlreadyExists);
        }
        let id = state.next_id;
        state.next_id += 1;
        let node = MemNode {
            id,
            kind: NodeKind::Directory,
            perm: u16::try_from(mode & 0o777).unwrap_or(0o755),
            data: Vec::new(),
            children: BTreeMap::new(),
        };
        let attr = node.attr();
        state.nodes.insert(id, node);
        state
            .nodes
            .get_mut(&parent_id)
            .ok_or(VfsError::NotFound)?
            .children
            .insert(name.to_owned(), id);
        Ok(attr)
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let parent_id = Self::decode_id(parent)?;
        let mut state = self.state.lock().expect("lock");
        let child_id = *state
            .nodes
            .get(&parent_id)
            .ok_or(VfsError::NotFound)?
            .children
            .get(name)
            .ok_or(VfsError::NotFound)?;
        let child = state.nodes.get(&child_id).ok_or(VfsError::NotFound)?;
        if child.kind != NodeKind::Directory {
            return Err(VfsError::NotDirectory);
        }
        if !child.children.is_empty() {
            return Err(VfsError::DirectoryNotEmpty);
        }
        state
            .nodes
            .get_mut(&parent_id)
            .expect("parent")
            .children
            .remove(name);
        Ok(())
    }

    async fn rename(
        &self,
        old_parent: &RemoteId,
        old_name: &str,
        new_parent: &RemoteId,
        new_name: &str,
        _flags: u32,
    ) -> VfsResult<()> {
        let old_dir = Self::decode_id(old_parent)?;
        let new_dir = Self::decode_id(new_parent)?;
        let mut state = self.state.lock().expect("lock");
        let child_id = state
            .nodes
            .get_mut(&old_dir)
            .ok_or(VfsError::NotFound)?
            .children
            .remove(old_name)
            .ok_or(VfsError::NotFound)?;
        state
            .nodes
            .get_mut(&new_dir)
            .ok_or(VfsError::NotFound)?
            .children
            .insert(new_name.to_owned(), child_id);
        Ok(())
    }

    async fn copy_file_range(
        &self,
        src: ReadHandle,
        src_off: u64,
        dst: WriteHandle,
        dst_off: u64,
        len: u64,
    ) -> VfsResult<u64> {
        let len_u32 = u32::try_from(len).unwrap_or(u32::MAX);
        let chunk = self.read(src, src_off, len_u32).await?;
        let written = self.write(dst, dst_off, chunk).await?;
        Ok(u64::from(written))
    }
}

fn next_req() -> Request {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    Request {
        unique: NEXT.fetch_add(1, Ordering::Relaxed),
        uid: 1000,
        gid: 1000,
        pid: 1000,
    }
}

fn rw_caps() -> BackendCapabilities {
    BackendCapabilities {
        can_copy_range: true,
        has_random_write: true,
        has_xattrs: false,
        is_read_only: false,
    }
}

#[tokio::test]
async fn sanitizer_rejects_and_filters_unsafe_entry_names() {
    for bad in ["", ".", "..", "dir/file", "bad\0name"] {
        assert_eq!(
            validate_entry_name(bad)
                .expect_err("expected error")
                .to_errno(),
            libc::EINVAL
        );
    }
    let backend = InMemoryBackend::new(rw_caps());
    backend.insert_file(1, "clean.txt", b"ok");
    backend.state.lock().expect("lock").injected_entries = vec![
        String::new(),
        ".".into(),
        "..".into(),
        "a/b".into(),
        "x\0y".into(),
    ];
    let adapter = FuseAdapter::new(backend, FuseConfig::default());
    assert_eq!(
        adapter
            .lookup(next_req(), ROOT_INO, OsStr::new("../etc"))
            .await
            .expect_err("expected error"),
        libc::EINVAL.into()
    );
    let dir = adapter
        .opendir(next_req(), ROOT_INO, 0)
        .await
        .expect("opendir");
    let reply = adapter
        .readdirplus(next_req(), ROOT_INO, dir.fh, 0, 0)
        .await
        .expect("readdirplus");
    let names: Vec<String> = reply
        .entries
        .map(|item| item.expect("entry").name.to_string_lossy().into_owned())
        .collect()
        .await;
    assert_eq!(names, vec![".", "..", "clean.txt"]);
    adapter
        .releasedir(next_req(), ROOT_INO, dir.fh, 0)
        .await
        .expect("releasedir");
}

#[tokio::test]
async fn inodes_stay_monotonic_and_valid_across_rename_while_open() {
    let backend = InMemoryBackend::new(rw_caps());
    let adapter = FuseAdapter::new(backend, FuseConfig::default());

    let created = adapter
        .create(
            next_req(),
            ROOT_INO,
            OsStr::new("draft.txt"),
            0o644,
            libc::O_RDWR.cast_unsigned(),
        )
        .await
        .expect("create");
    let original_ino = created.attr.ino;
    assert!(original_ino > ROOT_INO);

    adapter
        .write(next_req(), original_ino, created.fh, 0, b"hello", 0, 0)
        .await
        .expect("write before rename");
    adapter
        .rename(
            next_req(),
            ROOT_INO,
            OsStr::new("draft.txt"),
            ROOT_INO,
            OsStr::new("published.txt"),
        )
        .await
        .expect("rename");
    adapter
        .write(next_req(), original_ino, created.fh, 5, b" world", 0, 0)
        .await
        .expect("write after rename");
    let read = adapter
        .read(next_req(), original_ino, created.fh, 0, 32)
        .await
        .expect("read after rename");
    assert_eq!(&read.data[..], b"hello world");

    let looked = adapter
        .lookup(next_req(), ROOT_INO, OsStr::new("published.txt"))
        .await
        .expect("lookup renamed");
    assert_eq!(looked.attr.ino, original_ino);
    assert!(
        adapter
            .lookup(next_req(), ROOT_INO, OsStr::new("draft.txt"))
            .await
            .is_err()
    );

    adapter
        .release(next_req(), original_ino, created.fh, 0, 0, true)
        .await
        .expect("release");
    adapter
        .unlink(next_req(), ROOT_INO, OsStr::new("published.txt"))
        .await
        .expect("unlink");
    let recreated = adapter
        .create(
            next_req(),
            ROOT_INO,
            OsStr::new("published.txt"),
            0o644,
            libc::O_WRONLY.cast_unsigned(),
        )
        .await
        .expect("recreate");
    assert!(recreated.attr.ino > original_ino);
}

#[tokio::test]
async fn negative_cache_deduplicates_misses_and_invalidates_on_mutation() {
    let backend = InMemoryBackend::new(rw_caps());
    let adapter = FuseAdapter::new(backend.clone(), FuseConfig::default());

    assert_eq!(
        adapter
            .lookup(next_req(), ROOT_INO, OsStr::new("absent"))
            .await
            .expect_err("expected error"),
        libc::ENOENT.into()
    );
    assert_eq!(
        adapter
            .lookup(next_req(), ROOT_INO, OsStr::new("absent"))
            .await
            .expect_err("expected error"),
        libc::ENOENT.into()
    );
    assert_eq!(backend.lookup_calls.load(Ordering::SeqCst), 1);

    backend.state.lock().expect("lock").lookup_error = Some(VfsError::Io("transient".into()));
    assert_eq!(
        adapter
            .lookup(next_req(), ROOT_INO, OsStr::new("flaky"))
            .await
            .expect_err("expected error"),
        libc::EIO.into()
    );
    backend.state.lock().expect("lock").lookup_error = None;
    assert_eq!(
        adapter
            .lookup(next_req(), ROOT_INO, OsStr::new("flaky"))
            .await
            .expect_err("expected error"),
        libc::ENOENT.into()
    );
    assert_eq!(backend.lookup_calls.load(Ordering::SeqCst), 3);

    let created = adapter
        .create(
            next_req(),
            ROOT_INO,
            OsStr::new("absent"),
            0o644,
            libc::O_WRONLY.cast_unsigned(),
        )
        .await
        .expect("create clears negative entry");
    let found = adapter
        .lookup(next_req(), ROOT_INO, OsStr::new("absent"))
        .await
        .expect("lookup after create");
    assert_eq!(found.attr.ino, created.attr.ino);

    adapter
        .unlink(next_req(), ROOT_INO, OsStr::new("absent"))
        .await
        .expect("unlink");
    assert_eq!(
        adapter
            .lookup(next_req(), ROOT_INO, OsStr::new("absent"))
            .await
            .expect_err("expected error"),
        libc::ENOENT.into()
    );

    assert_eq!(
        adapter.apply_event(BackendEvent::FatalDisconnect {
            reason: "peer reset".into()
        }),
        Some("peer reset".into())
    );
}

#[tokio::test]
async fn metadata_cache_respects_entry_cap() {
    let mut cache = MetadataCache::new(Duration::from_secs(10), 2);
    cache.insert_negative(ROOT_INO, "one");
    cache.insert_negative(ROOT_INO, "two");
    cache.insert_negative(ROOT_INO, "three");
    assert_eq!(cache.lookup_len(), 2);
}

#[test]
fn spool_file_supports_random_write_truncate_and_enforces_cap() {
    let dir = tempfile::tempdir().expect("tempdir");
    let spool_dir = dir.path().join("spool");
    let mut spool = SpoolFile::open(
        &spool_dir,
        SpoolConfig {
            max_bytes: 16,
            min_free_bytes: 0,
        },
    )
    .expect("open spool");
    assert!(
        std::fs::read_dir(&spool_dir)
            .expect("read dir")
            .next()
            .is_none()
    );

    assert_eq!(spool.write_at(4, b"rust").expect("write"), 4);
    assert_eq!(spool.len(), 8);
    assert_eq!(spool.read_at(0, 8).expect("read"), b"\0\0\0\0rust");

    assert_eq!(spool.write_at(0, b"hi").expect("overwrite prefix"), 2);
    spool.truncate(6).expect("shrink");
    assert_eq!(spool.len(), 6);
    assert_eq!(spool.read_at(0, 10).expect("read shrunk"), b"hi\0\0ru");

    let mut streamed = Vec::new();
    spool
        .reader()
        .expect("reader")
        .read_to_end(&mut streamed)
        .expect("read all");
    assert_eq!(streamed, b"hi\0\0ru");

    assert_eq!(spool.write_at(12, b"12345"), Err(VfsError::NoSpace));
    assert_eq!(spool.truncate(17), Err(VfsError::NoSpace));
    assert_eq!(spool.len(), 6);

    let mut strict_free = SpoolFile::open(
        &spool_dir,
        SpoolConfig {
            max_bytes: 1024,
            min_free_bytes: u64::MAX,
        },
    )
    .expect("open strict free spool");
    assert_eq!(strict_free.write_at(0, b"a"), Err(VfsError::NoSpace));
}

#[tokio::test]
async fn flush_propagates_commit_error_and_release_closes_handles() {
    let backend = InMemoryBackend::new(rw_caps());
    backend.state.lock().expect("lock").flush_error = Some(VfsError::NoSpace);
    let adapter = FuseAdapter::new(backend.clone(), FuseConfig::default());

    let created = adapter
        .create(
            next_req(),
            ROOT_INO,
            OsStr::new("upload.bin"),
            0o644,
            libc::O_WRONLY.cast_unsigned(),
        )
        .await
        .expect("create");
    adapter
        .write(
            next_req(),
            created.attr.ino,
            created.fh,
            0,
            b"payload",
            0,
            0,
        )
        .await
        .expect("write");
    assert_eq!(
        adapter
            .read(next_req(), created.attr.ino, created.fh, 0, 4)
            .await
            .expect_err("write-only handle denies reads"),
        libc::EACCES.into()
    );
    assert_eq!(
        adapter
            .flush(next_req(), created.attr.ino, created.fh, 0)
            .await
            .expect_err("expected error"),
        libc::ENOSPC.into()
    );
    adapter
        .release(next_req(), created.attr.ino, created.fh, 0, 0, true)
        .await
        .expect("release");
    assert_eq!(backend.released_handles.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn metadata_timeout_and_interrupt_return_expected_errnos() {
    let backend = InMemoryBackend::new(rw_caps());
    backend.state.lock().expect("lock").lookup_delay = Duration::from_secs(5);
    let config = FuseConfig {
        metadata_timeout: Duration::from_millis(40),
        ..FuseConfig::default()
    };
    let adapter = FuseAdapter::new(backend, config);
    assert_eq!(
        adapter
            .lookup(next_req(), ROOT_INO, OsStr::new("slow"))
            .await
            .expect_err("expected error"),
        libc::ETIMEDOUT.into()
    );

    let cancel_adapter = adapter.clone();
    let req = next_req();
    let unique = req.unique;
    let task = tokio::spawn(async move {
        cancel_adapter
            .lookup(req, ROOT_INO, OsStr::new("cancel-me"))
            .await
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    adapter
        .interrupt(next_req(), unique)
        .await
        .expect("interrupt");
    assert_eq!(
        task.await.expect("join").expect_err("expected error"),
        libc::ECANCELED.into()
    );
}

#[tokio::test]
async fn copy_file_range_copies_bytes_and_honors_capability() {
    let backend = InMemoryBackend::new(rw_caps());
    backend.insert_file(1, "src.bin", b"0123456789");
    let adapter = FuseAdapter::new(backend, FuseConfig::default());
    let src_entry = adapter
        .lookup(next_req(), ROOT_INO, OsStr::new("src.bin"))
        .await
        .expect("src lookup");
    let src_open = adapter
        .open(
            next_req(),
            src_entry.attr.ino,
            libc::O_RDONLY.cast_unsigned(),
        )
        .await
        .expect("src open");
    let dst = adapter
        .create(
            next_req(),
            ROOT_INO,
            OsStr::new("dst.bin"),
            0o644,
            libc::O_RDWR.cast_unsigned(),
        )
        .await
        .expect("dst create");
    let copied = adapter
        .copy_file_range(
            next_req(),
            src_entry.attr.ino,
            src_open.fh,
            2,
            dst.attr.ino,
            dst.fh,
            0,
            5,
            0,
        )
        .await
        .expect("copy_file_range");
    assert_eq!(copied.copied, 5);
    let read = adapter
        .read(next_req(), dst.attr.ino, dst.fh, 0, 10)
        .await
        .expect("read dst");
    assert_eq!(&read.data[..], b"23456");

    let no_copy = FuseAdapter::new(
        InMemoryBackend::new(BackendCapabilities::default()),
        FuseConfig::default(),
    );
    assert_eq!(
        no_copy
            .copy_file_range(next_req(), 1, 1, 0, 2, 2, 0, 4, 0)
            .await
            .expect_err("expected error"),
        libc::EOPNOTSUPP.into()
    );
}

#[tokio::test]
async fn reconnect_backoff_retries_until_success_or_fatal_error() {
    let config = BackoffConfig {
        initial: Duration::from_millis(1),
        max: Duration::from_millis(4),
        max_attempts: 4,
    };
    let attempts = AtomicUsize::new(0);
    let value = reconnect_with_backoff(
        config,
        |err: &VfsError| *err == VfsError::TimedOut,
        |_| async {
            if attempts.fetch_add(1, Ordering::SeqCst) < 2 {
                Err(VfsError::TimedOut)
            } else {
                Ok("connected")
            }
        },
    )
    .await
    .expect("eventually succeeds");
    assert_eq!(value, "connected");
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    let fatal_attempts = AtomicUsize::new(0);
    let err = reconnect_with_backoff(
        config,
        |err: &VfsError| *err == VfsError::TimedOut,
        |_| async {
            fatal_attempts.fetch_add(1, Ordering::SeqCst);
            Err::<(), _>(VfsError::PermissionDenied)
        },
    )
    .await
    .expect_err("expected error");
    assert_eq!(err, VfsError::PermissionDenied);
    assert_eq!(fatal_attempts.load(Ordering::SeqCst), 1);
}

struct ExportStubFactory;

#[async_trait]
impl WorkerFactory for ExportStubFactory {
    type Backend = InMemoryBackend;

    async fn connect(
        &self,
        _request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> Result<ConnectedBackend<Self::Backend>, VfsError> {
        Err(VfsError::Unsupported)
    }

    async fn list_exports(
        &self,
        request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> Result<Vec<ExportEntry>, VfsError> {
        let exec_err = std::process::Command::new("/bin/true")
            .status()
            .expect_err("sandbox blocks execve during list_exports");
        assert_eq!(exec_err.raw_os_error(), Some(libc::EPERM));
        let reply = prompts
            .prompt(PromptRequest::DeviceTrust {
                uri: request.uri.as_str().to_owned(),
                device_name: "nas".to_owned(),
                message: "Confirm share list".to_owned(),
            })
            .await
            .map_err(|err| VfsError::Io(err.to_string()))?;
        match reply {
            PromptReply::Accept { .. } => Ok(vec![ExportEntry {
                name: "media".to_owned(),
                uri: "smb://nas.local/media".to_owned(),
                comment: String::new(),
            }]),
            _ => Err(VfsError::Canceled),
        }
    }
}

fn run_in_subprocess(env_guard: &str, test_name: &str) -> bool {
    run_in_subprocess_with_env(env_guard, test_name, &[])
}

fn run_in_subprocess_with_env(
    env_guard: &str,
    test_name: &str,
    extra_envs: &[(&str, &str)],
) -> bool {
    if std::env::var_os(env_guard).is_some() {
        return false;
    }
    let mut cmd = std::process::Command::new(std::env::current_exe().expect("test exe"));
    cmd.args(["--exact", test_name, "--test-threads=1"])
        .env(env_guard, "1");
    for (key, value) in extra_envs {
        cmd.env(key, value);
    }
    let status = cmd.status().expect("spawn sandbox subprocess");
    assert!(status.success(), "sandbox subprocess exited with {status}");
    true
}

#[tokio::test]
async fn worker_list_exports_handles_interactive_prompt() {
    if run_in_subprocess(
        "SPIRAL_VFS_TEST_LIST_EXPORTS",
        "tests::worker_list_exports_handles_interactive_prompt",
    ) {
        return;
    }
    let (mut supervisor, worker_std) = create_bootstrap_socketpair().expect("socketpair");
    worker_std.set_nonblocking(true).expect("nonblocking");
    let worker_stream = tokio::net::UnixStream::from_std(worker_std).expect("tokio stream");

    let handle = tokio::spawn(crate::worker::run_worker_with_stream(
        worker_stream,
        SandboxProfile::Network,
        ExportStubFactory,
    ));

    let supervisor_task = tokio::task::spawn_blocking(move || {
        write_frame(
            &mut supervisor,
            &SupervisorToWorker::Bootstrap(Box::new(BootstrapPayload {
                uri: RemoteUri::parse("smb://nas.local/").expect("uri"),
                mode: WorkerMode::ListExports,
                credentials: None,
                options: BTreeMap::new(),
                resolved_addrs: Vec::new(),
            })),
        )
        .expect("send bootstrap");
        let prompt: WorkerToSupervisor = read_frame(&mut supervisor).expect("read prompt");
        assert!(matches!(prompt, WorkerToSupervisor::Prompt { .. }));
        write_frame(
            &mut supervisor,
            &SupervisorToWorker::PromptReply {
                reply: PromptReply::Accept { remember: false },
            },
        )
        .expect("send reply");
        let exports: WorkerToSupervisor = read_frame(&mut supervisor).expect("read exports");
        assert_eq!(
            exports,
            WorkerToSupervisor::Exports {
                entries: vec![ExportEntry {
                    name: "media".to_owned(),
                    uri: "smb://nas.local/media".to_owned(),
                    comment: String::new(),
                }],
            }
        );
    });

    supervisor_task.await.expect("supervisor thread");
    handle.await.expect("worker join").expect("worker ok");
}

#[test]
#[expect(
    unsafe_code,
    reason = "probing blocked AF_INET and AF_INET6 syscalls under seccomp"
)]
fn usb_sandbox_blocks_inet_sockets_and_exec_while_allowing_spool() {
    if run_in_subprocess(
        "SPIRAL_VFS_TEST_USB_SANDBOX",
        "tests::usb_sandbox_blocks_inet_sockets_and_exec_while_allowing_spool",
    ) {
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let spool_dir = dir.path().join("spool");
    let outside_file = dir.path().join("outside.txt");
    std::fs::write(&outside_file, b"secret").expect("write outside");
    spiral_vfs_common::ensure_private_dir(&spool_dir).expect("spool dir");

    let ready = Arc::new(std::sync::Barrier::new(2));
    let applied = Arc::new(std::sync::Barrier::new(2));
    let sibling_ready = Arc::clone(&ready);
    let sibling_applied = Arc::clone(&applied);
    let sibling_path = outside_file.clone();
    let sibling = std::thread::spawn(move || {
        sibling_ready.wait();
        sibling_applied.wait();
        std::fs::read(&sibling_path)
    });
    ready.wait();

    let paths = SandboxPaths {
        spool_dir: Some(spool_dir.clone()),
        ssh_dir: None,
        ssh_auth_sock: None,
    };
    let status = apply_sandbox(SandboxProfile::Usb, &paths).expect("apply usb sandbox");
    applied.wait();
    let sibling_read = sibling.join().expect("sibling thread");
    if status.landlock_enforced && status.landlock_all_threads {
        assert_eq!(
            sibling_read
                .expect_err("sibling thread blocked by landlock")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    let mut spool = SpoolFile::open(
        &spool_dir,
        SpoolConfig {
            max_bytes: 64,
            min_free_bytes: 0,
        },
    )
    .expect("spool allowed under sandbox");
    assert_eq!(spool.write_at(0, b"mtp").expect("write spool"), 3);

    // SAFETY: socket(2) with invalid/denied domain reads no pointers and returns -1 on refusal.
    let v4 = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    assert_eq!(v4, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM)
    );

    // SAFETY: same as above for AF_INET6.
    let v6 = unsafe { libc::socket(libc::AF_INET6, libc::SOCK_STREAM, 0) };
    assert_eq!(v6, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM)
    );

    let exec_err = std::process::Command::new("/bin/true")
        .status()
        .expect_err("expected error");
    assert_eq!(exec_err.raw_os_error(), Some(libc::EPERM));
}

#[test]
#[expect(
    unsafe_code,
    reason = "verifying glibc NSS shared libraries can be dlopen-ed after applying the network sandbox"
)]
fn network_sandbox_allows_nss_and_mdns_resolution() {
    use std::ffi::CString;
    use std::os::unix::net::UnixStream as StdUnixStream;

    if run_in_subprocess(
        "SPIRAL_VFS_TEST_NETWORK_SANDBOX",
        "tests::network_sandbox_allows_nss_and_mdns_resolution",
    ) {
        return;
    }

    let nss_modules: Vec<&'static str> = [
        "libnss_myhostname.so.2",
        "libnss_mdns4_minimal.so.2",
        "libnss_mdns_minimal.so.2",
        "libnss_mdns4.so.2",
        "libnss_mdns.so.2",
        "libnss_resolve.so.2",
    ]
    .into_iter()
    .filter(|soname| {
        ["/lib64", "/usr/lib64", "/lib", "/usr/lib"]
            .into_iter()
            .any(|dir| std::path::Path::new(dir).join(soname).exists())
    })
    .collect();

    let dir = tempfile::tempdir().expect("tempdir");
    let outside_file = dir.path().join("outside.txt");
    std::fs::write(&outside_file, b"secret").expect("write outside");

    let paths = SandboxPaths {
        spool_dir: None,
        ssh_dir: None,
        ssh_auth_sock: None,
    };
    let status = apply_sandbox(SandboxProfile::Network, &paths).expect("apply network sandbox");
    let outside_read = std::fs::read(&outside_file);
    if status.landlock_enforced {
        assert_eq!(
            outside_read
                .expect_err("outside file blocked by landlock")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    } else {
        assert!(
            outside_read.is_ok(),
            "landlock blocked outside file while reporting landlock_enforced = false"
        );
    }
    let exec_err = std::process::Command::new("/bin/true")
        .status()
        .expect_err("exec blocked by seccomp");
    assert_eq!(exec_err.raw_os_error(), Some(libc::EPERM));

    for config_path in ["/etc/host.conf", "/etc/ld.so.cache"] {
        if std::path::Path::new(config_path).exists() {
            std::fs::File::open(config_path)
                .unwrap_or_else(|err| panic!("open {config_path} under sandbox failed: {err}"));
        }
    }
    for dir_path in ["/etc/ssl", "/run/systemd/resolve"] {
        if std::path::Path::new(dir_path).is_dir() {
            std::fs::read_dir(dir_path)
                .unwrap_or_else(|err| panic!("read_dir {dir_path} under sandbox failed: {err}"));
        }
    }
    if std::path::Path::new("/run/systemd/resolve/resolv.conf").exists() {
        std::fs::File::open("/run/systemd/resolve/resolv.conf")
            .expect("open /run/systemd/resolve/resolv.conf under sandbox");
    }
    for soname in nss_modules {
        let cname = CString::new(soname).expect("valid soname");
        // SAFETY: cname is a valid NUL-terminated library name and RTLD_LAZY | RTLD_LOCAL is standard.
        let handle = unsafe { libc::dlopen(cname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        assert!(
            !handle.is_null(),
            "dlopen({soname}) failed under network sandbox"
        );
        // SAFETY: handle was just returned non-null by dlopen above.
        unsafe { libc::dlclose(handle) };
    }
    for socket_path in [
        "/run/avahi-daemon/socket",
        "/run/systemd/resolve/io.systemd.Resolve",
        "/run/nscd/socket",
    ] {
        if std::path::Path::new(socket_path).exists() {
            StdUnixStream::connect(socket_path).unwrap_or_else(|err| {
                panic!("connect to {socket_path} under sandbox failed: {err}")
            });
        }
    }
}

#[expect(
    unsafe_code,
    reason = "querying the running kernel Landlock ABI version to verify ABI-gated restrictions"
)]
fn kernel_landlock_abi() -> i64 {
    const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1;
    // SAFETY: Passing NULL attr and size 0 with LANDLOCK_CREATE_RULESET_VERSION reads no memory.
    unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0_usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    }
}

#[test]
fn sandbox_blocks_abstract_and_outside_unix_sockets_while_allowing_configured_sockets() {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{
        SocketAddr as UnixSocketAddr, UnixListener as StdUnixListener, UnixStream as StdUnixStream,
    };

    let guard = "SPIRAL_VFS_TEST_UNIX_SCOPE";
    let test_name =
        "tests::sandbox_blocks_abstract_and_outside_unix_sockets_while_allowing_configured_sockets";
    if std::env::var_os(guard).is_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let outside_sock = dir.path().join("outside.sock");
        let agent_sock = dir.path().join("agent.sock");
        let _outside_listener = StdUnixListener::bind(&outside_sock).expect("bind outside sock");
        let _agent_listener = StdUnixListener::bind(&agent_sock).expect("bind agent sock");

        let abstract_name = format!("spiral-vfs-sandbox-test-{}", std::process::id());
        let abstract_addr =
            UnixSocketAddr::from_abstract_name(&abstract_name).expect("abstract addr");
        let _abstract_listener =
            StdUnixListener::bind_addr(&abstract_addr).expect("bind abstract sock");

        for profile in ["network", "sftp", "usb"] {
            let status = std::process::Command::new(std::env::current_exe().expect("test exe"))
                .args(["--exact", test_name, "--test-threads=1"])
                .env(guard, profile)
                .env("SPIRAL_TEST_OUTSIDE_SOCK", &outside_sock)
                .env("SPIRAL_TEST_AGENT_SOCK", &agent_sock)
                .env("SPIRAL_TEST_ABSTRACT_SOCK", &abstract_name)
                .status()
                .expect("spawn unix-scope sandbox subprocess");
            assert!(
                status.success(),
                "unix-scope subprocess ({profile}) exited with {status}"
            );
        }
        return;
    }

    let profile = match std::env::var(guard).expect("guard set").as_str() {
        "network" => SandboxProfile::Network,
        "sftp" => SandboxProfile::Sftp,
        "usb" => SandboxProfile::Usb,
        other => panic!("unexpected profile {other}"),
    };
    let outside_sock =
        std::path::PathBuf::from(std::env::var_os("SPIRAL_TEST_OUTSIDE_SOCK").expect("outside"));
    let agent_sock =
        std::path::PathBuf::from(std::env::var_os("SPIRAL_TEST_AGENT_SOCK").expect("agent"));
    let abstract_name = std::env::var("SPIRAL_TEST_ABSTRACT_SOCK").expect("abstract");
    let abstract_addr = UnixSocketAddr::from_abstract_name(&abstract_name).expect("abstract addr");

    let paths = SandboxPaths {
        spool_dir: None,
        ssh_dir: None,
        ssh_auth_sock: (profile == SandboxProfile::Sftp).then_some(agent_sock.clone()),
    };
    let abi = kernel_landlock_abi();
    let status = apply_sandbox(profile, &paths).expect("apply sandbox");

    if status.landlock_enforced && abi >= 6 {
        assert_eq!(
            StdUnixStream::connect_addr(&abstract_addr)
                .expect_err("abstract unix socket must be blocked by Landlock scope")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
    if status.landlock_enforced && abi >= 9 {
        assert_eq!(
            StdUnixStream::connect(&outside_sock)
                .expect_err("outside pathname unix socket must be blocked by Landlock ResolveUnix")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    if profile == SandboxProfile::Sftp {
        StdUnixStream::connect(&agent_sock).expect("SFTP sandbox must allow SSH_AUTH_SOCK");
    }
    if matches!(profile, SandboxProfile::Network | SandboxProfile::Sftp) {
        for socket_path in [
            "/run/avahi-daemon/socket",
            "/run/systemd/resolve/io.systemd.Resolve",
            "/run/nscd/socket",
        ] {
            if std::path::Path::new(socket_path).exists() {
                StdUnixStream::connect(socket_path).unwrap_or_else(|err| {
                    panic!("connect to {socket_path} under {profile:?} sandbox failed: {err}")
                });
            }
        }
    }
}

#[tokio::test]
async fn resolve_host_addrs_uses_fallback_ips_when_system_lookup_fails() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    let v6 = IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 7));
    let v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 50, 12));
    let literal = crate::resolve_host_addrs("127.0.0.1", 445, &[v4], Duration::from_secs(2))
        .await
        .expect("ip literal resolves directly");
    assert_eq!(
        literal,
        vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 445)]
    );

    let fallback = crate::resolve_host_addrs(
        "nonexistent.invalid",
        445,
        &[v6, v4, v4],
        Duration::from_secs(2),
    )
    .await
    .expect("fallback ips used when DNS fails");
    assert_eq!(
        fallback,
        vec![SocketAddr::new(v4, 445), SocketAddr::new(v6, 445)]
    );

    let err = crate::resolve_host_addrs("nonexistent.invalid", 445, &[], Duration::from_secs(2))
        .await
        .expect_err("unresolvable host without fallback errors");
    assert!(matches!(err, VfsError::Io(_) | VfsError::TimedOut));

    let blocking_fallback =
        crate::resolve_host_addrs_blocking("nonexistent.invalid", 8080, &[v6, v4])
            .expect("blocking fallback resolves");
    assert_eq!(
        blocking_fallback,
        vec![SocketAddr::new(v4, 8080), SocketAddr::new(v6, 8080)]
    );
    assert!(crate::resolve_host_addrs_blocking("nonexistent.invalid", 8080, &[]).is_err());

    let localhost = crate::resolve_host_addrs("localhost", 445, &[v4], Duration::from_secs(2))
        .await
        .expect("localhost resolves via system lookup");
    assert_ne!(localhost, Vec::<SocketAddr>::new());
    assert!(
        localhost.iter().all(|addr| addr.ip().is_loopback()),
        "expected loopback addresses for localhost, got {localhost:?}"
    );

    let blocking_localhost = crate::resolve_host_addrs_blocking("localhost", 8080, &[v4])
        .expect("blocking localhost resolves via system lookup");
    assert_ne!(blocking_localhost, Vec::<SocketAddr>::new());
    assert!(
        blocking_localhost
            .iter()
            .all(|addr| addr.ip().is_loopback()),
        "expected loopback addresses for blocking localhost, got {blocking_localhost:?}"
    );

    let timed_out_fallback =
        crate::resolve_host_addrs("nonexistent.invalid", 445, &[v4], Duration::ZERO)
            .await
            .expect("timed-out lookup falls back to provided ips");
    assert_eq!(timed_out_fallback, vec![SocketAddr::new(v4, 445)]);

    let timed_out_err = crate::resolve_host_addrs("nonexistent.invalid", 445, &[], Duration::ZERO)
        .await
        .expect_err("timed-out lookup without fallback errors");
    assert!(matches!(
        timed_out_err,
        VfsError::TimedOut | VfsError::Io(_)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fuse_mount_smoke_test_round_trips_io_and_flush_errno() {
    if !std::path::Path::new("/dev/fuse").exists()
        || !std::path::Path::new("/usr/bin/fusermount3").is_file()
    {
        return;
    }
    let mount_dir = tempfile::tempdir().expect("mount tempdir");
    let mount_path = mount_dir.path().to_path_buf();
    let backend = InMemoryBackend::new(rw_caps());
    let config = FuseConfig::default();
    let options = build_mount_options(Scheme::Smb, "smb://nas.local/a,b", &config, false);
    let adapter = FuseAdapter::new(backend.clone(), config);
    let handle = Session::new(options)
        .mount_with_unprivileged(adapter, &mount_path)
        .await
        .expect("mount unprivileged fuse3");

    let check_path = mount_path.clone();
    let backend_ref = backend.clone();
    tokio::task::spawn_blocking(move || {
        let mounts = std::fs::read_to_string("/proc/self/mounts").expect("read mounts");
        let target = check_path.to_string_lossy();
        let line = mounts
            .lines()
            .find(|row| row.contains(target.as_ref()))
            .expect("mount entry present");
        assert!(
            line.contains("fuse.spiral-smb"),
            "unexpected mount line: {line}"
        );
        assert!(line.contains("nosuid"), "missing nosuid: {line}");
        assert!(line.contains("nodev"), "missing nodev: {line}");
        assert!(line.contains("noexec"), "missing noexec: {line}");
        assert!(
            !line.contains("allow_other"),
            "unexpected allow_other: {line}"
        );

        let file_path = check_path.join("hello.txt");
        std::fs::write(&file_path, b"spiral-fuse").expect("write");
        assert_eq!(std::fs::read(&file_path).expect("read"), b"spiral-fuse");

        let renamed = check_path.join("moved.txt");
        std::fs::rename(&file_path, &renamed).expect("rename");
        assert_eq!(
            std::fs::read(&renamed).expect("read renamed"),
            b"spiral-fuse"
        );

        backend_ref.state.lock().expect("lock").flush_error = Some(VfsError::NoSpace);
        let file = std::fs::File::create(check_path.join("fail.bin")).expect("create fail.bin");
        let raw_fd = file.as_raw_fd();
        std::mem::forget(file);
        let close_errno = rustix_close_errno(raw_fd);
        assert_eq!(close_errno, Some(libc::ENOSPC));
        backend_ref.state.lock().expect("lock").flush_error = None;

        std::fs::remove_file(&renamed).expect("unlink");
    })
    .await
    .expect("blocking fs checks");

    handle.unmount().await.expect("unmount fuse3");
}

#[test]
fn upsert_existing_remote_detaches_displaced_parent_name() {
    let mut table = InodeTable::new(RemoteId::from_u64(1));
    let first = RemoteId::from_u64(10);
    let second = RemoteId::from_u64(20);
    let first_ino = table
        .upsert(ROOT_INO, "target", first.clone())
        .expect("first");
    let second_ino = table
        .upsert(ROOT_INO, "other", second.clone())
        .expect("second");
    assert_ne!(first_ino, second_ino);

    let moved_ino = table
        .upsert(ROOT_INO, "target", second)
        .expect("move second over target");
    assert_eq!(moved_ino, second_ino);
    assert_eq!(table.ino_for_remote(&first), None);
}

#[tokio::test]
async fn interrupt_unknown_request_returns_eagain() {
    let adapter = FuseAdapter::new(InMemoryBackend::new(rw_caps()), FuseConfig::default());
    assert_eq!(
        adapter
            .interrupt(next_req(), 999_999)
            .await
            .expect_err("unknown unique returns EAGAIN"),
        libc::EAGAIN.into()
    );
}

#[tokio::test]
async fn readdir_handles_nonzero_initial_offset_negative_offset_and_uncached_parent() {
    let backend = InMemoryBackend::new(rw_caps());
    let adapter = FuseAdapter::new(backend.clone(), FuseConfig::default());
    let sub = adapter
        .mkdir(next_req(), ROOT_INO, OsStr::new("sub"), 0o700, 0)
        .await
        .expect("mkdir sub");
    backend.insert_file(
        InMemoryBackend::decode_id(&RemoteId::from_u64(2)).expect("id"),
        "item",
        b"x",
    );

    let dir = adapter
        .opendir(next_req(), sub.attr.ino, 0)
        .await
        .expect("opendir");
    assert_eq!(
        adapter
            .readdir(next_req(), sub.attr.ino, dir.fh, -1)
            .await
            .err(),
        Some(libc::EINVAL.into())
    );
    let reply = adapter
        .readdirplus(next_req(), sub.attr.ino, dir.fh, 1, 0)
        .await
        .expect("readdirplus from offset 1");
    let entries: Vec<_> = reply
        .entries
        .map(|item| item.expect("entry"))
        .collect()
        .await;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "..");
    assert_eq!(entries[0].inode, ROOT_INO);
    assert_eq!(entries[0].attr.perm, 0o755);
    assert_eq!(entries[1].name, "item");
}

#[tokio::test]
async fn open_with_trunc_invalidates_cached_attr() {
    let backend = InMemoryBackend::new(rw_caps());
    backend.insert_file(1, "doc.txt", b"abcdef");
    let adapter = FuseAdapter::new(backend, FuseConfig::default());
    let entry = adapter
        .lookup(next_req(), ROOT_INO, OsStr::new("doc.txt"))
        .await
        .expect("lookup");
    assert_eq!(entry.attr.size, 6);

    let flags = (libc::O_WRONLY | libc::O_TRUNC).cast_unsigned();
    let opened = adapter
        .open(next_req(), entry.attr.ino, flags)
        .await
        .expect("open trunc");
    let after = adapter
        .getattr(next_req(), entry.attr.ino, Some(opened.fh), 0)
        .await
        .expect("getattr after trunc");
    assert_eq!(after.attr.size, 0);
}

#[tokio::test]
async fn readlink_returns_symlink_target_from_backend() {
    let backend = InMemoryBackend::new(rw_caps());
    backend.insert_symlink(1, "shortcut", b"../target/file.txt");
    let adapter = FuseAdapter::new(backend, FuseConfig::default());
    let entry = adapter
        .lookup(next_req(), ROOT_INO, OsStr::new("shortcut"))
        .await
        .expect("lookup symlink");
    let reply = adapter
        .readlink(next_req(), entry.attr.ino)
        .await
        .expect("readlink");
    assert_eq!(reply.data.as_ref(), b"../target/file.txt");
}

#[tokio::test]
async fn forget_evicts_unreferenced_inode_and_defers_while_file_handle_open() {
    let backend = InMemoryBackend::new(rw_caps());
    let temp_id = backend.insert_file(1, "temp.txt", b"hello");
    let open_id = backend.insert_file(1, "open.txt", b"world");
    let adapter = FuseAdapter::new(backend.clone(), FuseConfig::default());

    let temp = adapter
        .lookup(next_req(), ROOT_INO, OsStr::new("temp.txt"))
        .await
        .expect("lookup temp");
    adapter.forget(next_req(), temp.attr.ino, 1).await;
    assert_eq!(
        adapter
            .getattr(next_req(), temp.attr.ino, None, 0)
            .await
            .expect_err("forgotten inode must be evicted"),
        libc::ESTALE.into()
    );
    assert_eq!(
        *backend.forgotten.lock().expect("lock"),
        vec![RemoteId::from_u64(temp_id)]
    );

    let open_entry = adapter
        .lookup(next_req(), ROOT_INO, OsStr::new("open.txt"))
        .await
        .expect("lookup open");
    let opened = adapter
        .open(
            next_req(),
            open_entry.attr.ino,
            libc::O_RDONLY.cast_unsigned(),
        )
        .await
        .expect("open");
    adapter
        .batch_forget(next_req(), &[(open_entry.attr.ino, 1)])
        .await;
    // Must stay mapped while the file handle is open.
    adapter
        .getattr(next_req(), open_entry.attr.ino, Some(opened.fh), 0)
        .await
        .expect("getattr while open");
    adapter
        .release(next_req(), open_entry.attr.ino, opened.fh, 0, 0, false)
        .await
        .expect("release");
    assert_eq!(
        adapter
            .getattr(next_req(), open_entry.attr.ino, None, 0)
            .await
            .expect_err("inode must evict once last handle closes"),
        libc::ESTALE.into()
    );
    assert_eq!(
        *backend.forgotten.lock().expect("lock"),
        vec![RemoteId::from_u64(temp_id), RemoteId::from_u64(open_id)]
    );
}

#[tokio::test]
async fn readdirplus_partial_consumption_only_counts_serialized_entries() {
    let backend = InMemoryBackend::new(rw_caps());
    backend.insert_file(1, "a.txt", b"a");
    backend.insert_file(1, "b.txt", b"b");
    let adapter = FuseAdapter::new(backend, FuseConfig::default());
    let dir = adapter
        .opendir(next_req(), ROOT_INO, 0)
        .await
        .expect("opendir");
    let reply = adapter
        .readdirplus(next_req(), ROOT_INO, dir.fh, 0, 0)
        .await
        .expect("readdirplus");
    // Simulate rfuse3 breaking right after pulling "b.txt" because it exceeded max_size:
    // "." (idx 0), ".." (idx 1), "a.txt" (idx 2, serialized), "b.txt" (idx 3, NOT serialized).
    let mut stream = Box::pin(reply.entries);
    let _dot = stream.next().await.expect("dot").expect("dot ok");
    let _dotdot = stream.next().await.expect("dotdot").expect("dotdot ok");
    let a = stream.next().await.expect("a").expect("a ok");
    let b = stream.next().await.expect("b").expect("b ok");
    drop(stream);
    assert_eq!(a.name, "a.txt");
    assert_eq!(b.name, "b.txt");

    // Next page starts at b.txt's offset and runs to completion.
    let reply2 = adapter
        .readdirplus(next_req(), ROOT_INO, dir.fh, 3, 0)
        .await
        .expect("readdirplus page 2");
    let rest: Vec<_> = reply2
        .entries
        .map(|item| item.expect("entry"))
        .collect()
        .await;
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].name, "b.txt");

    // Kernel forgets each entry once (nlookup == 1 each); both must evict cleanly!
    adapter
        .batch_forget(next_req(), &[(a.inode, 1), (b.inode, 1)])
        .await;
    assert_eq!(
        adapter.getattr(next_req(), a.inode, None, 0).await.err(),
        Some(libc::ESTALE.into())
    );
    assert_eq!(
        adapter.getattr(next_req(), b.inode, None, 0).await.err(),
        Some(libc::ESTALE.into())
    );
}

#[expect(
    unsafe_code,
    reason = "reading close(2) return errno directly to verify FUSE flush propagation"
)]
fn rustix_close_errno(fd: libc::c_int) -> Option<libc::c_int> {
    // SAFETY: caller relinquished File ownership via mem::forget so fd is closed exactly once.
    let rc = unsafe { libc::close(fd) };
    if rc == 0 {
        None
    } else {
        std::io::Error::last_os_error().raw_os_error()
    }
}

#[test]
fn sftp_sandbox_enforces_ssh_dir_read_only_agent_sock_and_from_env() {
    use std::os::unix::net::{UnixListener as StdUnixListener, UnixStream as StdUnixStream};

    let guard = "SPIRAL_VFS_TEST_SFTP_SANDBOX";
    let test_name = "tests::sftp_sandbox_enforces_ssh_dir_read_only_agent_sock_and_from_env";
    if std::env::var_os(guard).is_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home_str = dir.path().to_str().expect("utf8 path");
        let agent_sock = dir.path().join("agent.sock");
        let sock_str = agent_sock.to_str().expect("utf8 sock path");
        assert!(run_in_subprocess_with_env(
            guard,
            test_name,
            &[("HOME", home_str), ("SSH_AUTH_SOCK", sock_str)],
        ));
        assert!(run_in_subprocess_with_env(
            guard,
            test_name,
            &[("HOME", ""), ("SSH_AUTH_SOCK", "")],
        ));
        return;
    }

    let home = std::env::var_os("HOME").unwrap_or_default();
    if home.is_empty() {
        let empty_paths = SandboxPaths::from_env(None);
        assert_eq!(empty_paths.ssh_dir, None);
        assert_eq!(empty_paths.ssh_auth_sock, None);
        return;
    }

    let home_dir = std::path::PathBuf::from(home);
    let ssh_dir = home_dir.join(".ssh");
    std::fs::create_dir_all(&ssh_dir).expect("create ssh dir");
    let known_hosts = ssh_dir.join("known_hosts");
    std::fs::write(&known_hosts, b"example ssh-ed25519 AAAA\n").expect("write known_hosts");

    let agent_sock =
        std::path::PathBuf::from(std::env::var_os("SSH_AUTH_SOCK").expect("SSH_AUTH_SOCK set"));
    let _agent_listener = StdUnixListener::bind(&agent_sock).expect("bind agent sock");
    let outside_file = home_dir.join("outside.txt");
    std::fs::write(&outside_file, b"secret").expect("write outside");

    let paths = SandboxPaths::from_env(None);
    assert_eq!(paths.ssh_dir.as_deref(), Some(ssh_dir.as_path()));
    assert_eq!(paths.ssh_auth_sock.as_deref(), Some(agent_sock.as_path()));

    let status = apply_sandbox(SandboxProfile::Sftp, &paths).expect("apply sftp sandbox");
    let outside_read = std::fs::read(&outside_file);
    if status.landlock_enforced {
        assert_eq!(
            outside_read
                .expect_err("outside file blocked by landlock")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            std::fs::write(ssh_dir.join("tamper"), b"x")
                .expect_err("ssh_dir must be read-only under sftp sandbox")
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    } else {
        assert!(
            outside_read.is_ok(),
            "landlock blocked outside file while reporting landlock_enforced = false"
        );
    }

    assert_eq!(
        std::fs::read(&known_hosts).expect("read known_hosts under sftp sandbox"),
        b"example ssh-ed25519 AAAA\n"
    );
    assert!(std::fs::read_dir(&ssh_dir).is_ok());
    StdUnixStream::connect(&agent_sock).expect("connect to SSH_AUTH_SOCK under sftp sandbox");
    let exec_err = std::process::Command::new("/bin/true")
        .status()
        .expect_err("exec blocked by seccomp");
    assert_eq!(exec_err.raw_os_error(), Some(libc::EPERM));
}

#[test]
fn sandbox_propagates_non_skippable_path_errors() {
    if run_in_subprocess(
        "SPIRAL_VFS_TEST_SANDBOX_PATH_ERR",
        "tests::sandbox_propagates_non_skippable_path_errors",
    ) {
        return;
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let loop_path = dir.path().join("loop");
    std::os::unix::fs::symlink(&loop_path, &loop_path).expect("create symlink loop");
    let paths = SandboxPaths {
        spool_dir: Some(loop_path),
        ssh_dir: None,
        ssh_auth_sock: None,
    };
    let err = apply_sandbox(SandboxProfile::Network, &paths)
        .expect_err("ELOOP path error must fail closed instead of being skipped");
    assert!(matches!(err, SandboxError::PathFd(_)));
}

struct FailingExportFactory {
    cancel_via_prompt: bool,
}

#[async_trait]
impl WorkerFactory for FailingExportFactory {
    type Backend = InMemoryBackend;

    async fn connect(
        &self,
        _request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> Result<ConnectedBackend<Self::Backend>, VfsError> {
        Err(VfsError::Unsupported)
    }

    async fn list_exports(
        &self,
        request: ConnectRequest,
        prompts: &mut PromptChannel,
    ) -> Result<Vec<ExportEntry>, VfsError> {
        if self.cancel_via_prompt {
            let reply = prompts
                .prompt(PromptRequest::DeviceTrust {
                    uri: request.uri.as_str().to_owned(),
                    device_name: "nas".to_owned(),
                    message: "Confirm".to_owned(),
                })
                .await
                .map_err(|err| VfsError::Io(err.to_string()))?;
            assert_eq!(reply, PromptReply::Cancel);
            return Err(VfsError::Canceled);
        }
        Err(VfsError::PermissionDenied)
    }
}

#[tokio::test]
async fn worker_list_exports_reports_backend_error_and_rejects_unexpected_initial_frame() {
    if run_in_subprocess(
        "SPIRAL_VFS_TEST_LIST_EXPORTS_ERR",
        "tests::worker_list_exports_reports_backend_error_and_rejects_unexpected_initial_frame",
    ) {
        return;
    }

    let (mut sup_bad, worker_bad_std) = create_bootstrap_socketpair().expect("socketpair");
    worker_bad_std.set_nonblocking(true).expect("nonblocking");
    let worker_bad = tokio::net::UnixStream::from_std(worker_bad_std).expect("tokio stream");
    write_frame(&mut sup_bad, &SupervisorToWorker::Shutdown).expect("send unexpected shutdown");
    let unexpected = crate::worker::run_worker_with_stream(
        worker_bad,
        SandboxProfile::Network,
        FailingExportFactory {
            cancel_via_prompt: false,
        },
    )
    .await;
    assert!(matches!(unexpected, Err(WorkerError::UnexpectedMessage)));

    let (mut supervisor, worker_std) = create_bootstrap_socketpair().expect("socketpair");
    worker_std.set_nonblocking(true).expect("nonblocking");
    let worker_stream = tokio::net::UnixStream::from_std(worker_std).expect("tokio stream");
    let handle = tokio::spawn(crate::worker::run_worker_with_stream(
        worker_stream,
        SandboxProfile::Network,
        FailingExportFactory {
            cancel_via_prompt: true,
        },
    ));
    let sup_task = tokio::task::spawn_blocking(move || {
        write_frame(
            &mut supervisor,
            &SupervisorToWorker::Bootstrap(Box::new(BootstrapPayload {
                uri: RemoteUri::parse("smb://nas.local/").expect("uri"),
                mode: WorkerMode::ListExports,
                credentials: None,
                options: BTreeMap::new(),
                resolved_addrs: Vec::new(),
            })),
        )
        .expect("send bootstrap");
        let prompt: WorkerToSupervisor = read_frame(&mut supervisor).expect("read prompt");
        assert!(matches!(prompt, WorkerToSupervisor::Prompt { .. }));
        write_frame(&mut supervisor, &SupervisorToWorker::Shutdown).expect("send shutdown");
        let error_frame: WorkerToSupervisor = read_frame(&mut supervisor).expect("read error");
        assert!(matches!(
            error_frame,
            WorkerToSupervisor::Error { ref code, .. } if code == "canceled"
        ));
    });
    sup_task.await.expect("supervisor thread");
    assert!(matches!(
        handle.await.expect("worker join"),
        Err(WorkerError::Backend(VfsError::Canceled))
    ));
}

struct MountStubFactory {
    backend: InMemoryBackend,
    events: Mutex<Option<crate::backend::EventReceiver>>,
}

#[async_trait]
impl WorkerFactory for MountStubFactory {
    type Backend = InMemoryBackend;

    async fn connect(
        &self,
        _request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> Result<ConnectedBackend<Self::Backend>, VfsError> {
        Ok(ConnectedBackend {
            backend: self.backend.clone(),
            events: self.events.lock().expect("lock").take(),
            fuse_config: FuseConfig::default(),
        })
    }

    async fn list_exports(
        &self,
        _request: ConnectRequest,
        _prompts: &mut PromptChannel,
    ) -> Result<Vec<ExportEntry>, VfsError> {
        Err(VfsError::Unsupported)
    }
}

struct MountChildHarness {
    child: std::process::Child,
    mount_path: std::path::PathBuf,
    control_socket: std::path::PathBuf,
    uri: RemoteUri,
    ready: WorkerToSupervisor,
    finished: bool,
    _dir: tempfile::TempDir,
}

impl MountChildHarness {
    fn spawn(guard: &str, test_name: &str) -> Self {
        use std::os::unix::net::UnixListener as StdUnixListener;

        let dir = tempfile::tempdir().expect("tempdir");
        let boot_sock = dir.path().join("boot.sock");
        let mount_path = dir.path().join("mnt");
        let control_socket = dir.path().join("state").join("ctl.sock");
        let spool_dir = dir.path().join("spool");
        let listener = StdUnixListener::bind(&boot_sock).expect("bind boot sock");

        let child = std::process::Command::new(std::env::current_exe().expect("test exe"))
            .args(["--exact", test_name, "--test-threads=1"])
            .env(guard, &boot_sock)
            .spawn()
            .expect("spawn mount worker child");

        let (mut supervisor, _) = listener.accept().expect("accept worker boot connection");
        let uri = RemoteUri::parse("smb://nas.local/media").expect("valid uri");
        write_frame(
            &mut supervisor,
            &SupervisorToWorker::Bootstrap(Box::new(BootstrapPayload {
                uri: uri.clone(),
                mode: WorkerMode::Mount {
                    mount_path: mount_path.clone(),
                    control_socket: control_socket.clone(),
                    spool_dir,
                },
                credentials: None,
                options: BTreeMap::new(),
                resolved_addrs: Vec::new(),
            })),
        )
        .expect("send mount bootstrap");
        let ready: WorkerToSupervisor = read_frame(&mut supervisor).expect("read ready");
        Self {
            child,
            mount_path,
            control_socket,
            uri,
            ready,
            finished: false,
            _dir: dir,
        }
    }

    fn finish(mut self) {
        self.finished = true;
        let exit = self.child.wait().expect("wait child");
        let _ = std::process::Command::new("/usr/bin/fusermount3")
            .args(["-u", "-z"])
            .arg(&self.mount_path)
            .status();
        assert!(exit.success(), "mount worker child exited with {exit}");
    }
}

impl Drop for MountChildHarness {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::process::Command::new("/usr/bin/fusermount3")
                .args(["-u", "-z"])
                .arg(&self.mount_path)
                .status();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_mount_mode_serves_control_socket_and_exits_on_unmount() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream as StdUnixStream;

    if !std::path::Path::new("/dev/fuse").exists()
        || !std::path::Path::new("/usr/bin/fusermount3").is_file()
    {
        return;
    }

    let guard = "SPIRAL_VFS_TEST_WORKER_MOUNT_BOOT";
    let test_name = "tests::worker_mount_mode_serves_control_socket_and_exits_on_unmount";
    if let Some(boot_sock) = std::env::var_os(guard) {
        let std_stream = StdUnixStream::connect(&boot_sock).expect("connect boot sock");
        std_stream.set_nonblocking(true).expect("nonblocking");
        let stream = tokio::net::UnixStream::from_std(std_stream).expect("tokio stream");
        let factory = MountStubFactory {
            backend: InMemoryBackend::new(rw_caps()),
            events: Mutex::new(None),
        };
        crate::worker::run_worker_with_stream(stream, SandboxProfile::Network, factory)
            .await
            .expect("worker mount mode ok");
        return;
    }

    let harness = MountChildHarness::spawn(guard, test_name);
    let expected_caps = WorkerCapabilities {
        can_copy_range: true,
        has_random_write: true,
        has_xattrs: false,
        is_read_only: false,
    };
    assert_eq!(
        harness.ready,
        WorkerToSupervisor::Ready {
            capabilities: expected_caps,
        }
    );
    assert_eq!(
        std::fs::metadata(&harness.control_socket)
            .expect("control socket metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    let probe = harness.mount_path.join("probe.txt");
    std::fs::write(&probe, b"mounted").expect("write through worker fuse mount");
    assert_eq!(
        std::fs::read(&probe).expect("read through worker fuse mount"),
        b"mounted"
    );

    let mut status_conn =
        StdUnixStream::connect(&harness.control_socket).expect("connect control status");
    write_frame(&mut status_conn, &ControlRequest::Status).expect("send status");
    let status_reply: ControlResponse = read_frame(&mut status_conn).expect("read status reply");
    assert_eq!(
        status_reply,
        ControlResponse::Alive {
            mount_id: harness.uri.mount_id(),
            uri: harness.uri.as_str().to_owned(),
            capabilities: expected_caps,
        }
    );
    drop(status_conn);

    let mut unmount_conn =
        StdUnixStream::connect(&harness.control_socket).expect("connect control unmount");
    write_frame(&mut unmount_conn, &ControlRequest::Unmount { force: false })
        .expect("send unmount");
    let unmount_reply: ControlResponse = read_frame(&mut unmount_conn).expect("read unmount reply");
    assert_eq!(unmount_reply, ControlResponse::Ok);
    drop(unmount_conn);

    harness.finish();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn worker_mount_mode_exits_on_fatal_backend_event() {
    use std::os::unix::net::UnixStream as StdUnixStream;

    if !std::path::Path::new("/dev/fuse").exists()
        || !std::path::Path::new("/usr/bin/fusermount3").is_file()
    {
        return;
    }

    let guard = "SPIRAL_VFS_TEST_WORKER_FATAL_BOOT";
    let test_name = "tests::worker_mount_mode_exits_on_fatal_backend_event";
    if let Some(boot_sock) = std::env::var_os(guard) {
        let std_stream = StdUnixStream::connect(&boot_sock).expect("connect boot sock");
        std_stream.set_nonblocking(true).expect("nonblocking");
        let stream = tokio::net::UnixStream::from_std(std_stream).expect("tokio stream");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let factory = MountStubFactory {
            backend: InMemoryBackend::new(rw_caps()),
            events: Mutex::new(Some(rx)),
        };
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tx.send(BackendEvent::FatalDisconnect {
                reason: "peer reset".into(),
            });
        });
        crate::worker::run_worker_with_stream(stream, SandboxProfile::Network, factory)
            .await
            .expect("worker exits cleanly on fatal event");
        return;
    }

    let harness = MountChildHarness::spawn(guard, test_name);
    assert!(matches!(harness.ready, WorkerToSupervisor::Ready { .. }));
    harness.finish();
}
