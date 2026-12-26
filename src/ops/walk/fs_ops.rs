use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{AtFlags, Mode, OFlags, Stat, Timespec, Timestamps};

use crate::ops::job::name;
use crate::tr;

use super::file_copy::ReplaceTarget;

/// The folder `path` is in, open, and `path`'s name there: where a walk that follows no
/// link starts. The folder itself is where the user pointed, through a link or not.
pub(super) fn opened_parent(path: &Path) -> io::Result<(OwnedFd, OsString)> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no name to open"))?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let dir = rustix::fs::open(
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    Ok((dir, name.to_owned()))
}

/// The folder `name` in the folder `parent` is open on, open to be listed, when it is a
/// folder: a link in its place is not followed.
pub(super) fn opened_folder(parent: BorrowedFd<'_>, name: &OsStr) -> Option<OwnedFd> {
    rustix::fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .ok()
}

pub(super) fn valid_entry_name(name: &str) -> io::Result<()> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid file name",
        ));
    }
    Ok(())
}

pub(super) fn same_dir(a: Option<&Path>, b: &Path) -> bool {
    let Some(a) = a else {
        return false;
    };
    if a == b {
        return true;
    }
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
        _ => false,
    }
}

pub(super) fn into_itself(src: &Path, dest_dir: &Path) -> bool {
    if dest_dir.starts_with(src) {
        return true;
    }
    if fs::symlink_metadata(src).is_ok_and(|meta| meta.is_dir())
        && let (Ok(canon_src), Ok(canon_dest)) = (fs::canonicalize(src), fs::canonicalize(dest_dir))
    {
        return canon_dest.starts_with(&canon_src);
    }
    false
}

/// The names in the folder `dir` is open on.
pub(super) fn names_in(dir: &OwnedFd) -> Vec<OsString> {
    read_dir_names(dir).unwrap_or_default()
}

pub(super) fn read_dir_names(dir: &OwnedFd) -> io::Result<Vec<OsString>> {
    let listing = rustix::fs::Dir::read_from(dir).map_err(io::Error::from)?;
    let mut out = Vec::new();
    for entry in listing {
        let entry = entry.map_err(io::Error::from)?;
        let name = OsStr::from_bytes(entry.file_name().to_bytes()).to_owned();
        if name != "." && name != ".." {
            out.push(name);
        }
    }
    Ok(out)
}

/// Removes `name` in the folder `parent` is open on: a file, a link, or an empty folder.
pub(super) fn remove_at(parent: BorrowedFd<'_>, name: &OsStr) -> io::Result<()> {
    match rustix::fs::unlinkat(parent, name, AtFlags::empty()) {
        // Some file systems say a folder is not theirs to unlink, as POSIX allows.
        Err(rustix::io::Errno::ISDIR | rustix::io::Errno::PERM)
            if rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|stat| {
                rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::Directory
            }) =>
        {
            rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR)
        }
        removed => removed,
    }
    .map_err(io::Error::from)
}

/// Sets the mode of what `node`, opened as a path alone, is. A descriptor opened so has
/// no `fchmod`; its entry under /proc names the file it is and nothing else.
pub(super) fn chmod_opened(node: &OwnedFd, mode: u32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    rustix::fs::chmod(
        format!("/proc/self/fd/{}", node.as_raw_fd()),
        rustix::fs::Mode::from_raw_mode(mode),
    )
    .map_err(io::Error::from)
}

/// Renames `from` to `to` where nothing is at `to`; one that is there is an error, never
/// replaced. A filesystem that cannot say so in the rename itself is asked first.
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    rename_noreplace_at(
        rustix::fs::CWD,
        from.as_os_str(),
        rustix::fs::CWD,
        to.as_os_str(),
    )
}

pub(super) fn rename_noreplace_at(
    from_dir: BorrowedFd<'_>,
    from_name: &OsStr,
    to_dir: BorrowedFd<'_>,
    to_name: &OsStr,
) -> io::Result<()> {
    use rustix::fs::{RenameFlags, renameat, renameat_with};
    match renameat_with(from_dir, from_name, to_dir, to_name, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::OPNOTSUPP) => {
            if rustix::fs::statat(to_dir, to_name, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
                Err(io::Error::from(io::ErrorKind::AlreadyExists))
            } else {
                renameat(from_dir, from_name, to_dir, to_name).map_err(io::Error::from)
            }
        }
        Err(e) => Err(e.into()),
    }
}

