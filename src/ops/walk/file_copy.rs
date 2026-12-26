use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::BorrowedFd;
use std::path::Path;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};

use crate::ops::question::Verb;
use crate::ops::sync_pace;
use crate::tr;

use super::fs_ops::{
    close_checked, commit_temp_at, copy_symlink_at, copy_xattrs, timestamps_of, unique_temp_name,
};
use super::pacing::DeferredMove;
use super::transfer::{Anchored, Attempt, TransferContext, Transferred};
use super::{COPY_CHUNK, Fail, Res, Run, describe};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplaceTarget {
    Fresh,
    OverFile,
    OverDir,
}

impl ReplaceTarget {
    const fn from_taken(taken: bool, taken_is_dir: bool) -> Self {
        if !taken {
            Self::Fresh
        } else if taken_is_dir {
            Self::OverDir
        } else {
            Self::OverFile
        }
    }
}

fn apply_copied_metadata(input: &File, out: &File, input_stat: &Stat) -> io::Result<()> {
    // Copy user xattrs while the output fd is still writable (0o600), before
    // applying a possibly read-only source mode.
    copy_xattrs(input, out);
    match rustix::fs::fchmod(out, Mode::from_raw_mode(input_stat.st_mode & 0o7777)) {
        Ok(())
        | Err(
            rustix::io::Errno::PERM
            | rustix::io::Errno::OPNOTSUPP
            | rustix::io::Errno::NOSYS
            | rustix::io::Errno::INVAL,
        ) => {}
        Err(err) => return Err(err.into()),
    }
    let _ = rustix::fs::futimens(out, &timestamps_of(input_stat));
    Ok(())
}

