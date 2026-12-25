mod filesystem;

use std::collections::HashMap;
use std::ffi::OsStr;
use std::future::Future;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use rfuse3::raw::reply::{FileAttr, ReplyEntry};
use rfuse3::{Inode, MountOptions};
use spiral_vfs_common::Scheme;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::backend::{
    BackendEvent, DirEntry, NodeAttr, OpenHandle, ReadHandle, RemoteId, VfsBackend,
};
use crate::cache::MetadataCache;
use crate::error::{VfsError, VfsResult};
use crate::inode::{DirSnapshotEntry, InodeTable};
use crate::name::{validate_entry_name, validate_os_entry_name};

const DEFAULT_METADATA_TTL: Duration = Duration::from_secs(2);
const DEFAULT_MAX_CACHE_ENTRIES: usize = 4096;
const DEFAULT_METADATA_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_IO_TIMEOUT: Duration = Duration::from_mins(1);
pub(crate) const DEFAULT_MAX_WRITE: u32 = 128 * 1024;
pub(crate) const BLOCK_SIZE: u32 = 4096;
const STAT_BLOCK_UNIT: u64 = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FuseConfig {
    pub metadata_ttl: Duration,
    pub max_cache_entries: usize,
    pub metadata_timeout: Duration,
    pub io_timeout: Duration,
    /// Optional total deadline for `flush` and `fsync`. Whole-object spooling backends
    /// leave this `None` and enforce per-step network timeouts plus `FUSE_INTERRUPT`.
    pub flush_timeout: Option<Duration>,
    pub max_write: u32,
    pub uid: u32,
    pub gid: u32,
}

impl Default for FuseConfig {
    fn default() -> Self {
        Self {
            metadata_ttl: DEFAULT_METADATA_TTL,
            max_cache_entries: DEFAULT_MAX_CACHE_ENTRIES,
            metadata_timeout: DEFAULT_METADATA_TIMEOUT,
            io_timeout: DEFAULT_IO_TIMEOUT,
            flush_timeout: Some(DEFAULT_IO_TIMEOUT),
            max_write: DEFAULT_MAX_WRITE,
            uid: rustix::process::geteuid().as_raw(),
            gid: rustix::process::getegid().as_raw(),
        }
    }
}

pub fn build_mount_options(
    scheme: Scheme,
    fs_name: &str,
    config: &FuseConfig,
    read_only: bool,
) -> MountOptions {
    // Strip commas so remote URI characters cannot inject extra fusermount3 options.
    let safe_name: String = fs_name
        .chars()
        .map(|ch| if ch == ',' || ch == '\0' { '_' } else { ch })
        .collect();
    let max_write = NonZeroU32::new(config.max_write)
        .or_else(|| NonZeroU32::new(DEFAULT_MAX_WRITE))
        .expect("default max_write is non-zero");
    let mut options = MountOptions::default();
    options
        .uid(config.uid)
        .gid(config.gid)
        .fs_name(safe_name)
        .allow_other(false)
        .allow_root(false)
        .write_back(false)
        .read_only(read_only)
        .max_write(max_write)
        .custom_options(format!(
            "nosuid,nodev,noexec,subtype={}",
            scheme.fuse_subtype()
        ));
    options
}

struct AdapterState {
    inodes: InodeTable,
    cache: MetadataCache,
    active_lookups: usize,
    pending_forgets: Vec<RemoteId>,
}

struct LookupScopeGuard<B: VfsBackend> {
    inner: Arc<AdapterInner<B>>,
}

impl<B: VfsBackend> Drop for LookupScopeGuard<B> {
    fn drop(&mut self) {
        let Ok(mut state) = self.inner.state.lock() else {
            return;
        };
        state.active_lookups = state.active_lookups.saturating_sub(1);
        if state.active_lookups == 0 && !state.pending_forgets.is_empty() {
            let pending = std::mem::take(&mut state.pending_forgets);
            for remote_id in pending {
                if state.inodes.ino_for_remote(&remote_id).is_none() {
                    self.inner.backend.forget_node(&remote_id);
                }
            }
        }
    }
}

struct AdapterInner<B> {
    backend: B,
    config: FuseConfig,
    state: Mutex<AdapterState>,
    inflight: Mutex<HashMap<u64, CancellationToken>>,
}

pub struct FuseAdapter<B> {
    inner: Arc<AdapterInner<B>>,
}

impl<B> Clone for FuseAdapter<B> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct InflightGuard<'a> {
    unique: u64,
    inflight: &'a Mutex<HashMap<u64, CancellationToken>>,
}

impl Drop for InflightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut map) = self.inflight.lock() {
            map.remove(&self.unique);
        }
    }
}