/// Whether every pair would move by a rename: each source on the same filesystem as the
/// folder it goes to. Where that cannot be told, it is a transfer that has to be counted.
pub(super) fn renames_only(pairs: &[(PathBuf, PathBuf)]) -> bool {
    let device = |path: &Path| fs::symlink_metadata(path).ok().map(|meta| meta.dev());
    pairs
        .iter()
        .all(|(src, dest_dir)| device(src).is_some() && device(src) == device(dest_dir))
}

pub(super) fn unique_temp_name(prefix: &str) -> OsString {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    OsString::from(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ))
}

pub(super) fn park_entry_at(parent: BorrowedFd<'_>, name: &OsStr) -> io::Result<OsString> {
    for _ in 0..64 {
        let parked = unique_temp_name(".spiral-replace");
        match rename_noreplace_at(parent, name, parent, &parked) {
            Ok(()) => return Ok(parked),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate temporary name",
    ))
}

pub(super) fn restore_parked_at(parent: BorrowedFd<'_>, parked: &OsStr, dest_name: &OsStr) {
    if let Err(err) = rename_noreplace_at(parent, parked, parent, dest_name) {
        tracing::warn!(
            "cannot restore replaced entry {:?} to {:?}: {err}",
            parked,
            dest_name
        );
    }
}

fn ensure_dir_writable_at(parent: BorrowedFd<'_>, name: &OsStr) -> Option<OwnedFd> {
    let dir = opened_folder(parent, name).or_else(|| {
        let node = rustix::fs::openat(
            parent,
            name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?;
        let stat = rustix::fs::fstat(&node).ok()?;
        let _ = chmod_opened(&node, (stat.st_mode & 0o7777) | 0o700);
        opened_folder(parent, name)
    })?;
    if let Ok(stat) = rustix::fs::fstat(&dir)
        && (stat.st_mode & 0o700) != 0o700
    {
        let _ = rustix::fs::fchmod(&dir, Mode::from_raw_mode((stat.st_mode & 0o7777) | 0o700));
    }
    Some(dir)
}

fn remove_tree_writable_at(parent: BorrowedFd<'_>, name: &OsStr) -> io::Result<()> {
    if let Some(dir) = ensure_dir_writable_at(parent, name) {
        for child in names_in(&dir) {
            let _ = remove_tree_writable_at(dir.as_fd(), &child);
        }
    }
    remove_at(parent, name)
}

pub(crate) fn remove_tree_writable(path: &Path) -> io::Result<()> {
    let (parent, name) = opened_parent(path)?;
    remove_tree_writable_at(parent.as_fd(), &name)
}

pub(super) fn remove_tree_best_effort_at(parent: BorrowedFd<'_>, name: &OsStr) {
    let _ = remove_tree_writable_at(parent, name);
}

pub(super) fn commit_temp_at(
    dest_parent: BorrowedFd<'_>,
    temp: &OsStr,
    dest_name: &OsStr,
    replace: ReplaceTarget,
) -> io::Result<()> {
    match replace {
        ReplaceTarget::Fresh => Ok(()),
        ReplaceTarget::OverFile => {
            rustix::fs::renameat(dest_parent, temp, dest_parent, dest_name).map_err(io::Error::from)
        }
        ReplaceTarget::OverDir => {
            let parked = match park_entry_at(dest_parent, dest_name) {
                Ok(p) => Some(p),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            match rename_noreplace_at(dest_parent, temp, dest_parent, dest_name) {
                Ok(()) => {
                    if let Some(p) = parked {
                        remove_tree_best_effort_at(dest_parent, &p);
                    }
                    Ok(())
                }
                Err(e) => {
                    if let Some(p) = parked {
                        restore_parked_at(dest_parent, &p, dest_name);
                    }
                    Err(e)
                }
            }
        }
    }
}

/// Copies the symlink `src_name` in `src_parent` to `dest_name` in `dest_parent`
/// without following links at either end.
pub(super) fn copy_symlink_at(
    src_parent: BorrowedFd<'_>,
    src_name: &OsStr,
    dest_parent: BorrowedFd<'_>,
    dest_name: &OsStr,
    replace: ReplaceTarget,
) -> io::Result<()> {
    let target = rustix::fs::readlinkat(src_parent, src_name, Vec::new())?;
    let target = OsStr::from_bytes(target.as_bytes());
    if replace == ReplaceTarget::Fresh {
        rustix::fs::symlinkat(target, dest_parent, dest_name).map_err(io::Error::from)
    } else {
        let mut temp = None;
        for _ in 0..64 {
            let candidate = unique_temp_name(".spiral-link");
            match rustix::fs::symlinkat(target, dest_parent, &candidate) {
                Ok(()) => {
                    temp = Some(candidate);
                    break;
                }
                Err(rustix::io::Errno::EXIST) => {}
                Err(err) => return Err(err.into()),
            }
        }
        let temp = temp.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                "could not allocate temporary name",
            )
        })?;
        if let Err(err) = commit_temp_at(dest_parent, &temp, dest_name, replace) {
            let _ = rustix::fs::unlinkat(dest_parent, &temp, AtFlags::empty());
            return Err(err);
        }
        Ok(())
    }
}

