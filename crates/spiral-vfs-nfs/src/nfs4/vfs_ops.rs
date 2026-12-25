use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use bytes::{Bytes, BytesMut};
use nfs_rs::{
    DirectoryCookie, Mount, Nfs4ErrorCode, NfsError, OPEN_BOTH, OPEN_READ, OPEN_WRITE,
    ReaddirplusEntry,
};
use spiral_vfs_fuse::{
    BackendCapabilities, DirEntry, FsStats, NodeAttr, OpenHandle, ReadHandle, RemoteId, SetAttr,
    VfsBackend, VfsError, VfsResult, WriteHandle, validate_entry_name,
};

use super::{
    MAX_COOKIE_RESTARTS, MAX_READDIR_PAGES, Nfs4Backend, close_on_release, close_quietly,
    finish_open_registration, run_raw_timed,
};
use crate::client::{IO_RPC_TIMEOUT, RPC_TIMEOUT};
use crate::dialect::{capabilities_for_dialect, unwrap_outcome};
use crate::error::{is_nfs4_copy_op_unsupported, is_nfs4_reconnectable, map_nfs4_error};
use crate::export::decode_valid_name;
use crate::handle::{decode_v4_handle, encode_v4_handle};
use crate::nfs4_state::V4ReleaseTarget;
use crate::types::{
    nfs4_attr_to_node_attr, nfs4_fsstat_to_fs_stats, require_nfs4_node_attr, timestamp_to_nfs4_time,
};

impl Nfs4Backend {
    async fn readdir_pass(&self, dir_fh: &Bytes) -> nfs_rs::Result<VfsResult<Vec<DirEntry>>> {
        let mount = self.shared.current().await.mount;
        let mut position = DirectoryCookie::default();
        let mut seen = HashSet::from([0_u64]);
        let mut entries = Vec::new();
        for _ in 0..MAX_READDIR_PAGES {
            let page = run_raw_timed(
                RPC_TIMEOUT,
                mount.readdirplus_page(dir_fh.clone(), position),
            )
            .await?;
            for raw in page.entries {
                match self.convert_dir_entry(&mount, dir_fh, raw).await {
                    Ok(Some((raw_fh, entry))) => {
                        if let Ok(mut hints) = self.lock_parents() {
                            hints.record(raw_fh, dir_fh.clone(), entry.name.as_bytes());
                        }
                        entries.push(entry);
                    }
                    Ok(None) => {}
                    Err(err) => return Ok(Err(err)),
                }
            }
            if page.eof {
                return Ok(Ok(entries));
            }
            if !seen.insert(page.next.cookie) {
                return Err(NfsError::Xdr("NFSv4 READDIR cookie repeated".to_owned()));
            }
            position = page.next;
        }
        Err(NfsError::Xdr(
            "NFSv4 READDIR exceeded maximum page count".to_owned(),
        ))
    }

    async fn convert_dir_entry(
        &self,
        mount: &Arc<dyn Mount>,
        dir_fh: &Bytes,
        raw: ReaddirplusEntry,
    ) -> VfsResult<Option<(Bytes, DirEntry)>> {
        let Some(name) = decode_valid_name(&raw.file_name) else {
            return Ok(None);
        };
        let handle = if raw.handle.is_empty() {
            raw.attr
                .as_ref()
                .filter(|attr| !attr.filehandle.is_empty())
                .map(|attr| attr.filehandle.clone())
        } else {
            Some(raw.handle)
        };
        let resolved = match (handle, raw.attr) {
            (Some(fh), Some(attr)) => {
                let id = encode_v4_handle(&fh)?;
                nfs4_attr_to_node_attr(id, &attr).map(|node| (fh, node))
            }
            (Some(fh), None) => Self::fetch_child_attr(mount, fh.clone())
                .await?
                .map(|node| (fh, node)),
            (None, _) => self.lookup_dir_child(mount, dir_fh, &raw.file_name).await?,
        };
        Ok(resolved.map(|(fh, attr)| (fh, DirEntry { name, attr })))
    }

