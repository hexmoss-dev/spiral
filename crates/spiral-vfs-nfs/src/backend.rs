use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use nfs3_client::nfs3_types::nfs3::{
    COMMIT3args, CREATE3args, FSSTAT3args, GETATTR3args, LOOKUP3args, LOOKUP3resok, MKDIR3args,
    Nfs3Option, Nfs3Result, READ3args, READDIR3args, READDIRPLUS3args, READLINK3args, REMOVE3args,
    RENAME3args, RMDIR3args, SETATTR3args, WRITE3args, cookieverf3, createhow3, entryplus3, fattr3,
    nfs_fh3, nfsstat3, post_op_attr, post_op_fh3,
};
use nfs3_client::nfs3_types::xdr_codec::Opaque;
use spiral_vfs_fuse::{
    BackendCapabilities, DirEntry, FsStats, NodeAttr, OpenHandle, ReadHandle, RemoteId, SetAttr,
    VfsBackend, VfsError, VfsResult, WriteHandle, validate_entry_name,
};

use crate::client::{IO_RPC_TIMEOUT, MountedSession, NfsSession, RPC_TIMEOUT};
use crate::dialect::{NfsDialect, capabilities_for_dialect};
use crate::error::map_nfs_stat;
use crate::export::decode_valid_name;
use crate::handle::{
    HandleTable, PendingCommit, WriteTarget, fh_to_remote_id, remote_id_to_fh,
    stability_from_open_flags,
};
use crate::nfs4::Nfs4Backend;
use crate::types::{
    TransferLimits, fattr_to_node_attr, fsstat_to_fs_stats, mode_sattr3, owned_diropargs,
    require_node_attr, setattr_to_sattr3,
};

const MAX_READDIR_PAGES: usize = 65_536;
const MAX_COOKIE_RESTARTS: usize = 2;

enum ReaddirPageError {
    BadCookie,
    Unsupported,
    Fatal(VfsError),
}

pub enum NfsBackend {
    V3(Nfs3Backend),
    V4(Nfs4Backend),
}

macro_rules! dispatch_backend {
    ($self:expr, $inner:ident => $body:expr) => {
        match $self {
            Self::V3($inner) => $body,
            Self::V4($inner) => $body,
        }
    };
}

#[async_trait]
impl VfsBackend for NfsBackend {
    fn root_id(&self) -> RemoteId {
        dispatch_backend!(self, inner => inner.root_id())
    }

    fn capabilities(&self) -> BackendCapabilities {
        dispatch_backend!(self, inner => inner.capabilities())
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        dispatch_backend!(self, inner => inner.statfs().await)
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        dispatch_backend!(self, inner => inner.lookup(parent, name).await)
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        dispatch_backend!(self, inner => inner.getattr(id).await)
    }

    async fn readlink(&self, id: &RemoteId) -> VfsResult<Bytes> {
        dispatch_backend!(self, inner => inner.readlink(id).await)
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        dispatch_backend!(self, inner => inner.readdir(id).await)
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        dispatch_backend!(self, inner => inner.open_read(id).await)
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        dispatch_backend!(self, inner => inner.read(handle, offset, size).await)
    }

    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle> {
        dispatch_backend!(self, inner => inner.open_write(id, flags).await)
    }

    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32> {
        dispatch_backend!(self, inner => inner.write(handle, offset, data).await)
    }

    async fn flush(&self, handle: WriteHandle) -> VfsResult<()> {
        dispatch_backend!(self, inner => inner.flush(handle).await)
    }

