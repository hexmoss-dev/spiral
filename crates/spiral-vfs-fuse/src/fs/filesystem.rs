use std::ffi::{OsStr, OsString};
use std::future::{Future, ready};
use std::num::NonZeroU32;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::stream::{self, Stream};
use rfuse3::Inode;
use rfuse3::raw::reply::{
    DirectoryEntry, DirectoryEntryPlus, ReplyAttr, ReplyCopyFileRange, ReplyCreated, ReplyData,
    ReplyDirectory, ReplyDirectoryPlus, ReplyEntry, ReplyInit, ReplyOpen, ReplyStatFs, ReplyWrite,
};
use rfuse3::raw::{Filesystem, Request};

use super::{AdapterInner, DEFAULT_MAX_WRITE, FuseAdapter};
use crate::backend::{FsStats, OpenHandle, SetAttr, VfsBackend};
use crate::error::VfsError;
use crate::name::validate_os_entry_name;

/// Counts kernel `readdirplus` lookups only after `rfuse3` advances past an entry,
/// because `rfuse3` breaks without serializing the last yielded item on buffer overflow.
struct ReaddirPlusStream<B: VfsBackend> {
    inner: Arc<AdapterInner<B>>,
    items: std::vec::IntoIter<DirectoryEntryPlus>,
    pending_ino: Option<u64>,
}

impl<B: VfsBackend> Unpin for ReaddirPlusStream<B> {}

impl<B: VfsBackend> Stream for ReaddirPlusStream<B> {
    type Item = rfuse3::Result<DirectoryEntryPlus>;

    fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(prev_ino) = this.pending_ino.take()
            && let Ok(mut state) = this.inner.state.lock()
        {
            state.inodes.inc_lookup(prev_ino);
        }
        match this.items.next() {
            Some(entry) => {
                if entry.name != "." && entry.name != ".." {
                    this.pending_ino = Some(entry.inode);
                }
                Poll::Ready(Some(Ok(entry)))
            }
            None => Poll::Ready(None),
        }
    }
}

fn statfs_to_reply(stats: FsStats) -> ReplyStatFs {
    ReplyStatFs {
        blocks: stats.blocks,
        bfree: stats.bfree,
        bavail: stats.bavail,
        files: stats.files,
        ffree: stats.ffree,
        bsize: stats.bsize,
        namelen: stats.namelen,
        frsize: stats.frsize,
    }
}

impl<B: VfsBackend> Filesystem for FuseAdapter<B> {
    fn init(&self, _req: Request) -> impl Future<Output = rfuse3::Result<ReplyInit>> + Send {
        let max_write = NonZeroU32::new(self.inner.config.max_write)
            .or_else(|| NonZeroU32::new(DEFAULT_MAX_WRITE))
            .expect("default max_write is non-zero");
        ready(Ok(ReplyInit { max_write }))
    }

    fn destroy(&self, _req: Request) -> impl Future<Output = ()> + Send {
        if let Ok(mut map) = self.inner.inflight.lock() {
            for (_, token) in map.drain() {
                token.cancel();
            }
        }
        ready(())
    }

    async fn statfs(&self, req: Request, _inode: Inode) -> rfuse3::Result<ReplyStatFs> {
        let stats = self
            .run_op(
                req.unique,
                self.inner.config.metadata_timeout,
                self.inner.backend.statfs(),
            )
            .await?;
        Ok(statfs_to_reply(stats))
    }

    async fn lookup(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
    ) -> rfuse3::Result<ReplyEntry> {
        self.do_lookup(req.unique, parent, name)
            .await
            .map_err(Into::into)
    }

    fn forget(&self, _req: Request, inode: Inode, nlookup: u64) -> impl Future<Output = ()> + Send {
        self.forget_inodes(&[(inode, nlookup)]);
        ready(())
    }

    fn batch_forget(
        &self,
        _req: Request,
        inodes: &[(Inode, u64)],
    ) -> impl Future<Output = ()> + Send {
        self.forget_inodes(inodes);
        ready(())
    }

    async fn readlink(&self, req: Request, inode: Inode) -> rfuse3::Result<ReplyData> {
        let remote_id = self.remote_id(inode)?;
        let target = self
            .run_op(
                req.unique,
                self.inner.config.metadata_timeout,
                self.inner.backend.readlink(&remote_id),
            )
            .await?;
        Ok(ReplyData { data: target })
    }