    async fn lookup_dir_child(
        &self,
        mount: &Arc<dyn Mount>,
        dir_fh: &Bytes,
        raw_name: &[u8],
    ) -> VfsResult<Option<(Bytes, NodeAttr)>> {
        let obj = match run_raw_timed(RPC_TIMEOUT, mount.lookup(dir_fh.clone(), raw_name)).await {
            Ok(obj) => obj,
            Err(err) if err.is_not_found() => return Ok(None),
            Err(err) => return Err(map_nfs4_error(&err)),
        };
        let node = match obj.attr {
            Some(attr) => nfs4_attr_to_node_attr(encode_v4_handle(&obj.fh)?, &attr),
            None => Self::fetch_child_attr(mount, obj.fh.clone()).await?,
        };
        Ok(node.map(|attr| (obj.fh, attr)))
    }

    async fn try_clone(
        &self,
        mount: &Arc<dyn Mount>,
        src_fh: &Bytes,
        src_off: u64,
        dst_fh: &Bytes,
        dst_off: u64,
        len: u64,
    ) -> VfsResult<Option<u64>> {
        if !self.clone_supported.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let Some(blk) = self.clone_blksize.map(u64::from) else {
            return Ok(None);
        };
        if !is_aligned_range(src_off, dst_off, len, blk)
            || overlaps_same_file(src_fh, src_off, dst_fh, dst_off, len)
        {
            return Ok(None);
        }
        match run_raw_timed(
            IO_RPC_TIMEOUT,
            mount.clone_range(src_fh.clone(), dst_fh.clone(), src_off, dst_off, len),
        )
        .await
        {
            Ok(()) => Ok(Some(len)),
            Err(err) if is_nfs4_copy_op_unsupported(&err) => {
                self.clone_supported.store(false, Ordering::Relaxed);
                Ok(None)
            }
            Err(err)
                if matches!(
                    unwrap_outcome(&err),
                    NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_INVAL | Nfs4ErrorCode::NFS4ERR_XDEV)
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(map_nfs4_error(&err)),
        }
    }
}

#[async_trait]
impl VfsBackend for Nfs4Backend {
    fn root_id(&self) -> RemoteId {
        self.root_id.clone()
    }

    fn capabilities(&self) -> BackendCapabilities {
        capabilities_for_dialect(self.dialect, self.can_copy_range.load(Ordering::Relaxed))
    }

    async fn statfs(&self) -> VfsResult<FsStats> {
        let stat = self
            .call_idempotent(RPC_TIMEOUT, |mount| async move { mount.fsstat().await })
            .await?;
        Ok(nfs4_fsstat_to_fs_stats(&stat, self.namelen))
    }