impl Run {
    pub(super) fn transfer_non_dir_at(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        file_type: FileType,
        ctx: &TransferContext<'_>,
    ) -> Res<Attempt> {
        let verb = if ctx.is_move {
            Verb::Moving
        } else {
            Verb::Copying
        };
        let dest_dir_path = dest.path.parent().unwrap_or(dest.path);
        let paced = self.is_paced_dir(dest.parent, dest_dir_path);
        let replace = ReplaceTarget::from_taken(ctx.taken, ctx.taken_is_dir);
        let copied = if file_type == FileType::Symlink {
            copy_symlink_at(src.parent, src.name, dest.parent, dest.name, replace).map(|()| 0u64)
        } else if file_type == FileType::RegularFile {
            self.copy_file_at(
                src.parent,
                src.name,
                dest.parent,
                dest.name,
                ctx.stat,
                replace,
                ctx.before.1,
                paced,
                ctx.is_move,
            )
        } else {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                tr!("only-files-folders-and-links-can"),
            ))
        };
        match copied {
            Ok(copied_bytes) => self.finish_non_dir_copy(
                src,
                dest,
                file_type,
                ctx,
                verb,
                dest_dir_path,
                paced,
                copied_bytes,
            ),
            Err(_) if self.is_cancelled() => Err(Fail::Cancelled),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(Attempt::Retry {
                reset_overwrite: true,
            }),
            Err(e) => {
                self.credit(ctx.before.1);
                self.ask_or_settle(verb, src.path, &e, ctx.before, ctx.weight)
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "completes a copied or moved entry using anchored descriptors and pacing flags"
    )]
    fn finish_non_dir_copy(
        &mut self,
        src: &Anchored<'_>,
        dest: &Anchored<'_>,
        file_type: FileType,
        ctx: &TransferContext<'_>,
        verb: Verb,
        dest_dir_path: &Path,
        paced: bool,
        copied_bytes: u64,
    ) -> Res<Attempt> {
        let small_paced = paced
            && file_type == FileType::RegularFile
            && copied_bytes < sync_pace::MOVE_DIRECT_SYNC_MIN;
        if small_paced {
            self.files_done = ctx.before.0 + ctx.weight.0;
            self.pacing.dirty_small_bytes =
                self.pacing.dirty_small_bytes.saturating_add(ctx.weight.1);
            self.pacing.dirty_small_files += 1;
            if ctx.is_move {
                self.pacing.deferred_moves.push(DeferredMove {
                    src_path: src.path.to_path_buf(),
                    dest_path: dest.path.to_path_buf(),
                    dest_dir: dest_dir_path.to_path_buf(),
                });
                return Ok(Attempt::Done(Some(Transferred {
                    path: dest.path.to_path_buf(),
                    replaced: ctx.taken,
                    merged_moves: None,
                    deferred_move: true,
                })));
            }
            if self.pacing.should_checkpoint_small() {
                self.checkpoint_small_copies(dest.parent)
                    .map_err(|e| Fail::Failed(describe(&e)))?;
            } else {
                self.report(false);
            }
        } else {
            self.settle(ctx.before, ctx.weight);
            if ctx.is_move && !self.remove_at_or_ask(verb, src.parent, src.name, src.path)? {
                return Ok(Attempt::Done(None));
            }
        }
        Ok(Attempt::Done(Some(Transferred {
            path: dest.path.to_path_buf(),
            replaced: ctx.taken,
            merged_moves: None,
            deferred_move: false,
        })))
    }

    /// Copies the regular file `src_name` in `src_parent` to `dest_name` in `dest_parent`
    /// using `NOFOLLOW` descriptors. Replacements are staged beside the destination and
    /// swapped in once complete so a failure leaves the existing destination intact.
    #[expect(
        clippy::too_many_arguments,
        reason = "anchored source and destination descriptors plus progress and pacing flags"
    )]
    pub(super) fn copy_file_at(
        &mut self,
        src_parent: BorrowedFd<'_>,
        src_name: &OsStr,
        dest_parent: BorrowedFd<'_>,
        dest_name: &OsStr,
        stat: &Stat,
        replace: ReplaceTarget,
        bytes_before: u64,
        paced: bool,
        is_move: bool,
    ) -> io::Result<u64> {
        let input_fd = rustix::fs::openat(
            src_parent,
            src_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let input_stat = rustix::fs::fstat(&input_fd)?;
        if FileType::from_raw_mode(input_stat.st_mode) != FileType::RegularFile {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                tr!("only-files-folders-and-links-can"),
            ));
        }
        let mut input = File::from(input_fd);
        let (target_name, out_fd) = if replace == ReplaceTarget::Fresh {
            let fd = rustix::fs::openat(
                dest_parent,
                dest_name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )?;
            (dest_name.to_owned(), fd)
        } else {
            let mut opened = None;
            for _ in 0..64 {
                let candidate = unique_temp_name(".spiral-copy");
                match rustix::fs::openat(
                    dest_parent,
                    &candidate,
                    OFlags::WRONLY
                        | OFlags::CREATE
                        | OFlags::EXCL
                        | OFlags::NOFOLLOW
                        | OFlags::CLOEXEC,
                    Mode::from_raw_mode(0o600),
                ) {
                    Ok(fd) => {
                        opened = Some((candidate, fd));
                        break;
                    }
                    Err(rustix::io::Errno::EXIST) => {}
                    Err(err) => return Err(err.into()),
                }
            }
            opened.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "could not allocate temporary name",
                )
            })?
        };
        let mut out = File::from(out_fd);
        let written = (|| {
            let copied = self.copy_contents(&mut input, &mut out, bytes_before, paced)?;
            apply_copied_metadata(&input, &out, &input_stat)?;
            let _ = stat;
            if paced && is_move && copied >= sync_pace::MOVE_DIRECT_SYNC_MIN {
                rustix::fs::fdatasync(&out).map_err(io::Error::from)?;
                #[cfg(test)]
                {
                    self.pacing.direct_syncs += 1;
                }
            }
            close_checked(out)?;
            if replace != ReplaceTarget::Fresh {
                commit_temp_at(dest_parent, &target_name, dest_name, replace)?;
            }
            Ok(copied)
        })();
        if written.is_err() {
            let _ = rustix::fs::unlinkat(dest_parent, &target_name, AtFlags::empty());
        }
        written
    }

    /// Copies what `input` holds into `out`, in the kernel where it can (a clone on a
    /// filesystem that shares blocks, or a copy on the server for a network share), else
    /// through a buffer here.
    pub(super) fn copy_contents(
        &mut self,
        input: &mut File,
        out: &mut File,
        bytes_before: u64,
        paced: bool,
    ) -> io::Result<u64> {
        let mut done = 0u64;
        let mut synced = 0u64;
        let mut in_kernel = true;
        let chunk_size = if paced {
            sync_pace::REMOVABLE_CHUNK
        } else {
            COPY_CHUNK
        };
        loop {
            if self.check_pause_or_cancel().is_err() {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let moved = self.copy_chunk(input, out, &mut in_kernel, done, chunk_size)?;
            if moved == 0 {
                self.finish_paced_tail(out, done, synced, bytes_before, paced)?;
                return Ok(done);
            }
            let chunk_start = done;
            done += moved as u64;
            if paced {
                self.pace_chunk(out, chunk_start, done, &mut synced, bytes_before)?;
            } else {
                self.credit(bytes_before + done);
                self.report(false);
            }
            #[cfg(test)]
            if let Some(hook) = self.on_chunk.as_mut() {
                hook(done);
            }
        }
    }

    fn copy_chunk(
        &mut self,
        input: &mut File,
        out: &mut File,
        in_kernel: &mut bool,
        done: u64,
        chunk_size: usize,
    ) -> io::Result<usize> {
        loop {
            if *in_kernel {
                match rustix::fs::copy_file_range(&*input, None, &*out, None, chunk_size) {
                    Ok(0) if done == 0 => {
                        // Some pseudo-filesystems report 0 bytes from copy_file_range even
                        // when read() yields data; probe once through the buffer path.
                        *in_kernel = false;
                        continue;
                    }
                    Ok(moved) => return Ok(moved),
                    Err(rustix::io::Errno::INTR) => continue,
                    // Nothing has been copied yet where these come: the filesystems
                    // cannot do it between them, and the buffer takes over.
                    Err(
                        rustix::io::Errno::XDEV
                        | rustix::io::Errno::NOSYS
                        | rustix::io::Errno::INVAL
                        | rustix::io::Errno::OPNOTSUPP
                        | rustix::io::Errno::PERM,
                    ) if done == 0 => {
                        *in_kernel = false;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            if self.copy_buf.is_empty() {
                self.copy_buf.resize(1024 * 1024, 0);
            }
            let read = input.read(&mut self.copy_buf)?;
            out.write_all(&self.copy_buf[..read])?;
            return Ok(read);
        }
    }
}