pub(super) fn timestamps_of(stat: &Stat) -> Timestamps {
    Timestamps {
        last_access: Timespec {
            tv_sec: stat.st_atime,
            tv_nsec: i64::try_from(stat.st_atime_nsec).unwrap_or(0),
        },
        last_modification: Timespec {
            tv_sec: stat.st_mtime,
            tv_nsec: i64::try_from(stat.st_mtime_nsec).unwrap_or(0),
        },
    }
}

/// Applies the mode and timestamps of `stat` directly to an open directory descriptor.
pub(super) fn keep_metadata_fd(stat: &Stat, dir: BorrowedFd<'_>) {
    let _ = rustix::fs::fchmod(dir, Mode::from_raw_mode(stat.st_mode & 0o7777));
    let _ = rustix::fs::futimens(dir, &timestamps_of(stat));
}

/// The user's extended attributes of `from` given to `to`: tags, and where a download
/// came from. Those of the system's namespaces are not the user's to copy.
pub(super) fn copy_xattrs(from: &File, to: &File) {
    let Some(names) = list_xattr_names(from) else {
        return;
    };
    let mut value = vec![0u8; 4096];
    for attr in names.split(|b| *b == 0).filter(|n| n.starts_with(b"user.")) {
        let Ok(attr) =
            std::ffi::CStr::from_bytes_with_nul(&[attr, b"\0"].concat()).map(ToOwned::to_owned)
        else {
            continue;
        };
        if let Some(read) = get_xattr_value(from, &attr, &mut value) {
            let _ =
                rustix::fs::fsetxattr(to, &attr, &value[..read], rustix::fs::XattrFlags::empty());
        }
    }
}

fn list_xattr_names(from: &File) -> Option<Vec<u8>> {
    let mut names = vec![0u8; 4096];
    match rustix::fs::flistxattr(from, &mut names) {
        Ok(len) => {
            names.truncate(len);
            Some(names)
        }
        Err(rustix::io::Errno::RANGE) => {
            let needed = rustix::fs::flistxattr(from, &mut [0u8; 0][..]).ok()?;
            let mut grown = vec![0u8; needed];
            let len = rustix::fs::flistxattr(from, &mut grown).ok()?;
            grown.truncate(len);
            Some(grown)
        }
        Err(_) => None,
    }
}

fn get_xattr_value(from: &File, attr: &std::ffi::CStr, buf: &mut Vec<u8>) -> Option<usize> {
    match rustix::fs::fgetxattr(from, attr, buf.as_mut_slice()) {
        Ok(read) => Some(read),
        Err(rustix::io::Errno::RANGE) => {
            let needed = rustix::fs::fgetxattr(from, attr, &mut [0u8; 0][..]).ok()?;
            buf.resize(needed, 0);
            rustix::fs::fgetxattr(from, attr, buf.as_mut_slice()).ok()
        }
        Err(_) => None,
    }
}

/// Closes an owned file descriptor and surfaces any `close(2)` error (such as
/// FUSE `flush` failures on remote mounts) that `File::drop` would discard.
#[expect(
    unsafe_code,
    reason = "explicit close(2) surfaces flush errors that File::drop discards"
)]
pub(super) fn close_checked(file: File) -> io::Result<()> {
    use std::os::fd::IntoRawFd;
    // SAFETY: `into_raw_fd` transfers exclusive ownership of the open descriptor
    // to `close_raw_checked`, which closes it once.
    unsafe { close_raw_checked(file.into_raw_fd()) }
}