    async fn lookup(&self, parent: &RemoteId, name: &str) -> VfsResult<NodeAttr> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let lookup_parent = parent_fh.clone();
        let lookup_name = valid.clone();
        let obj = self
            .call_idempotent(RPC_TIMEOUT, move |mount| {
                let dir = lookup_parent.clone();
                let leaf = lookup_name.clone();
                async move { mount.lookup(dir, &leaf).await }
            })
            .await?;
        let mount = self.shared.current().await.mount;
        let attr = self
            .materialize_node(&mount, obj.fh.clone(), obj.attr)
            .await?;
        self.lock_parents()?.record(obj.fh, parent_fh, &valid);
        Ok(attr)
    }

    async fn getattr(&self, id: &RemoteId) -> VfsResult<NodeAttr> {
        let fh = decode_v4_handle(id)?;
        let attr = self
            .call_idempotent(RPC_TIMEOUT, move |mount| {
                let target = fh.clone();
                async move { mount.getattr(target).await }
            })
            .await?;
        require_nfs4_node_attr(id.clone(), &attr)
    }

    async fn readlink(&self, id: &RemoteId) -> VfsResult<Bytes> {
        let fh = decode_v4_handle(id)?;
        self.call_idempotent(RPC_TIMEOUT, move |mount| {
            let target = fh.clone();
            async move { mount.readlink(target).await }
        })
        .await
    }

    async fn readdir(&self, id: &RemoteId) -> VfsResult<Vec<DirEntry>> {
        let dir_fh = decode_v4_handle(id)?;
        let mut reconnected = false;
        for _ in 0..=MAX_COOKIE_RESTARTS {
            let current = self.shared.current().await;
            match self.readdir_pass(&dir_fh).await {
                Ok(result) => return result,
                Err(err) if err.is_bad_directory_cookie() => {}
                Err(err) if !reconnected && is_nfs4_reconnectable(&err) => {
                    let _ = self.reconnect(&current).await?;
                    reconnected = true;
                }
                Err(err) => return Err(map_nfs4_error(&err)),
            }
        }
        Err(VfsError::Io(
            "NFSv4 directory changed repeatedly during READDIR".to_owned(),
        ))
    }

    async fn open_read(&self, id: &RemoteId) -> VfsResult<ReadHandle> {
        let fh = decode_v4_handle(id)?;
        let slot = self.live_mount().await?;
        let open_gen = self.try_open_with_hint(&slot, &fh, OPEN_READ).await?;
        let inserted = self.lock_handles()?.insert_read(fh.clone(), open_gen);
        finish_open_registration(&slot.mount, fh, open_gen.is_some(), inserted).await
    }

    async fn read(&self, handle: ReadHandle, offset: u64, size: u32) -> VfsResult<Bytes> {
        let entry = self.lock_handles()?.read_entry(handle)?;
        if size == 0 {
            return Ok(Bytes::new());
        }
        let target = usize::try_from(size)
            .map_err(|_| VfsError::InvalidInput("read length exceeds address space".to_owned()))?;
        let mut remaining = size;
        let mut cursor = offset;
        let mut combined: Option<BytesMut> = None;
        while remaining > 0 {
            let fh = entry.fh.clone();
            let chunk = self
                .call_idempotent(IO_RPC_TIMEOUT, move |mount| {
                    let file = fh.clone();
                    let max_read = mount.get_max_read_size().max(1);
                    let count = remaining.min(max_read);
                    async move { mount.read(file, cursor, count).await }
                })
                .await?;
            let chunk_u32 = u32::try_from(chunk.len())
                .map_err(|_| VfsError::Io("NFSv4 READ chunk exceeds u32".to_owned()))?;
            if combined.is_none() && (chunk.is_empty() || chunk_u32 == remaining) {
                return Ok(chunk);
            }
            let buf = combined.get_or_insert_with(|| BytesMut::with_capacity(target));
            buf.extend_from_slice(&chunk);
            if chunk.is_empty() {
                break;
            }
            remaining = remaining.checked_sub(chunk_u32).ok_or_else(|| {
                VfsError::Io("NFSv4 READ returned more bytes than requested".to_owned())
            })?;
            cursor = cursor
                .checked_add(u64::from(chunk_u32))
                .ok_or_else(|| VfsError::InvalidInput("read offset overflow".to_owned()))?;
        }
        Ok(combined.map_or_else(Bytes::new, BytesMut::freeze))
    }

    async fn open_write(&self, id: &RemoteId, flags: u32) -> VfsResult<WriteHandle> {
        let fh = decode_v4_handle(id)?;
        let signed = flags.cast_signed();
        let access = if signed & libc::O_ACCMODE == libc::O_RDWR {
            OPEN_BOTH
        } else {
            OPEN_WRITE
        };
        let sync_write = signed & (libc::O_SYNC | libc::O_DSYNC) != 0;
        let slot = self.live_mount().await?;
        let open_gen = self.try_open_with_hint(&slot, &fh, access).await?;
        if signed & libc::O_TRUNC != 0
            && let Err(err) = run_raw_timed(
                RPC_TIMEOUT,
                slot.mount
                    .setattr(fh.clone(), None, None, None, None, Some(0), None, None),
            )
            .await
        {
            if open_gen.is_some() {
                close_quietly(&slot.mount, fh).await;
            }
            return Err(map_nfs4_error(&err));
        }
        let inserted = self
            .lock_handles()?
            .insert_write(fh.clone(), open_gen, sync_write);
        finish_open_registration(&slot.mount, fh, open_gen.is_some(), inserted).await
    }

    async fn write(&self, handle: WriteHandle, offset: u64, data: Bytes) -> VfsResult<u32> {
        let slot = self.live_mount().await?;
        let target = self.lock_handles()?.write_target(handle)?;
        let total = u32::try_from(data.len())
            .map_err(|_| VfsError::InvalidInput("write length exceeds u32".to_owned()))?;
        if total == 0 {
            return Ok(0);
        }
        let max_chunk = usize::try_from(slot.mount.get_max_write_size().max(1))
            .map_err(|_| VfsError::Io("NFSv4 write chunk exceeds address space".to_owned()))?;
        let mut written = 0_usize;
        while written < data.len() {
            let end = written + (data.len() - written).min(max_chunk);
            let chunk = data.slice(written..end);
            let sent = u32::try_from(chunk.len())
                .map_err(|_| VfsError::InvalidInput("write chunk exceeds u32".to_owned()))?;
            let written_u64 = u64::try_from(written)
                .map_err(|_| VfsError::InvalidInput("write offset overflow".to_owned()))?;
            let cursor = offset
                .checked_add(written_u64)
                .ok_or_else(|| VfsError::InvalidInput("write offset overflow".to_owned()))?;
            let outcome = run_raw_timed(
                IO_RPC_TIMEOUT,
                slot.mount.write(target.fh.clone(), cursor, chunk),
            )
            .await
            .map_err(|err| map_nfs4_error(&err))?;
            if outcome.count == 0 || outcome.count > sent {
                return Err(VfsError::Io(
                    "NFSv4 WRITE returned an invalid byte count".to_owned(),
                ));
            }
            let step = usize::try_from(outcome.count)
                .map_err(|_| VfsError::Io("NFSv4 WRITE count exceeds address space".to_owned()))?;
            let needs_flush =
                self.lock_handles()?
                    .record_write(handle, slot.generation, outcome)?;
            if needs_flush {
                self.commit_handle(handle, false).await?;
            }
            written += step;
        }
        if target.sync_write {
            self.commit_handle(handle, false).await?;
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
        let Some(V4ReleaseTarget {
            fh,
            open_gen,
            prior_error,
        }) = self.lock_handles()?.remove(handle)
        else {
            return Ok(());
        };
        let close_err = match open_gen {
            Some(expected_gen) => {
                let current = self.shared.current().await;
                if current.generation == expected_gen {
                    close_on_release(&current.mount, fh).await
                } else {
                    None
                }
            }
            None => None,
        };
        prior_error.or(close_err).map_or(Ok(()), Err)
    }

    async fn create(
        &self,
        parent: &RemoteId,
        name: &str,
        mode: u32,
        flags: u32,
    ) -> VfsResult<(NodeAttr, WriteHandle)> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let signed = flags.cast_signed();
        let exclusive = signed & libc::O_EXCL != 0;
        let truncate = !exclusive && (signed & libc::O_TRUNC != 0);
        let sync_write = signed & (libc::O_SYNC | libc::O_DSYNC) != 0;
        let slot = self.live_mount().await?;
        // nfs-rs 0.13 keeps guarded creation pub(crate), so check existence before UNCHECKED OPEN.
        if exclusive {
            match run_raw_timed(RPC_TIMEOUT, slot.mount.lookup(parent_fh.clone(), &valid)).await {
                Ok(_) => return Err(VfsError::AlreadyExists),
                Err(err) if err.is_not_found() => {}
                Err(err) => return Err(map_nfs4_error(&err)),
            }
        }
        let obj = run_raw_timed(
            RPC_TIMEOUT,
            slot.mount
                .create(parent_fh.clone(), &valid, Some(mode & 0o7777)),
        )
        .await
        .map_err(|err| map_nfs4_error(&err))?;
        let finish = async {
            if truncate {
                run_raw_timed(
                    RPC_TIMEOUT,
                    slot.mount
                        .setattr(obj.fh.clone(), None, None, None, None, Some(0), None, None),
                )
                .await
                .map_err(|err| map_nfs4_error(&err))?;
            }
            let attr = self
                .materialize_node(
                    &slot.mount,
                    obj.fh.clone(),
                    if truncate { None } else { obj.attr },
                )
                .await?;
            let (handle, stale_open) = self.lock_handles()?.insert_write(
                obj.fh.clone(),
                Some(slot.generation),
                sync_write,
            )?;
            self.lock_parents()?
                .record(obj.fh.clone(), parent_fh, &valid);
            Ok(((attr, handle), stale_open))
        }
        .await;
        finish_open_registration(&slot.mount, obj.fh, true, finish).await
    }

    async fn setattr(&self, id: &RemoteId, attr: SetAttr) -> VfsResult<NodeAttr> {
        let fh = decode_v4_handle(id)?;
        let mode = attr.mode.map(|bits| bits & 0o7777);
        let atime = attr.atime.map(timestamp_to_nfs4_time).transpose()?;
        let mtime = attr.mtime.map(timestamp_to_nfs4_time).transpose()?;
        self.call_idempotent(RPC_TIMEOUT, move |mount| {
            let target = fh.clone();
            async move {
                mount
                    .setattr(
                        target, None, mode, attr.uid, attr.gid, attr.size, atime, mtime,
                    )
                    .await
            }
        })
        .await?;
        self.getattr(id).await
    }

    async fn unlink(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let dir = parent_fh.clone();
        let leaf = valid.clone();
        self.call_once(RPC_TIMEOUT, |mount| async move {
            mount.remove(dir, &leaf).await
        })
        .await?;
        self.lock_parents()?.remove_entry(&parent_fh, &valid);
        Ok(())
    }

    async fn mkdir(&self, parent: &RemoteId, name: &str, mode: u32) -> VfsResult<NodeAttr> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let dir = parent_fh.clone();
        let leaf = valid.clone();
        let obj = self
            .call_once(RPC_TIMEOUT, |mount| async move {
                mount.mkdir(dir, &leaf, mode & 0o7777).await
            })
            .await?;
        let mount = self.shared.current().await.mount;
        let attr = self
            .materialize_node(&mount, obj.fh.clone(), obj.attr)
            .await?;
        self.lock_parents()?.record(obj.fh, parent_fh, &valid);
        Ok(attr)
    }

    async fn rmdir(&self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let valid = validate_entry_name(name)?.as_bytes().to_vec();
        let parent_fh = decode_v4_handle(parent)?;
        let dir = parent_fh.clone();
        let leaf = valid.clone();
        self.call_once(
            RPC_TIMEOUT,
            |mount| async move { mount.rmdir(dir, &leaf).await },
        )
        .await?;
        self.lock_parents()?.remove_entry(&parent_fh, &valid);
        Ok(())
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
        let from_name = validate_entry_name(old_name)?.as_bytes().to_vec();
        let to_name = validate_entry_name(new_name)?.as_bytes().to_vec();
        let from_fh = decode_v4_handle(old_parent)?;
        let to_fh = decode_v4_handle(new_parent)?;
        let rpc_from = from_fh.clone();
        let rpc_from_name = from_name.clone();
        let rpc_to = to_fh.clone();
        let rpc_to_name = to_name.clone();
        self.call_once(RPC_TIMEOUT, |mount| async move {
            mount
                .rename(rpc_from, &rpc_from_name, rpc_to, &rpc_to_name)
                .await
        })
        .await?;
        self.lock_parents()?
            .rename_entry(&from_fh, &from_name, &to_fh, &to_name);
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
        if !self.can_copy_range.load(Ordering::Relaxed) {
            return Err(VfsError::Unsupported);
        }
        if len == 0 {
            return Ok(0);
        }
        let src_entry = self.lock_handles()?.read_entry(src)?;
        let dst_target = self.lock_handles()?.write_target(dst)?;
        let slot = self.shared.current().await;
        if src_entry.open_gen != Some(slot.generation)
            || dst_target.open_gen != Some(slot.generation)
        {
            return Err(VfsError::Unsupported);
        }
        self.commit_handle(dst, false).await?;
        if let Some(cloned) = self
            .try_clone(
                &slot.mount,
                &src_entry.fh,
                src_off,
                &dst_target.fh,
                dst_off,
                len,
            )
            .await?
        {
            return Ok(cloned);
        }
        if src_entry.fh == dst_target.fh {
            return Err(VfsError::Unsupported);
        }
        match run_raw_timed(
            IO_RPC_TIMEOUT,
            slot.mount
                .copy_range(src_entry.fh, dst_target.fh, src_off, dst_off, len),
        )
        .await
        {
            Ok(copied) => Ok(copied.count),
            Err(err) if is_nfs4_copy_op_unsupported(&err) => {
                self.can_copy_range.store(false, Ordering::Relaxed);
                Err(VfsError::Unsupported)
            }
            Err(err)
                if matches!(
                    unwrap_outcome(&err),
                    NfsError::Nfs4(Nfs4ErrorCode::NFS4ERR_XDEV)
                ) =>
            {
                Err(VfsError::Unsupported)
            }
            Err(err) => Err(map_nfs4_error(&err)),
        }
    }
}

fn is_aligned_range(src_off: u64, dst_off: u64, len: u64, block_size: u64) -> bool {
    block_size > 0
        && src_off.is_multiple_of(block_size)
        && dst_off.is_multiple_of(block_size)
        && len.is_multiple_of(block_size)
}

fn overlaps_same_file(
    src_fh: &Bytes,
    src_off: u64,
    dst_fh: &Bytes,
    dst_off: u64,
    len: u64,
) -> bool {
    if src_fh != dst_fh {
        return false;
    }
    let (Some(src_end), Some(dst_end)) = (src_off.checked_add(len), dst_off.checked_add(len))
    else {
        return true;
    };
    src_off < dst_end && dst_off < src_end
}
