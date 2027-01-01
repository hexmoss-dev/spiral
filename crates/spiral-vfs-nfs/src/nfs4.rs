pub(crate) mod connect;
mod vfs_ops;

use std::future::Future;
use std::io::ErrorKind;
use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use bytes::Bytes;
use nfs_rs::{Mount, MountLifecycleState, Nfs4ErrorCode, NfsError};
use spiral_vfs_common::RemoteUri;
use spiral_vfs_fuse::{
    NodeAttr, RemoteId, VfsError, VfsResult, WriteHandle, reconnect_with_backoff,
};
use tokio::sync::RwLock;
use tracing::{debug, warn};

use self::connect::open_v4_mount;
use crate::client::{
    IO_RPC_TIMEOUT, RECONNECT_TIMEOUT, RPC_TIMEOUT, UMOUNT_TIMEOUT, reconnect_backoff_config,
};
use crate::dialect::{NfsDialect, unwrap_outcome};
use crate::error::{is_nfs4_reconnectable, map_nfs4_error};
use crate::handle::encode_v4_handle;
use crate::nfs4_state::{
    INITIAL_MOUNT_GEN, Nfs4HandleTable, ParentHints, RECONNECT_DIRTY_MSG, V4PendingCommit,
};
use crate::types::{nfs4_attr_to_node_attr, require_nfs4_node_attr};

const MAX_READDIR_PAGES: usize = 65_536;
const MAX_COOKIE_RESTARTS: usize = 2;
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct MountSlot {
    generation: u64,
    mount: Arc<dyn Mount>,
}

struct SharedNfs4Mount {
    inner: RwLock<MountSlot>,
}

impl SharedNfs4Mount {
    fn new(mount: Arc<dyn Mount>) -> Self {
        Self {
            inner: RwLock::new(MountSlot {
                generation: INITIAL_MOUNT_GEN,
                mount,
            }),
        }
    }

    async fn current(&self) -> MountSlot {
        self.inner.read().await.clone()
    }
}

pub struct ActiveNfs4Mount {
    shared: Arc<SharedNfs4Mount>,
}

impl ActiveNfs4Mount {
    pub async fn unmount(self) {
        let slot = self.shared.current().await;
        unmount_quietly(&slot.mount).await;
    }
}

pub enum V4ConnectOutcome {
    Connected(Box<Nfs4Backend>, ActiveNfs4Mount),
    FallbackToV3(VfsError),
    Failed(VfsError),
}

pub struct Nfs4Backend {
    uri: RemoteUri,
    fallback_ips: Vec<IpAddr>,
    dialect: NfsDialect,
    root_id: RemoteId,
    shared: Arc<SharedNfs4Mount>,
    namelen: u32,
    clone_blksize: Option<u32>,
    can_copy_range: AtomicBool,
    clone_supported: AtomicBool,
    handles: Mutex<Nfs4HandleTable>,
    parents: Mutex<ParentHints>,
}