    async fn fsync(&self, handle: WriteHandle, datasync: bool) -> VfsResult<()> {
        dispatch_backend!(self, inner => inner.fsync(handle, datasync).await)
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        dispatch_backend!(self, inner => inner.release(handle).await)
    }

    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        mode: u32,
        flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)> {
        dispatch_backend!(self, inner => inner.create(parent, name, mode, flags).await)
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        dispatch_backend!(self, inner => inner.setattr(id, attr).await)
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        dispatch_backend!(self, inner => inner.unlink(parent, name).await)
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, mode: u32) -> VfsResult<NodeAttr> {
        dispatch_backend!(self, inner => inner.mkdir(parent, name, mode).await)
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        dispatch_backend!(self, inner => inner.rmdir(parent, name).await)
    }

    async fn rename(
        &self,
        old_parent: &RemoteId,
        old_name: &str,
        new_parent: &RemoteId,
        new_name: &str,
        flags: u32,
    ) -> VfsResult<()> {
        dispatch_backend!(self, inner => inner.rename(old_parent, old_name, new_parent, new_name, flags).await)
    }

    async fn copy_file_range(
        &self,
        src: ReadHandle,
        src_off: u64,
        dst: WriteHandle,
        dst_off: u64,
        len: u64,
    ) -> VfsResult<u64> {
        dispatch_backend!(self, inner => inner.copy_file_range(src, src_off, dst, dst_off, len).await)
    }
}

pub struct Nfs3Backend {
    root_id: RemoteId,
    root_fh: nfs_fh3,
    session: NfsSession,
    limits: TransferLimits,
    namelen: u32,
    readdirplus_supported: AtomicBool,
    handles: Mutex<HandleTable>,
}

impl Nfs3Backend {
    pub fn new(mounted: MountedSession) -> VfsResult<Self> {
        let root_id = fh_to_remote_id(&mounted.root_fh)?;
        Ok(Self {
            root_id,
            root_fh: mounted.root_fh,
            session: mounted.session,
            limits: mounted.limits,
            namelen: mounted.namelen,
            readdirplus_supported: AtomicBool::new(true),
            handles: Mutex::new(HandleTable::default()),
        })
    }