impl<B: VfsBackend> FuseAdapter<B> {
    pub fn new(backend: B, config: FuseConfig) -> Self {
        let root_id = backend.root_id();
        let state = AdapterState {
            inodes: InodeTable::new(root_id),
            cache: MetadataCache::new(config.metadata_ttl, config.max_cache_entries),
            active_lookups: 0,
            pending_forgets: Vec::new(),
        };
        Self {
            inner: Arc::new(AdapterInner {
                backend,
                config,
                state: Mutex::new(state),
                inflight: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn backend(&self) -> &B {
        &self.inner.backend
    }

    pub fn cancel_request(&self, unique: u64) -> bool {
        if let Ok(map) = self.inner.inflight.lock()
            && let Some(token) = map.get(&unique)
        {
            token.cancel();
            return true;
        }
        false
    }

    /// Applies an asynchronous backend invalidation or reports a fatal disconnect reason.
    pub fn apply_event(&self, event: BackendEvent) -> Option<String> {
        let Ok(mut state) = self.inner.state.lock() else {
            return Some("adapter state lock poisoned".to_owned());
        };
        match event {
            BackendEvent::InvalidateInode { id } => {
                if let Some(ino) = state.inodes.ino_for_remote(&id) {
                    state.cache.invalidate_inode(ino);
                }
                None
            }
            BackendEvent::InvalidateEntry { parent, name } => {
                if let Some(parent_ino) = state.inodes.ino_for_remote(&parent) {
                    state.cache.invalidate_entry(parent_ino, &name);
                }
                None
            }
            BackendEvent::InvalidateDir { id } => {
                if let Some(dir_ino) = state.inodes.ino_for_remote(&id) {
                    state.cache.invalidate_dir(dir_ino);
                }
                None
            }
            BackendEvent::FatalDisconnect { reason } => {
                state.cache.clear();
                Some(reason)
            }
        }
    }

    fn begin_lookup_scope(&self) -> VfsResult<LookupScopeGuard<B>> {
        self.lock_state()?.active_lookups += 1;
        Ok(LookupScopeGuard {
            inner: Arc::clone(&self.inner),
        })
    }

    fn retire_remote_locked(&self, state: &mut AdapterState, remote_id: RemoteId) {
        if state.active_lookups == 0 {
            if state.inodes.ino_for_remote(&remote_id).is_none() {
                self.inner.backend.forget_node(&remote_id);
            }
        } else {
            state.pending_forgets.push(remote_id);
        }
    }

    fn forget_inodes(&self, pairs: &[(Inode, u64)]) {
        let Ok(mut state) = self.inner.state.lock() else {
            return;
        };
        for &(ino, nlookup) in pairs {
            if let Some(remote_id) = state.inodes.forget(ino, nlookup) {
                state.cache.invalidate_inode(ino);
                self.retire_remote_locked(&mut state, remote_id);
            }
        }
    }

    fn lock_state(&self) -> VfsResult<MutexGuard<'_, AdapterState>> {
        self.inner
            .state
            .lock()
            .map_err(|_| VfsError::Io("adapter state lock poisoned".to_owned()))
    }

    fn require_writable(&self) -> VfsResult<()> {
        if self.inner.backend.capabilities().is_read_only {
            return Err(VfsError::ReadOnly);
        }
        Ok(())
    }

    fn to_file_attr(&self, ino: u64, attr: &NodeAttr) -> FileAttr {
        let uid = if attr.uid == 0 {
            self.inner.config.uid
        } else {
            attr.uid
        };
        let gid = if attr.gid == 0 {
            self.inner.config.gid
        } else {
            attr.gid
        };
        FileAttr {
            ino,
            size: attr.size,
            blocks: attr.size.div_ceil(STAT_BLOCK_UNIT),
            atime: attr.atime.to_fuse(),
            mtime: attr.mtime.to_fuse(),
            ctime: attr.ctime.to_fuse(),
            kind: attr.kind.to_fuse(),
            perm: attr.perm,
            nlink: attr.nlink.max(1),
            uid,
            gid,
            rdev: 0,
            blksize: BLOCK_SIZE,
        }
    }

    async fn run_op<T, Fut>(&self, unique: u64, timeout: Duration, fut: Fut) -> VfsResult<T>
    where
        Fut: Future<Output = VfsResult<T>>,
    {
        self.run_op_maybe_timeout(unique, Some(timeout), fut).await
    }

    async fn run_op_maybe_timeout<T, Fut>(
        &self,
        unique: u64,
        timeout: Option<Duration>,
        fut: Fut,
    ) -> VfsResult<T>
    where
        Fut: Future<Output = VfsResult<T>>,
    {
        let token = CancellationToken::new();
        {
            let mut map = self
                .inner
                .inflight
                .lock()
                .map_err(|_| VfsError::Io("inflight request lock poisoned".to_owned()))?;
            map.insert(unique, token.clone());
        }
        let _guard = InflightGuard {
            unique,
            inflight: &self.inner.inflight,
        };
        if let Some(limit) = timeout {
            tokio::select! {
                biased;
                () = token.cancelled() => Err(VfsError::Canceled),
                outcome = tokio::time::timeout(limit, fut) => {
                    outcome.map_err(|_| VfsError::TimedOut)?
                }
            }
        } else {
            tokio::select! {
                biased;
                () = token.cancelled() => Err(VfsError::Canceled),
                outcome = fut => outcome,
            }
        }
    }

    fn remote_id(&self, ino: u64) -> VfsResult<RemoteId> {
        Ok(self.lock_state()?.inodes.get(ino)?.remote_id)
    }

    async fn fetch_attr(&self, unique: u64, ino: u64) -> VfsResult<NodeAttr> {
        let remote_id = {
            let mut state = self.lock_state()?;
            if let Some(cached) = state.cache.attr(ino) {
                return Ok(cached);
            }
            state.inodes.get(ino)?.remote_id
        };
        let attr = self
            .run_op(
                unique,
                self.inner.config.metadata_timeout,
                self.inner.backend.getattr(&remote_id),
            )
            .await?;
        self.lock_state()?.cache.insert_attr(ino, attr.clone());
        Ok(attr)
    }

    async fn release_extra_read(&self, handle: ReadHandle) {
        match tokio::time::timeout(
            self.inner.config.io_timeout,
            self.inner.backend.release(OpenHandle::Read(handle)),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                warn!(handle = handle.0, %err, "failed to release duplicate read handle");
            }
            Err(_) => warn!(
                handle = handle.0,
                "timed out releasing duplicate read handle"
            ),
        }
    }

    async fn ensure_read_handle(&self, unique: u64, fh: u64) -> VfsResult<ReadHandle> {
        let remote_id = {
            let state = self.lock_state()?;
            let handle = state.inodes.file_handle(fh)?;
            if !handle.readable {
                return Err(VfsError::PermissionDenied);
            }
            if let Some(read) = handle.read {
                return Ok(read);
            }
            state.inodes.get(handle.inode)?.remote_id
        };
        let opened = self
            .run_op(
                unique,
                self.inner.config.io_timeout,
                self.inner.backend.open_read(&remote_id),
            )
            .await?;
        let installed = self.lock_state()?.inodes.install_read_handle(fh, opened);
        let existing = match installed {
            Ok(existing) => existing,
            Err(err) => {
                self.release_extra_read(opened).await;
                return Err(err);
            }
        };
        if let Some(winner) = existing {
            self.release_extra_read(opened).await;
            return Ok(winner);
        }
        Ok(opened)
    }

    async fn load_dir_slice(
        &self,
        unique: u64,
        parent: u64,
        fh: u64,
        offset: usize,
    ) -> VfsResult<Vec<DirSnapshotEntry>> {
        if offset > 0
            && let Some(snapshot) = self.lock_state()?.inodes.dir_entries(fh)
        {
            return Ok(snapshot.into_iter().skip(offset).collect());
        }
        let parent_node = self.lock_state()?.inodes.get(parent)?;
        let parent_attr = self.fetch_attr(unique, parent).await?;
        let grand_attr = if parent_node.parent == parent {
            parent_attr.clone()
        } else {
            self.fetch_attr(unique, parent_node.parent).await?
        };
        let _scope = self.begin_lookup_scope()?;
        let remote_entries = self
            .run_op(
                unique,
                self.inner.config.metadata_timeout,
                self.inner.backend.readdir(&parent_node.remote_id),
            )
            .await?;
        let mut state = self.lock_state()?;
        let snapshot = build_dir_snapshot(
            &mut state,
            parent,
            parent_node.parent,
            parent_attr,
            grand_attr,
            remote_entries,
        )?;
        state.inodes.set_dir_entries(fh, snapshot.clone());
        Ok(snapshot.into_iter().skip(offset).collect())
    }

    async fn do_lookup(&self, unique: u64, parent: u64, raw_name: &OsStr) -> VfsResult<ReplyEntry> {
        let name = validate_os_entry_name(raw_name)?;
        let parent_id = {
            let mut state = self.lock_state()?;
            match state.cache.lookup(parent, name) {
                Some(None) => return Err(VfsError::NotFound),
                Some(Some(ino)) => {
                    if let Some(attr) = state.cache.attr(ino) {
                        state.inodes.inc_lookup(ino);
                        return Ok(ReplyEntry {
                            ttl: self.inner.config.metadata_ttl,
                            attr: self.to_file_attr(ino, &attr),
                            generation: 0,
                        });
                    }
                }
                None => {}
            }
            state.inodes.get(parent)?.remote_id
        };
        let _scope = self.begin_lookup_scope()?;
        let looked_up = self
            .run_op(
                unique,
                self.inner.config.metadata_timeout,
                self.inner.backend.lookup(&parent_id, name),
            )
            .await;
        let mut state = self.lock_state()?;
        match looked_up {
            Ok(attr) => {
                let ino = state.inodes.upsert(parent, name, attr.id.clone())?;
                state.inodes.inc_lookup(ino);
                state.cache.insert_positive(parent, name, ino, attr.clone());
                Ok(ReplyEntry {
                    ttl: self.inner.config.metadata_ttl,
                    attr: self.to_file_attr(ino, &attr),
                    generation: 0,
                })
            }
            Err(VfsError::NotFound) => {
                state.cache.insert_negative(parent, name);
                Err(VfsError::NotFound)
            }
            Err(err) => Err(err),
        }
    }

    async fn do_rename(
        &self,
        unique: u64,
        parent: u64,
        raw_name: &OsStr,
        new_parent: u64,
        raw_new_name: &OsStr,
        flags: u32,
    ) -> VfsResult<()> {
        self.require_writable()?;
        let name = validate_os_entry_name(raw_name)?;
        let new_name = validate_os_entry_name(raw_new_name)?;
        let (old_parent_id, new_parent_id) = {
            let state = self.lock_state()?;
            (
                state.inodes.get(parent)?.remote_id,
                state.inodes.get(new_parent)?.remote_id,
            )
        };
        self.run_op(
            unique,
            self.inner.config.metadata_timeout,
            self.inner
                .backend
                .rename(&old_parent_id, name, &new_parent_id, new_name, flags),
        )
        .await?;
        let mut state = self.lock_state()?;
        if flags & libc::RENAME_EXCHANGE != 0 {
            state
                .inodes
                .exchange_links(parent, name, new_parent, new_name);
        } else if let Some(displaced) = state.inodes.rename_link(parent, name, new_parent, new_name)
        {
            state.cache.invalidate_inode(displaced);
        }
        state.cache.invalidate_dir(parent);
        if new_parent != parent {
            state.cache.invalidate_dir(new_parent);
        }
        Ok(())
    }

    async fn remove_entry(
        &self,
        unique: u64,
        parent: u64,
        raw_name: &OsStr,
        is_dir: bool,
    ) -> VfsResult<()> {
        self.require_writable()?;
        let name = validate_os_entry_name(raw_name)?;
        let parent_id = self.remote_id(parent)?;
        if is_dir {
            self.run_op(
                unique,
                self.inner.config.metadata_timeout,
                self.inner.backend.rmdir(&parent_id, name),
            )
            .await?;
        } else {
            self.run_op(
                unique,
                self.inner.config.metadata_timeout,
                self.inner.backend.unlink(&parent_id, name),
            )
            .await?;
        }
        let mut state = self.lock_state()?;
        if let Some(removed_ino) = state.inodes.remove_link(parent, name) {
            state.cache.invalidate_inode(removed_ino);
        }
        state.cache.invalidate_dir(parent);
        Ok(())
    }
}

fn build_dir_snapshot(
    state: &mut AdapterState,
    parent: u64,
    grand_parent: u64,
    parent_attr: NodeAttr,
    grand_attr: NodeAttr,
    remote_entries: Vec<DirEntry>,
) -> VfsResult<Vec<DirSnapshotEntry>> {
    let mut snapshot = Vec::with_capacity(remote_entries.len() + 2);
    snapshot.push(DirSnapshotEntry {
        ino: parent,
        name: ".".to_owned(),
        attr: parent_attr,
        offset: 1,
    });
    snapshot.push(DirSnapshotEntry {
        ino: grand_parent,
        name: "..".to_owned(),
        attr: grand_attr,
        offset: 2,
    });
    for entry in remote_entries {
        if validate_entry_name(&entry.name).is_err() {
            warn!(parent, name = ?entry.name, "dropped invalid remote directory entry name");
            continue;
        }
        let ino = state
            .inodes
            .upsert(parent, &entry.name, entry.attr.id.clone())?;
        state
            .cache
            .insert_positive(parent, &entry.name, ino, entry.attr.clone());
        let next_offset = i64::try_from(snapshot.len() + 1)
            .map_err(|_| VfsError::Io("directory entry count overflow".to_owned()))?;
        snapshot.push(DirSnapshotEntry {
            ino,
            name: entry.name,
            attr: entry.attr,
            offset: next_offset,
        });
    }
    Ok(snapshot)
}