impl Nfs4Backend {
    fn lock_handles(&self) -> VfsResult<MutexGuard<'_, Nfs4HandleTable>> {
        self.handles
            .lock()
            .map_err(|_| VfsError::Io("NFSv4 handle table lock poisoned".to_owned()))
    }

    fn lock_parents(&self) -> VfsResult<MutexGuard<'_, ParentHints>> {
        self.parents
            .lock()
            .map_err(|_| VfsError::Io("NFSv4 parent map lock poisoned".to_owned()))
    }

    async fn call_idempotent<T, F, Fut>(&self, timeout: Duration, mut op: F) -> VfsResult<T>
    where
        F: FnMut(Arc<dyn Mount>) -> Fut,
        Fut: Future<Output = nfs_rs::Result<T>>,
    {
        let slot = self.shared.current().await;
        let err = match run_raw_timed(timeout, op(Arc::clone(&slot.mount))).await {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };
        if !is_nfs4_reconnectable(&err) {
            return Err(map_nfs4_error(&err));
        }
        let fresh = self.reconnect(&slot).await?;
        run_raw_timed(timeout, op(fresh.mount))
            .await
            .map_err(|retry_err| map_nfs4_error(&retry_err))
    }

    async fn live_mount(&self) -> VfsResult<MountSlot> {
        let slot = self.shared.current().await;
        if slot.mount.health().lifecycle == MountLifecycleState::Closed {
            self.reconnect(&slot).await
        } else {
            Ok(slot)
        }
    }

    async fn call_once<T, F, Fut>(&self, timeout: Duration, op: F) -> VfsResult<T>
    where
        F: FnOnce(Arc<dyn Mount>) -> Fut,
        Fut: Future<Output = nfs_rs::Result<T>>,
    {
        let slot = self.live_mount().await?;
        run_raw_timed(timeout, op(slot.mount))
            .await
            .map_err(|err| map_nfs4_error(&err))
    }

    async fn reconnect(&self, failed: &MountSlot) -> VfsResult<MountSlot> {
        let mut guard = self.shared.inner.write().await;
        if guard.generation != failed.generation {
            return Ok(guard.clone());
        }
        let new_gen = guard
            .generation
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("NFSv4 mount generation overflow".to_owned()))?;
        let uri = &self.uri;
        let fallback_ips = &self.fallback_ips;
        let dialect = self.dialect;
        let replacement = reconnect_with_backoff(
            reconnect_backoff_config(),
            |err: &VfsError| matches!(err, VfsError::Io(_) | VfsError::TimedOut),
            |_| async {
                open_v4_mount(uri, fallback_ips, dialect, RECONNECT_TIMEOUT)
                    .await
                    .map_err(|err| map_nfs4_error(&err))
            },
        )
        .await?;
        let next_slot = MountSlot {
            generation: new_gen,
            mount: replacement,
        };
        // Hold shared.inner write lock across mark_reconnected (lock order: shared.inner -> handles).
        {
            let mut handles = self.lock_handles()?;
            handles.mark_reconnected(new_gen);
        }
        let previous = std::mem::replace(&mut *guard, next_slot.clone());
        drop(guard);
        unmount_quietly(&previous.mount).await;
        Ok(next_slot)
    }

    async fn try_open_with_hint(
        &self,
        slot: &MountSlot,
        fh: &Bytes,
        access: u32,
    ) -> VfsResult<Option<u64>> {
        let Some((parent, name)) = self.lock_parents()?.get(fh) else {
            return Ok(None);
        };
        match run_raw_timed(RPC_TIMEOUT, slot.mount.open(parent, &name, access)).await {
            Ok(opened) if opened.fh == *fh => Ok(Some(slot.generation)),
            Ok(opened) => {
                close_quietly(&slot.mount, opened.fh).await;
                self.lock_parents()?.remove_handle(fh);
                Ok(None)
            }
            Err(err) if is_stale_parent_hint(&err) => {
                self.lock_parents()?.remove_handle(fh);
                Ok(None)
            }
            Err(err) => Err(map_nfs4_error(&err)),
        }
    }

    async fn materialize_node(
        &self,
        mount: &Arc<dyn Mount>,
        fh: Bytes,
        attr: Option<nfs_rs::Attr>,
    ) -> VfsResult<NodeAttr> {
        let id = encode_v4_handle(&fh)?;
        let resolved = match attr {
            Some(found) => found,
            None => run_raw_timed(RPC_TIMEOUT, mount.getattr(fh))
                .await
                .map_err(|err| map_nfs4_error(&err))?,
        };
        require_nfs4_node_attr(id, &resolved)
    }

    async fn fetch_child_attr(mount: &Arc<dyn Mount>, fh: Bytes) -> VfsResult<Option<NodeAttr>> {
        let id = encode_v4_handle(&fh)?;
        match run_raw_timed(RPC_TIMEOUT, mount.getattr(fh)).await {
            Ok(attr) => Ok(nfs4_attr_to_node_attr(id, &attr)),
            Err(err) if is_child_vanished(&err) => Ok(None),
            Err(err) => Err(map_nfs4_error(&err)),
        }
    }

    async fn commit_handle(&self, handle: WriteHandle, force: bool) -> VfsResult<()> {
        let Some(V4PendingCommit {
            fh,
            batch,
            end_seq,
            mount_gen,
        }) = self.lock_handles()?.prepare_commit(handle, force)?
        else {
            return Ok(());
        };
        let slot = self.shared.current().await;
        let outcome = if slot.generation != mount_gen {
            Err(VfsError::Io(RECONNECT_DIRTY_MSG.to_owned()))
        } else if batch.is_empty() {
            run_raw_timed(IO_RPC_TIMEOUT, slot.mount.commit(fh, 0, 0))
                .await
                .map_err(|err| map_nfs4_error(&err))
        } else {
            run_raw_timed(
                IO_RPC_TIMEOUT,
                slot.mount.commit_write_batch(fh, 0, 0, &batch),
            )
            .await
            .map_err(|err| map_nfs4_error(&err))
        };
        self.lock_handles()?
            .complete_commit(handle, end_seq, outcome)
    }
}

fn is_child_vanished(err: &NfsError) -> bool {
    matches!(
        unwrap_outcome(err),
        NfsError::Nfs4(
            Nfs4ErrorCode::NFS4ERR_NOENT
                | Nfs4ErrorCode::NFS4ERR_STALE
                | Nfs4ErrorCode::NFS4ERR_FHEXPIRED
        )
    )
}

fn is_stale_parent_hint(err: &NfsError) -> bool {
    is_child_vanished(err)
        || matches!(
            unwrap_outcome(err),
            NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_NOTDIR)
        )
}

async fn finish_open_registration<T>(
    mount: &Arc<dyn Mount>,
    fh: Bytes,
    opened: bool,
    outcome: VfsResult<(T, bool)>,
) -> VfsResult<T> {
    match outcome {
        Ok((value, stale_open)) => {
            if stale_open {
                close_quietly(mount, fh).await;
            }
            Ok(value)
        }
        Err(err) => {
            if opened {
                close_quietly(mount, fh).await;
            }
            Err(err)
        }
    }
}

async fn close_on_release(mount: &Arc<dyn Mount>, fh: Bytes) -> Option<VfsError> {
    match tokio::time::timeout(CLOSE_TIMEOUT, mount.close(fh)).await {
        Ok(Ok(())) => None,
        Ok(Err(err)) => {
            warn!(%err, "NFSv4 CLOSE failed during release");
            Some(map_nfs4_error(&err))
        }
        Err(_) => {
            warn!("NFSv4 CLOSE timed out during release");
            Some(VfsError::TimedOut)
        }
    }
}

async fn run_raw_timed<T, Fut: Future<Output = nfs_rs::Result<T>>>(
    timeout: Duration,
    fut: Fut,
) -> nfs_rs::Result<T> {
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| NfsError::Io(std::io::Error::from(ErrorKind::TimedOut)))?
}

async fn close_quietly(mount: &Arc<dyn Mount>, fh: Bytes) {
    match tokio::time::timeout(CLOSE_TIMEOUT, mount.close(fh)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => debug!(%err, "NFSv4 cleanup CLOSE failed"),
        Err(_) => debug!("NFSv4 cleanup CLOSE timed out"),
    }
}

async fn unmount_quietly(mount: &Arc<dyn Mount>) {
    match tokio::time::timeout(UMOUNT_TIMEOUT, mount.umount()).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => debug!(%err, "NFSv4 unmount failed"),
        Err(_) => debug!("NFSv4 unmount timed out"),
    }
}