    fn lock_handles(&self) -> VfsResult<std::sync::MutexGuard<'_, HandleTable>> {
        self.handles
            .lock()
            .map_err(|_| VfsError::Io("NFS handle table lock poisoned".to_owned()))
    }

    async fn fetch_fattr(&self, fh: nfs_fh3) -> VfsResult<fattr3> {
        let reply = self
            .session
            .call_idempotent(RPC_TIMEOUT, move |client| {
                let args = GETATTR3args { object: fh.clone() };
                Box::pin(async move { client.getattr(&args).await })
            })
            .await?;
        unwrap_nfs(reply).map(|ok| ok.obj_attributes)
    }

    async fn raw_lookup(&self, parent: nfs_fh3, name: &str) -> VfsResult<LOOKUP3resok> {
        let owned_name = name.to_owned();
        let reply = self
            .session
            .call_idempotent(RPC_TIMEOUT, move |client| {
                let args = LOOKUP3args {
                    what: owned_diropargs(parent.clone(), &owned_name),
                };
                Box::pin(async move { client.lookup(&args).await })
            })
            .await?;
        unwrap_nfs(reply)
    }

    async fn lookup_fh(&self, parent: nfs_fh3, name: &str) -> VfsResult<NodeAttr> {
        let ok = self.raw_lookup(parent, name).await?;
        self.materialize_node(ok.object, ok.obj_attributes).await
    }

    async fn fetch_child_attr(&self, fh: nfs_fh3) -> VfsResult<Option<NodeAttr>> {
        let id = fh_to_remote_id(&fh)?;
        match self.fetch_fattr(fh).await {
            Ok(fattr) => Ok(fattr_to_node_attr(id, &fattr)),
            Err(VfsError::NotFound | VfsError::Stale) => Ok(None),
            Err(err) => Err(err),
        }
    }

    async fn materialize_node(&self, fh: nfs_fh3, attrs: post_op_attr) -> VfsResult<NodeAttr> {
        let id = fh_to_remote_id(&fh)?;
        let fattr = match attrs {
            Nfs3Option::Some(attr) => attr,
            Nfs3Option::None => self.fetch_fattr(fh).await?,
        };
        require_node_attr(id, &fattr)
    }

    async fn resolve_post_op_node(
        &self,
        parent: nfs_fh3,
        name: &str,
        obj: post_op_fh3,
        attrs: post_op_attr,
    ) -> VfsResult<NodeAttr> {
        match obj {
            Nfs3Option::Some(fh) => self.materialize_node(fh, attrs).await,
            Nfs3Option::None => self.lookup_fh(parent, name).await,
        }
    }

    async fn readdir_plus(&self, dir_fh: &nfs_fh3) -> Result<Vec<DirEntry>, ReaddirPageError> {
        for _ in 0..=MAX_COOKIE_RESTARTS {
            match self.readdir_plus_once(dir_fh).await {
                Err(ReaddirPageError::BadCookie) => {}
                outcome => return outcome,
            }
        }
        Err(ReaddirPageError::Fatal(VfsError::Io(
            "NFS directory changed repeatedly during READDIRPLUS".to_owned(),
        )))
    }

    async fn readdir_plus_once(&self, dir_fh: &nfs_fh3) -> Result<Vec<DirEntry>, ReaddirPageError> {
        let mut cookie = 0_u64;
        let mut cookieverf = cookieverf3::default();
        let mut entries = Vec::new();
        for page in 0..MAX_READDIR_PAGES {
            let fh = dir_fh.clone();
            let dircount = self.limits.dir_pref;
            let maxcount = self.limits.dir_max;
            let reply = self
                .session
                .call_idempotent(RPC_TIMEOUT, move |client| {
                    let args = READDIRPLUS3args {
                        dir: fh.clone(),
                        cookie,
                        cookieverf,
                        dircount,
                        maxcount,
                    };
                    Box::pin(async move { client.readdirplus(&args).await })
                })
                .await
                .map_err(classify_readdirplus_transport)?;
            let ok = classify_readdir_result(reply, true)?;
            let next_cookie = advance_cookie(
                ok.reply.entries.0.last().map(|item| item.cookie),
                cookie,
                ok.reply.eof,
                page,
                "READDIRPLUS",
            )?;
            for item in ok.reply.entries.into_inner() {
                if let Some(entry) = self.convert_plus_entry(dir_fh, item).await? {
                    entries.push(entry);
                }
            }
            if ok.reply.eof {
                return Ok(entries);
            }
            cookie = next_cookie;
            cookieverf = ok.cookieverf;
        }
        Err(ReaddirPageError::Fatal(VfsError::Io(
            "NFS READDIRPLUS exceeded maximum page count".to_owned(),
        )))
    }

    async fn convert_plus_entry(
        &self,
        dir_fh: &nfs_fh3,
        item: entryplus3<'_>,
    ) -> Result<Option<DirEntry>, ReaddirPageError> {
        let Some(name) = decode_valid_name(item.name.as_ref()) else {
            return Ok(None);
        };
        let resolved = match (item.name_handle, item.name_attributes) {
            (Nfs3Option::Some(fh), Nfs3Option::Some(fattr)) => {
                let id = fh_to_remote_id(&fh).map_err(ReaddirPageError::Fatal)?;
                Ok(fattr_to_node_attr(id, &fattr))
            }
            (Nfs3Option::Some(fh), Nfs3Option::None) => self.fetch_child_attr(fh).await,
            (Nfs3Option::None, _) => self.lookup_optional(dir_fh.clone(), &name).await,
        };
        skip_vanished_entry(name, resolved)
    }

    async fn readdir_basic(&self, dir_fh: &nfs_fh3) -> VfsResult<Vec<DirEntry>> {
        for _ in 0..=MAX_COOKIE_RESTARTS {
            match self.readdir_basic_once(dir_fh).await {
                Err(ReaddirPageError::BadCookie) => {}
                Ok(entries) => return Ok(entries),
                Err(ReaddirPageError::Unsupported) => return Err(VfsError::Unsupported),
                Err(ReaddirPageError::Fatal(err)) => return Err(err),
            }
        }
        Err(VfsError::Io(
            "NFS directory changed repeatedly during READDIR".to_owned(),
        ))
    }

    async fn readdir_basic_once(
        &self,
        dir_fh: &nfs_fh3,
    ) -> Result<Vec<DirEntry>, ReaddirPageError> {
        let mut cookie = 0_u64;
        let mut cookieverf = cookieverf3::default();
        let mut entries = Vec::new();
        for page in 0..MAX_READDIR_PAGES {
            let fh = dir_fh.clone();
            let count = self.limits.dir_max;
            let reply = self
                .session
                .call_idempotent(RPC_TIMEOUT, move |client| {
                    let args = READDIR3args {
                        dir: fh.clone(),
                        cookie,
                        cookieverf,
                        count,
                    };
                    Box::pin(async move { client.readdir(&args).await })
                })
                .await
                .map_err(ReaddirPageError::Fatal)?;
            let ok = classify_readdir_result(reply, false)?;
            let next_cookie = advance_cookie(
                ok.reply.entries.0.last().map(|item| item.cookie),
                cookie,
                ok.reply.eof,
                page,
                "READDIR",
            )?;
            for item in ok.reply.entries.into_inner() {
                let Some(name) = decode_valid_name(item.name.as_ref()) else {
                    continue;
                };
                let resolved = self.lookup_optional(dir_fh.clone(), &name).await;
                if let Some(entry) = skip_vanished_entry(name, resolved)? {
                    entries.push(entry);
                }
            }
            if ok.reply.eof {
                return Ok(entries);
            }
            cookie = next_cookie;
            cookieverf = ok.cookieverf;
        }
        Err(ReaddirPageError::Fatal(VfsError::Io(
            "NFS READDIR exceeded maximum page count".to_owned(),
        )))
    }

    async fn lookup_optional(&self, dir_fh: nfs_fh3, name: &str) -> VfsResult<Option<NodeAttr>> {
        let ok = self.raw_lookup(dir_fh, name).await?;
        match ok.obj_attributes {
            Nfs3Option::Some(fattr) => Ok(fattr_to_node_attr(fh_to_remote_id(&ok.object)?, &fattr)),
            Nfs3Option::None => self.fetch_child_attr(ok.object).await,
        }
    }

    async fn commit_handle(&self, handle: WriteHandle, force: bool) -> VfsResult<()> {
        let Some(PendingCommit { fh, generation }) =
            self.lock_handles()?.prepare_commit(handle, force)?
        else {
            return Ok(());
        };
        let reply = self
            .session
            .call_idempotent(IO_RPC_TIMEOUT, move |client| {
                let args = COMMIT3args {
                    file: fh.clone(),
                    offset: 0,
                    count: 0,
                };
                Box::pin(async move { client.commit(&args).await })
            })
            .await?;
        let ok = unwrap_nfs(reply)?;
        self.lock_handles()?
            .record_commit(handle, generation, ok.verf)
    }

    async fn read_chunk(&self, fh: nfs_fh3, offset: u64, count: u32) -> VfsResult<(Bytes, bool)> {
        let reply = self
            .session
            .call_idempotent(IO_RPC_TIMEOUT, move |client| {
                let args = READ3args {
                    file: fh.clone(),
                    offset,
                    count,
                };
                Box::pin(async move { client.read(&args).await })
            })
            .await?;
        let ok = unwrap_nfs(reply)?;
        let chunk = ok.data.into_bytes();
        let max_len = usize::try_from(count)
            .map_err(|_| VfsError::InvalidInput("read chunk exceeds address space".to_owned()))?;
        if chunk.len() > max_len {
            return Err(VfsError::Io(
                "NFS READ returned more bytes than requested".to_owned(),
            ));
        }
        Ok((chunk, ok.eof))
    }

    async fn write_chunk(
        &self,
        handle: WriteHandle,
        target: &WriteTarget,
        offset: u64,
        payload: Bytes,
    ) -> VfsResult<usize> {
        let count = u32::try_from(payload.len())
            .map_err(|_| VfsError::InvalidInput("write chunk exceeds u32".to_owned()))?;
        let fh = target.fh.clone();
        let stable = target.stability;
        let reply = self
            .session
            .call_idempotent(IO_RPC_TIMEOUT, move |client| {
                let args = WRITE3args {
                    file: fh.clone(),
                    offset,
                    count,
                    stable,
                    data: Opaque::from_bytes(payload.clone()),
                };
                Box::pin(async move { client.write(&args).await })
            })
            .await?;
        let ok = unwrap_nfs(reply)?;
        if ok.count == 0 {
            return Err(VfsError::Io("NFS WRITE made zero progress".to_owned()));
        }
        if ok.count > count {
            return Err(VfsError::Io(
                "NFS WRITE acknowledged more bytes than sent".to_owned(),
            ));
        }
        self.lock_handles()?
            .record_write(handle, ok.committed, ok.verf)?;
        usize::try_from(ok.count)
            .map_err(|_| VfsError::Io("NFS WRITE count exceeds address space".to_owned()))
    }
}