/// Closes `fd` once and returns any OS error without retrying on `EINTR`.
///
/// # Safety
/// `fd` must either be an invalid descriptor or an exclusively owned open
/// descriptor that will not be used again after this call.
#[expect(
    unsafe_code,
    reason = "close(2) is only reached through libc to preserve flush errors"
)]
pub(super) unsafe fn close_raw_checked(fd: std::os::fd::RawFd) -> io::Result<()> {
    // SAFETY: caller upholds exclusive ownership of `fd`. On Linux `close(2)`
    // releases the descriptor even on `EINTR`, so retrying risks closing a reused fd.
    let rc = unsafe { libc::close(fd) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// An empty file at `file`, or one with what `template` holds. Templates are documents
/// to start from, so what the copy leaves is a file of its own: none of the source's times
/// or permissions follow it.
pub(super) fn create_file(file: &Path, template: Option<&Path>) -> io::Result<()> {
    let mut out = File::create_new(file)?;
    let written = (|| {
        if let Some(template) = template {
            let fd = rustix::fs::open(
                template,
                OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            let stat = rustix::fs::fstat(&fd)?;
            if rustix::fs::FileType::from_raw_mode(stat.st_mode)
                != rustix::fs::FileType::RegularFile
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "template must be a regular file",
                ));
            }
            let mut input = File::from(fd);
            io::copy(&mut input, &mut out)?;
        }
        close_checked(out)
    })();
    if written.is_err() {
        let _ = fs::remove_file(file);
    }
    written
}

/// Removes the trash's note of where `item`, now out of the trash, came from.
pub(super) fn forget_trash_info(item: &Path) {
    let (Some(files), Some(item_name)) = (item.parent(), item.file_name()) else {
        return;
    };
    if files.file_name().is_none_or(|n| n != "files") {
        return;
    }
    if let Some(trash) = files.parent().filter(|trash| is_trash(trash)) {
        let mut info = item_name.to_os_string();
        info.push(".trashinfo");
        let _ = fs::remove_file(trash.join("info").join(info));
    }
}

/// Whether `dir` is a trash as the trash specification names them: the home trash, a
/// volume's `.Trash-UID`, or the user's folder in a volume's shared `.Trash`.
fn is_trash(dir: &Path) -> bool {
    let uid = rustix::process::getuid().as_raw().to_string();
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name == "Trash"
        || name.strip_prefix(".Trash-") == Some(uid.as_str())
        || (name == uid
            && dir
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|n| n == ".Trash"))
}

/// Whether anything, a dangling link included, is at `path`.
fn taken(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// The first of `candidates` for the numbers 1, 2, … that nothing in `dir` has.
fn first_free(dir: &Path, candidate: impl Fn(u32) -> String) -> String {
    for n in 1u32.. {
        let name = candidate(n);
        if !taken(&dir.join(&name)) {
            return name;
        }
    }
    candidate(1)
}

/// Name for a link to `file` in `dir`: the file's own name elsewhere, “Link to x”
/// beside it, then numbered until one is free.
pub(super) fn unique_link_name(dir: &Path, file: &Path) -> String {
    let base = name(file);
    let beside = file.parent() == Some(dir);
    if !beside && !taken(&dir.join(&base)) {
        return base;
    }
    // Translators: name of a symbolic link, as in “Link to report.pdf”.
    let link_to = tr!("link-to-name", name = &base);
    first_free(dir, |n| {
        if n == 1 {
            link_to.clone()
        } else {
            format!("{link_to} ({n})")
        }
    })
}

/// “Pasted Image.png”, then numbered, the first one free in `dir`.
pub(super) fn unique_image_name(dir: &Path, extension: &str) -> String {
    // Translators: file name given to an image pasted from the clipboard.
    let base = tr!("pasted-image");
    first_free(dir, |n| {
        if n == 1 {
            format!("{base}.{extension}")
        } else {
            format!("{base} ({n}).{extension}")
        }
    })
}

/// The extension a file of the picture type `mime` is named with, as
/// `jpg` for `image/jpeg`.
pub fn image_extension(mime: &str) -> String {
    let subtype = mime.split_once('/').map_or(mime, |(_, subtype)| subtype);
    let subtype = subtype.strip_prefix("x-").unwrap_or(subtype);
    match subtype {
        "jpeg" | "pjpeg" => "jpg".to_owned(),
        "svg+xml" => "svg".to_owned(),
        "tiff" => "tif".to_owned(),
        "icon" | "vnd.microsoft.icon" => "ico".to_owned(),
        other => other.to_owned(),
    }
}

/// “x.txt” -> “x (copy).txt”, “x (copy 2).txt”, …, the first one free in `dir`.
pub(super) fn unique_copy_name(dir: &Path, original: &str) -> String {
    let (stem, ext) = match original.rfind('.').filter(|&i| i > 0) {
        Some(i) => (&original[..i], &original[i..]),
        None => (original, ""),
    };
    // Translators: goes into duplicate names, as in “report (copy).pdf”.
    let copy = tr!("copy");
    first_free(dir, |n| {
        if n == 1 {
            format!("{stem} ({copy}){ext}")
        } else {
            format!("{stem} ({copy} {n}){ext}")
        }
    })
}
