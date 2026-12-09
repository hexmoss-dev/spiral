use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::Path;

use rustix::fs::fstatvfs;
use spiral_vfs_common::ensure_private_dir;

use crate::error::{VfsError, VfsResult};

pub const DEFAULT_MAX_SPOOL_BYTES: u64 = 1 << 30;
pub const DEFAULT_MIN_FREE_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpoolConfig {
    pub max_bytes: u64,
    pub min_free_bytes: u64,
}

impl Default for SpoolConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_SPOOL_BYTES,
            min_free_bytes: DEFAULT_MIN_FREE_BYTES,
        }
    }
}

/// Unlinked temporary file backed by a mode `0700` spool directory for staging whole-object writes.
pub struct SpoolFile {
    file: File,
    len: u64,
    config: SpoolConfig,
}

impl SpoolFile {
    pub fn open(spool_dir: &Path, config: SpoolConfig) -> VfsResult<Self> {
        ensure_private_dir(spool_dir).map_err(|err| VfsError::from_io(&err))?;
        let file = tempfile::tempfile_in(spool_dir).map_err(|err| VfsError::from_io(&err))?;
        Ok(Self {
            file,
            len: 0,
            config,
        })
    }

    pub fn write_at(&mut self, offset: u64, data: &[u8]) -> VfsResult<usize> {
        let len_u64 = u64::try_from(data.len()).map_err(|_| VfsError::NoSpace)?;
        let end = offset.checked_add(len_u64).ok_or(VfsError::NoSpace)?;
        if end > self.len {
            self.check_growth(end)?;
        }
        self.file
            .write_all_at(data, offset)
            .map_err(|err| VfsError::from_io(&err))?;
        self.len = self.len.max(end);
        Ok(data.len())
    }

    pub fn read_at(&self, offset: u64, size: usize) -> VfsResult<Vec<u8>> {
        if offset >= self.len || size == 0 {
            return Ok(Vec::new());
        }
        let available = self.len - offset;
        let target = usize::try_from(available).map_or(size, |rem| rem.min(size));
        let mut buf = vec![0_u8; target];
        let mut filled = 0;
        while filled < target {
            let pos = offset + filled as u64;
            let count = self
                .file
                .read_at(&mut buf[filled..], pos)
                .map_err(|err| VfsError::from_io(&err))?;
            if count == 0 {
                break;
            }
            filled += count;
        }
        buf.truncate(filled);
        Ok(buf)
    }

    pub fn truncate(&mut self, target_len: u64) -> VfsResult<()> {
        if target_len > self.len {
            self.check_growth(target_len)?;
        }
        self.file
            .set_len(target_len)
            .map_err(|err| VfsError::from_io(&err))?;
        self.len = target_len;
        Ok(())
    }

    pub const fn len(&self) -> u64 {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn reader(&self) -> VfsResult<File> {
        let mut cloned = self
            .file
            .try_clone()
            .map_err(|err| VfsError::from_io(&err))?;
        cloned
            .seek(SeekFrom::Start(0))
            .map_err(|err| VfsError::from_io(&err))?;
        Ok(cloned)
    }

    fn check_growth(&self, target_len: u64) -> VfsResult<()> {
        if target_len > self.config.max_bytes {
            return Err(VfsError::NoSpace);
        }
        let stat = fstatvfs(&self.file).map_err(|errno| VfsError::from_io(&errno.into()))?;
        let unit = if stat.f_frsize > 0 {
            stat.f_frsize
        } else {
            stat.f_bsize
        };
        let free_bytes = stat.f_bavail.saturating_mul(unit);
        let growth = target_len - self.len;
        if free_bytes < growth.saturating_add(self.config.min_free_bytes) {
            return Err(VfsError::NoSpace);
        }
        Ok(())
    }
}