#[async_trait]
impl VfsBackend for Nfs3Backend {
    fn root_id(&self) -> RemoteId {
        self.root_id.clone()
    }

    fn capabilities(&self) -> BackendCapabilities {
        capabilities_for_dialect(NfsDialect::V3, false)
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        let fsroot = self.root_fh.clone();
        let reply = self
            .session
            .call_idempotent(RPC_TIMEOUT, move |client| {
                let args = FSSTAT3args {
                    fsroot: fsroot.clone(),
                };
                Box::pin(async move { client.fsstat(&args).await })
            })
            .await?;
        let ok = unwrap_nfs(reply)?;
        Ok(fsstat_to_fs_stats(&ok, self.namelen))
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        let valid = validate_entry_name(name)?;
        let parent_fh = remote_id_to_fh(parent)?;
        self.lookup_fh(parent_fh, valid).await
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        let fh = remote_id_to_fh(id)?;
        let attr = self.fetch_fattr(fh).await?;
        require_node_attr(id.clone(), &attr)
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let dir_fh = remote_id_to_fh(id)?;
        if self.readdirplus_supported.load(Ordering::Relaxed) {
            match self.readdir_plus(&dir_fh).await {
                Ok(entries) => return Ok(entries),
                Err(ReaddirPageError::Unsupported) => {
                    self.readdirplus_supported.store(false, Ordering::Relaxed);
                }
                Err(ReaddirPageError::Fatal(err)) => return Err(err),
                Err(ReaddirPageError::BadCookie) => {
                    return Err(VfsError::Io("NFS READDIRPLUS cookie mismatch".to_owned()));
                }
            }
        }
        self.readdir_basic(&dir_fh).await
    }