    async fn getattr(
        &self,
        req: Request,
        inode: Inode,
        _fh: Option<u64>,
        _flags: u32,
    ) -> rfuse3::Result<ReplyAttr> {
        let attr = self.fetch_attr(req.unique, inode).await?;
        Ok(ReplyAttr {
            ttl: self.inner.config.metadata_ttl,
            attr: self.to_file_attr(inode, &attr),
        })
    }

    async fn setattr(
        &self,
        req: Request,
        inode: Inode,
        _fh: Option<u64>,
        set_attr: rfuse3::SetAttr,
    ) -> rfuse3::Result<ReplyAttr> {
        self.require_writable()?;
        let remote_id = self.remote_id(inode)?;
        let updated = self
            .run_op(
                req.unique,
                self.inner.config.metadata_timeout,
                self.inner
                    .backend
                    .setattr(&remote_id, SetAttr::from(set_attr)),
            )
            .await?;
        let mut state = self.lock_state()?;
        state.cache.insert_attr(inode, updated.clone());
        Ok(ReplyAttr {
            ttl: self.inner.config.metadata_ttl,
            attr: self.to_file_attr(inode, &updated),
        })
    }

    async fn mkdir(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        mode: u32,
        _umask: u32,
    ) -> rfuse3::Result<ReplyEntry> {
        self.require_writable()?;
        let valid_name = validate_os_entry_name(name)?;
        let parent_id = self.remote_id(parent)?;
        let _scope = self.begin_lookup_scope()?;
        let attr = self
            .run_op(
                req.unique,
                self.inner.config.metadata_timeout,
                self.inner.backend.mkdir(&parent_id, valid_name, mode),
            )
            .await?;
        let mut state = self.lock_state()?;
        let ino = state.inodes.upsert(parent, valid_name, attr.id.clone())?;
        state.inodes.inc_lookup(ino);
        state.cache.invalidate_attr(parent);
        state
            .cache
            .insert_positive(parent, valid_name, ino, attr.clone());
        Ok(ReplyEntry {
            ttl: self.inner.config.metadata_ttl,
            attr: self.to_file_attr(ino, &attr),
            generation: 0,
        })
    }

    async fn unlink(&self, req: Request, parent: Inode, name: &OsStr) -> rfuse3::Result<()> {
        self.remove_entry(req.unique, parent, name, false)
            .await
            .map_err(Into::into)
    }

    async fn rmdir(&self, req: Request, parent: Inode, name: &OsStr) -> rfuse3::Result<()> {
        self.remove_entry(req.unique, parent, name, true)
            .await
            .map_err(Into::into)
    }

    async fn rename(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        new_parent: Inode,
        new_name: &OsStr,
    ) -> rfuse3::Result<()> {
        self.do_rename(req.unique, parent, name, new_parent, new_name, 0)
            .await
            .map_err(Into::into)
    }

    async fn rename2(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        new_parent: Inode,
        new_name: &OsStr,
        flags: u32,
    ) -> rfuse3::Result<()> {
        self.do_rename(req.unique, parent, name, new_parent, new_name, flags)
            .await
            .map_err(Into::into)
    }

    fn opendir(
        &self,
        _req: Request,
        inode: Inode,
        _flags: u32,
    ) -> impl Future<Output = rfuse3::Result<ReplyOpen>> + Send {
        let result = self.lock_state().and_then(|mut state| {
            let _ = state.inodes.get(inode)?;
            let fh = state.inodes.insert_dir_handle();
            Ok(ReplyOpen { fh, flags: 0 })
        });
        ready(result.map_err(Into::into))
    }

    async fn readdir(
        &self,
        req: Request,
        parent: Inode,
        fh: u64,
        offset: i64,
    ) -> rfuse3::Result<
        ReplyDirectory<impl Stream<Item = rfuse3::Result<DirectoryEntry>> + Send + '_>,
    > {
        let start = usize::try_from(offset)
            .map_err(|_| VfsError::InvalidInput("negative directory offset".to_owned()))?;
        let items = self.load_dir_slice(req.unique, parent, fh, start).await?;
        let mapped: Vec<rfuse3::Result<DirectoryEntry>> = items
            .into_iter()
            .map(|entry| {
                Ok(DirectoryEntry {
                    inode: entry.ino,
                    kind: entry.attr.kind.to_fuse(),
                    name: OsString::from(entry.name),
                    offset: entry.offset,
                })
            })
            .collect();
        Ok(ReplyDirectory {
            entries: stream::iter(mapped),
        })
    }