    async fn readlink(&self, id: &RemoteId) -> VfsResult<Bytes> {
        let fh = remote_id_to_fh(id)?;
        let reply = self
            .session
            .call_idempotent(RPC_TIMEOUT, move |client| {
                let args = READLINK3args {
                    symlink: fh.clone(),
                };
                Box::pin(async move { client.readlink(&args).await })
            })
            .await?;
        let ok = unwrap_nfs(reply)?;
        Ok(ok.data.0.into_bytes())
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let fh = remote_id_to_fh(id)?;
        self.lock_handles()?.insert_read(fh)
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        let fh = self.lock_handles()?.read_fh(handle)?;
        if size == 0 {
            return Ok(Bytes::new());
        }
        let target = usize::try_from(size)
            .map_err(|_| VfsError::InvalidInput("read length exceeds address space".to_owned()))?;
        let mut remaining = size;
        let mut cursor = offset;
        let mut combined: Option<BytesMut> = None;
        while remaining > 0 {
            let request_len = remaining.min(self.limits.read_chunk);
            let (chunk, eof) = self.read_chunk(fh.clone(), cursor, request_len).await?;
            let chunk_u32 = u32::try_from(chunk.len())
                .map_err(|_| VfsError::Io("NFS READ chunk exceeds u32".to_owned()))?;
            if combined.is_none() && (eof || chunk.is_empty() || chunk_u32 == remaining) {
                return Ok(chunk);
            }
            let buf = combined.get_or_insert_with(|| BytesMut::with_capacity(target));
            buf.extend_from_slice(&chunk);
            if eof || chunk.is_empty() {
                break;
            }
            remaining -= chunk_u32;
            cursor = cursor
                .checked_add(u64::from(chunk_u32))
                .ok_or_else(|| VfsError::InvalidInput("read offset overflow".to_owned()))?;
        }
        Ok(combined.map_or_else(Bytes::new, BytesMut::freeze))
    }

    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle> {
        let fh = remote_id_to_fh(id)?;
        if flags.cast_signed() & libc::O_TRUNC != 0 {
            let truncate = SetAttr {
                size: Some(0),
                ..SetAttr::default()
            };
            let _ = self.setattr(id, truncate).await?;
        }
        self.lock_handles()?
            .insert_write(fh, stability_from_open_flags(flags))
    }

    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32> {
        let target = self.lock_handles()?.write_target(handle)?;
        let total = u32::try_from(data.len())
            .map_err(|_| VfsError::InvalidInput("write length exceeds u32".to_owned()))?;
        if total == 0 {
            return Ok(0);
        }
        let max_chunk = usize::try_from(self.limits.write_chunk)
            .map_err(|_| VfsError::Io("write chunk limit exceeds address space".to_owned()))?;
        let mut written = 0_usize;
        while written < data.len() {
            let end = written + (data.len() - written).min(max_chunk);
            let written_u64 = u64::try_from(written)
                .map_err(|_| VfsError::InvalidInput("write offset overflow".to_owned()))?;
            let cursor = offset
                .checked_add(written_u64)
                .ok_or_else(|| VfsError::InvalidInput("write offset overflow".to_owned()))?;
            written += self
                .write_chunk(handle, &target, cursor, data.slice(written..end))
                .await?;
        }
        u32::try_from(written)
            .map_err(|_| VfsError::Io("written byte count exceeds u32".to_owned()))
    }

    async fn flush(&self, handle: WriteHandle) -> VfsResult<()> {
        self.commit_handle(handle, false).await
    }

    async fn fsync(&self, handle: WriteHandle, _datasync: bool) -> VfsResult<()> {
        self.commit_handle(handle, true).await
    }

    async fn release(&self, handle: OpenHandle) -> VfsResult<()> {
        self.lock_handles()?.remove(handle)
    }

    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        mode: u32,
        flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)> {
        let valid = validate_entry_name(name)?.to_owned();
        let parent_fh = remote_id_to_fh(parent)?;
        let exclusive = flags.cast_signed() & libc::O_EXCL != 0;
        let truncate = !exclusive && (flags.cast_signed() & libc::O_TRUNC != 0);
        let rpc_parent = parent_fh.clone();
        let rpc_name = valid.clone();
        let reply = self
            .session
            .call_once(RPC_TIMEOUT, move |client| {
                let mut sattr = mode_sattr3(mode);
                if truncate {
                    sattr.size = Nfs3Option::Some(0);
                }
                let how = if exclusive {
                    createhow3::GUARDED(sattr)
                } else {
                    createhow3::UNCHECKED(sattr)
                };
                let args = CREATE3args {
                    where_: owned_diropargs(rpc_parent.clone(), &rpc_name),
                    how,
                };
                Box::pin(async move { client.create(&args).await })
            })
            .await?;
        let ok = unwrap_nfs(reply)?;
        let attr = self
            .resolve_post_op_node(parent_fh, &valid, ok.obj, ok.obj_attributes)
            .await?;
        let child_fh = remote_id_to_fh(&attr.id)?;
        let handle = self
            .lock_handles()?
            .insert_write(child_fh, stability_from_open_flags(flags))?;
        Ok((attr, handle))
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let fh = remote_id_to_fh(id)?;
        let new_attributes = setattr_to_sattr3(attr)?;
        let reply = self
            .session
            .call_idempotent(RPC_TIMEOUT, move |client| {
                let args = SETATTR3args {
                    object: fh.clone(),
                    new_attributes: new_attributes.clone(),
                    guard: Nfs3Option::None,
                };
                Box::pin(async move { client.setattr(&args).await })
            })
            .await?;
        let ok = unwrap_nfs(reply)?;
        match ok.obj_wcc.after {
            Nfs3Option::Some(fattr) => require_node_attr(id.clone(), &fattr),
            Nfs3Option::None => self.getattr(id).await,
        }
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let valid = validate_entry_name(name)?.to_owned();
        let parent_fh = remote_id_to_fh(parent)?;
        let reply = self
            .session
            .call_once(RPC_TIMEOUT, move |client| {
                let args = REMOVE3args {
                    object: owned_diropargs(parent_fh.clone(), &valid),
                };
                Box::pin(async move { client.remove(&args).await })
            })
            .await?;
        unwrap_nfs(reply).map(|_| ())
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, mode: u32) -> VfsResult<NodeAttr> {
        let valid = validate_entry_name(name)?.to_owned();
        let parent_fh = remote_id_to_fh(parent)?;
        let rpc_parent = parent_fh.clone();
        let rpc_name = valid.clone();
        let reply = self
            .session
            .call_once(RPC_TIMEOUT, move |client| {
                let args = MKDIR3args {
                    where_: owned_diropargs(rpc_parent.clone(), &rpc_name),
                    attributes: mode_sattr3(mode),
                };
                Box::pin(async move { client.mkdir(&args).await })
            })
            .await?;
        let ok = unwrap_nfs(reply)?;
        self.resolve_post_op_node(parent_fh, &valid, ok.obj, ok.obj_attributes)
            .await
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let valid = validate_entry_name(name)?.to_owned();
        let parent_fh = remote_id_to_fh(parent)?;
        let reply = self
            .session
            .call_once(RPC_TIMEOUT, move |client| {
                let args = RMDIR3args {
                    object: owned_diropargs(parent_fh.clone(), &valid),
                };
                Box::pin(async move { client.rmdir(&args).await })
            })
            .await?;
        unwrap_nfs(reply).map(|_| ())
    }

    async fn rename(
        &self,
        old_parent: &RemoteId,
        old_name: &str,
        new_parent: &RemoteId,
        new_name: &str,
        flags: u32,
    ) -> VfsResult<()> {
        if flags != 0 {
            return Err(VfsError::Unsupported);
        }
        let from_name = validate_entry_name(old_name)?.to_owned();
        let to_name = validate_entry_name(new_name)?.to_owned();
        let from_fh = remote_id_to_fh(old_parent)?;
        let to_fh = remote_id_to_fh(new_parent)?;
        let reply = self
            .session
            .call_once(RPC_TIMEOUT, move |client| {
                let args = RENAME3args {
                    from: owned_diropargs(from_fh.clone(), &from_name),
                    to: owned_diropargs(to_fh.clone(), &to_name),
                };
                Box::pin(async move { client.rename(&args).await })
            })
            .await?;
        unwrap_nfs(reply).map(|_| ())
    }
}