    async fn readdirplus(
        &self,
        req: Request,
        parent: Inode,
        fh: u64,
        offset: u64,
        _lock_owner: u64,
    ) -> rfuse3::Result<
        ReplyDirectoryPlus<impl Stream<Item = rfuse3::Result<DirectoryEntryPlus>> + Send + '_>,
    > {
        let start = usize::try_from(offset)
            .map_err(|_| VfsError::InvalidInput("directory offset overflow".to_owned()))?;
        let ttl = self.inner.config.metadata_ttl;
        let items = self.load_dir_slice(req.unique, parent, fh, start).await?;
        let mapped: Vec<DirectoryEntryPlus> = items
            .into_iter()
            .map(|entry| DirectoryEntryPlus {
                inode: entry.ino,
                generation: 0,
                kind: entry.attr.kind.to_fuse(),
                name: OsString::from(entry.name),
                offset: entry.offset,
                attr: self.to_file_attr(entry.ino, &entry.attr),
                entry_ttl: ttl,
                attr_ttl: ttl,
            })
            .collect();
        Ok(ReplyDirectoryPlus {
            entries: ReaddirPlusStream {
                inner: Arc::clone(&self.inner),
                items: mapped.into_iter(),
                pending_ino: None,
            },
        })
    }

    fn releasedir(
        &self,
        _req: Request,
        _inode: Inode,
        fh: u64,
        _flags: u32,
    ) -> impl Future<Output = rfuse3::Result<()>> + Send {
        let result = self
            .lock_state()
            .map(|mut state| state.inodes.remove_dir_handle(fh))
            .map_err(Into::into);
        ready(result)
    }

    async fn open(&self, req: Request, inode: Inode, flags: u32) -> rfuse3::Result<ReplyOpen> {
        let remote_id = self.remote_id(inode)?;
        let access_mode = flags.cast_signed() & libc::O_ACCMODE;
        let fh = if access_mode == libc::O_WRONLY || access_mode == libc::O_RDWR {
            self.require_writable()?;
            let write = self
                .run_op(
                    req.unique,
                    self.inner.config.io_timeout,
                    self.inner.backend.open_write(&remote_id, flags),
                )
                .await?;
            let mut state = self.lock_state()?;
            if flags.cast_signed() & libc::O_TRUNC != 0 {
                state.cache.invalidate_attr(inode);
            }
            state
                .inodes
                .insert_file_handle(inode, access_mode == libc::O_RDWR, None, Some(write))
        } else {
            let read = self
                .run_op(
                    req.unique,
                    self.inner.config.io_timeout,
                    self.inner.backend.open_read(&remote_id),
                )
                .await?;
            self.lock_state()?
                .inodes
                .insert_file_handle(inode, true, Some(read), None)
        };
        Ok(ReplyOpen { fh, flags: 0 })
    }

    async fn create(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        mode: u32,
        flags: u32,
    ) -> rfuse3::Result<ReplyCreated> {
        self.require_writable()?;
        let valid_name = validate_os_entry_name(name)?;
        let parent_id = self.remote_id(parent)?;
        let _scope = self.begin_lookup_scope()?;
        let (attr, write) = self
            .run_op(
                req.unique,
                self.inner.config.metadata_timeout,
                self.inner
                    .backend
                    .create(&parent_id, valid_name, mode, flags),
            )
            .await?;
        let mut state = self.lock_state()?;
        let ino = state.inodes.upsert(parent, valid_name, attr.id.clone())?;
        state.inodes.inc_lookup(ino);
        state.cache.invalidate_attr(parent);
        state
            .cache
            .insert_positive(parent, valid_name, ino, attr.clone());
        let readable = (flags.cast_signed() & libc::O_ACCMODE) != libc::O_WRONLY;
        let fh = state
            .inodes
            .insert_file_handle(ino, readable, None, Some(write));
        Ok(ReplyCreated {
            ttl: self.inner.config.metadata_ttl,
            attr: self.to_file_attr(ino, &attr),
            generation: 0,
            fh,
            flags: 0,
        })
    }

    async fn read(
        &self,
        req: Request,
        _inode: Inode,
        fh: u64,
        offset: u64,
        size: u32,
    ) -> rfuse3::Result<ReplyData> {
        let read = self.ensure_read_handle(req.unique, fh).await?;
        let data = self
            .run_op(
                req.unique,
                self.inner.config.io_timeout,
                self.inner.backend.read(read, offset, size),
            )
            .await?;
        Ok(ReplyData { data })
    }