fn unwrap_nfs<T, E>(reply: Nfs3Result<T, E>) -> VfsResult<T> {
    match reply {
        Nfs3Result::Ok(ok) => Ok(ok),
        Nfs3Result::Err((stat, _)) => Err(map_nfs_stat(stat)),
    }
}

fn classify_readdirplus_transport(err: VfsError) -> ReaddirPageError {
    if err == VfsError::Unsupported {
        ReaddirPageError::Unsupported
    } else {
        ReaddirPageError::Fatal(err)
    }
}

fn classify_readdir_result<T, E>(
    reply: Nfs3Result<T, E>,
    allow_notsupp: bool,
) -> Result<T, ReaddirPageError> {
    match reply {
        Nfs3Result::Ok(ok) => Ok(ok),
        Nfs3Result::Err((nfsstat3::NFS3ERR_BAD_COOKIE, _)) => Err(ReaddirPageError::BadCookie),
        Nfs3Result::Err((nfsstat3::NFS3ERR_NOTSUPP, _)) if allow_notsupp => {
            Err(ReaddirPageError::Unsupported)
        }
        Nfs3Result::Err((stat, _)) => Err(ReaddirPageError::Fatal(map_nfs_stat(stat))),
    }
}

fn advance_cookie(
    last_cookie: Option<u64>,
    previous: u64,
    eof: bool,
    page: usize,
    op_name: &str,
) -> Result<u64, ReaddirPageError> {
    if eof {
        return Ok(last_cookie.unwrap_or(previous));
    }
    let Some(next) = last_cookie else {
        return Err(ReaddirPageError::Fatal(VfsError::Io(format!(
            "NFS {op_name} returned an empty non-EOF page"
        ))));
    };
    if next == 0 || (page > 0 && next == previous) {
        return Err(ReaddirPageError::Fatal(VfsError::Io(format!(
            "NFS {op_name} cookie did not advance"
        ))));
    }
    Ok(next)
}

fn skip_vanished_entry(
    name: String,
    resolved: VfsResult<Option<NodeAttr>>,
) -> Result<Option<DirEntry>, ReaddirPageError> {
    match resolved {
        Ok(Some(attr)) => Ok(Some(DirEntry { name, attr })),
        Ok(None) | Err(VfsError::NotFound) => Ok(None),
        Err(err) => Err(ReaddirPageError::Fatal(err)),
    }
}