    async fn write(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        offset: u64,
        data: &[u8],
        _write_flags: u32,
        _flags: u32,
    ) -> rfuse3::Result<ReplyWrite> {
        self.require_writable()?;
        let write = self
            .lock_state()?
            .inodes
            .file_handle(fh)?
            .write
            .ok_or_else(|| VfsError::InvalidInput("file handle is not writable".to_owned()))?;
        let written = self
            .run_op(
                req.unique,
                self.inner.config.io_timeout,
                self.inner
                    .backend
                    .write(write, offset, Bytes::copy_from_slice(data)),
            )
            .await?;
        self.lock_state()?.cache.invalidate_inode(inode);
        Ok(ReplyWrite { written })
    }

    async fn flush(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        _lock_owner: u64,
    ) -> rfuse3::Result<()> {
        let Some(write) = self.lock_state()?.inodes.file_handle(fh)?.write else {
            return Ok(());
        };
        let outcome = self
            .run_op_maybe_timeout(
                req.unique,
                self.inner.config.flush_timeout,
                self.inner.backend.flush(write),
            )
            .await;
        if let Ok(mut state) = self.lock_state() {
            state.cache.invalidate_inode(inode);
        }
        outcome.map_err(Into::into)
    }

    async fn fsync(
        &self,
        req: Request,
        inode: Inode,
        fh: u64,
        datasync: bool,
    ) -> rfuse3::Result<()> {
        let Some(write) = self.lock_state()?.inodes.file_handle(fh)?.write else {
            return Ok(());
        };
        let outcome = self
            .run_op_maybe_timeout(
                req.unique,
                self.inner.config.flush_timeout,
                self.inner.backend.fsync(write, datasync),
            )
            .await;
        if let Ok(mut state) = self.lock_state() {
            state.cache.invalidate_inode(inode);
        }
        outcome.map_err(Into::into)
    }

    async fn release(
        &self,
        req: Request,
        _inode: Inode,
        fh: u64,
        _flags: u32,
        _lock_owner: u64,
        _flush: bool,
    ) -> rfuse3::Result<()> {
        let Some(handles) = self.lock_state()?.inodes.remove_file_handle(fh) else {
            return Ok(());
        };
        let mut first_err = None;
        if let Some(write) = handles.write
            && let Err(err) = self
                .run_op(
                    req.unique,
                    self.inner.config.io_timeout,
                    self.inner.backend.release(OpenHandle::Write(write)),
                )
                .await
        {
            first_err = Some(err);
        }
        if let Some(read) = handles.read
            && let Err(err) = self
                .run_op(
                    req.unique,
                    self.inner.config.io_timeout,
                    self.inner.backend.release(OpenHandle::Read(read)),
                )
                .await
            && first_err.is_none()
        {
            first_err = Some(err);
        }
        if let Ok(mut state) = self.lock_state()
            && let Some(remote_id) = state.inodes.evict_if_unreferenced(handles.inode)
        {
            state.cache.invalidate_inode(handles.inode);
            self.retire_remote_locked(&mut state, remote_id);
        }
        first_err.map_or(Ok(()), |err| Err(err.into()))
    }

    async fn copy_file_range(
        &self,
        req: Request,
        _inode_in: Inode,
        fh_in: u64,
        off_in: u64,
        inode_out: Inode,
        fh_out: u64,
        off_out: u64,
        length: u64,
        _flags: u64,
    ) -> rfuse3::Result<ReplyCopyFileRange> {
        self.require_writable()?;
        if !self.inner.backend.capabilities().can_copy_range {
            return Err(VfsError::Unsupported.into());
        }
        let src = self.ensure_read_handle(req.unique, fh_in).await?;
        let dst = self
            .lock_state()?
            .inodes
            .file_handle(fh_out)?
            .write
            .ok_or_else(|| {
                VfsError::InvalidInput("destination handle is not writable".to_owned())
            })?;
        let copied = self
            .run_op(
                req.unique,
                self.inner.config.io_timeout,
                self.inner
                    .backend
                    .copy_file_range(src, off_in, dst, off_out, length),
            )
            .await?;
        self.lock_state()?.cache.invalidate_inode(inode_out);
        Ok(ReplyCopyFileRange { copied })
    }

    fn interrupt(
        &self,
        _req: Request,
        unique: u64,
    ) -> impl Future<Output = rfuse3::Result<()>> + Send {
        let result = if self.cancel_request(unique) {
            Ok(())
        } else {
            Err(libc::EAGAIN.into())
        };
        ready(result)
    }
}
