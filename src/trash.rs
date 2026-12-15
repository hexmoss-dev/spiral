//! Freedesktop Trash listing, trashing, restoring and emptying on top of `meridian_files::trash`.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use jiff::{Timestamp, ZonedDateTime, civil, tz::TimeZone};
use meridian_files::trash as mtrash;
use percent_encoding::percent_decode_str;

use crate::file_utils::{self, FileEntry};

pub fn folders() -> Vec<PathBuf> {
    mtrash::folders(&mtrash::drive_tops())
}

pub fn is_full() -> bool {
    mtrash::full(&folders())
}

pub fn put(path: &Path) -> Result<PathBuf, mtrash::Error> {
    let trashed = put_file(path)?;
    crate::starred::trashed(path);
    Ok(trashed)
}

/// Moves `path` to the trash without updating UI-thread indexes; handles
/// Linux bind mounts where `st_dev` matches home or a parent mount so the
/// first rename fails with `EXDEV`.
pub(crate) fn put_file(path: &Path) -> Result<PathBuf, mtrash::Error> {
    if crate::disks::is_managed_path(path) {
        return Err(mtrash::Error::SystemDrive(path.to_path_buf()));
    }
    match mtrash::put(path) {
        Ok(trashed) => Ok(trashed),
        Err(mtrash::Error::Io { source, .. }) if source.kind() == io::ErrorKind::CrossesDevices => {
            put_on_bind_mount(path)
        }
        Err(err) => Err(err),
    }
}

fn put_on_bind_mount(path: &Path) -> Result<PathBuf, mtrash::Error> {
    let failed = |source| mtrash::Error::Io {
        path: path.to_owned(),
        source,
    };
    let abs = absolute_keeping_name(path).map_err(failed)?;
    let tops = mtrash::drive_tops();
    let Some(top) = deepest_mount(&abs, &tops) else {
        return Err(mtrash::Error::SystemDrive(abs));
    };
    let uid = rustix::process::getuid().as_raw();
    put_on_top(&abs, top, uid).map_err(failed)
}

fn absolute_keeping_name(path: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    Ok(parent.canonicalize()?.join(name))
}

fn deepest_mount<'a>(path: &Path, tops: &'a [PathBuf]) -> Option<&'a Path> {
    tops.iter()
        .filter(|top| path.starts_with(top) && path != top.as_path())
        .max_by_key(|top| top.as_os_str().len())
        .map(PathBuf::as_path)
}

fn put_on_top(abs: &Path, top: &Path, uid: u32) -> io::Result<PathBuf> {
    let trash = mount_trash_dir(top, uid)?;
    for part in ["files", "info"] {
        let dir = trash.join(part);
        make_private_dir(&dir)?;
        if !owned_dir(&dir, uid) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not owned by uid {uid}", dir.display()),
            ));
        }
    }
    let rel = abs.strip_prefix(top).unwrap_or(abs);
    let info = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        escape_trash_path(rel),
        ZonedDateTime::now().strftime("%Y-%m-%dT%H:%M:%S")
    );
    move_into_trash_dir(&trash, abs, &info)
}

fn mount_trash_dir(top: &Path, uid: u32) -> io::Result<PathBuf> {
    let shared = top.join(".Trash");
    if shared
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_dir() && meta.permissions().mode() & 0o1000 != 0)
    {
        let own = shared.join(uid.to_string());
        if make_private_dir(&own).is_ok() && owned_dir(&own, uid) {
            return Ok(own);
        }
    }
    let own = top.join(format!(".Trash-{uid}"));
    make_private_dir(&own)?;
    if owned_dir(&own, uid) {
        Ok(own)
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not owned by uid {uid}", own.display()),
        ))
    }
}

fn make_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

fn owned_dir(dir: &Path, uid: u32) -> bool {
    dir.symlink_metadata()
        .is_ok_and(|meta| meta.is_dir() && meta.uid() == uid)
}

fn move_into_trash_dir(trash: &Path, path: &Path, info: &str) -> io::Result<PathBuf> {
    let base = path.file_name().unwrap_or_default();
    let (stem, ext) = match base.as_bytes().iter().rposition(|b| *b == b'.') {
        Some(dot) if dot > 0 => base.as_bytes().split_at(dot),
        _ => (base.as_bytes(), &[][..]),
    };
    for number in 1_u32.. {
        let name = if number == 1 {
            base.to_owned()
        } else {
            let mut numbered = stem.to_vec();
            numbered.extend_from_slice(format!(".{number}").as_bytes());
            numbered.extend_from_slice(ext);
            OsString::from_vec(numbered)
        };
        let mut info_name = name.clone();
        info_name.push(".trashinfo");
        let info_file = trash.join("info").join(info_name);
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&info_file)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        };
        if let Err(err) = file.write_all(info.as_bytes()) {
            let _ = fs::remove_file(&info_file);
            return Err(err);
        }
        drop(file);
        let dest = trash.join("files").join(&name);
        match crate::ops::walk::rename_noreplace(path, &dest) {
            Ok(()) => return Ok(dest),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&info_file);
            }
            Err(err) => {
                let _ = fs::remove_file(&info_file);
                return Err(err);
            }
        }
    }
    unreachable!("unique trash filename found before u32 overflow")
}

fn escape_trash_path(path: &Path) -> String {
    let mut escaped = String::new();
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                escaped.push(char::from(*byte));
            }
            byte => {
                let _ = write!(escaped, "%{byte:02X}");
            }
        }
    }
    escaped
}

/// Empty only the trash folders residing under `mount_point`.
pub fn empty_drive(mount_point: &Path) {
    let drive_trashes: Vec<PathBuf> = mtrash::folders(&[mount_point.to_path_buf()])
        .into_iter()
        .filter(|p| p.starts_with(mount_point))
        .collect();
    mtrash::empty(&drive_trashes);
}

/// List every item in all user trash directories.
pub fn list() -> Vec<FileEntry> {
    let mut entries = Vec::new();
    for trash_dir in folders() {
        let files_dir = trash_dir.join("files");
        let info_dir = trash_dir.join("info");
        let Ok(read) = fs::read_dir(&files_dir) else {
            continue;
        };
        let drive_top = trash_drive_top(&trash_dir);
        for item in read.flatten() {
            let file_path = item.path();
            let Some(file_name) = file_path.file_name() else {
                continue;
            };
            let mut info_name = file_name.to_os_string();
            info_name.push(".trashinfo");
            let info_path = info_dir.join(&info_name);
            let (original, deleted) = parse_trashinfo(&info_path, drive_top.as_deref());
            let Some(mut entry) = file_utils::inspect_path(&file_path, false) else {
                continue;
            };
            if let Some(orig) = &original
                && let Some(orig_name) = orig.file_name()
            {
                entry.display_name = orig_name.to_string_lossy().into_owned();
            }
            entry.trash_original = original;
            entry.trash_deleted = deleted;
            entry.trash_info = info_path.exists().then_some(info_path);
            entries.push(entry);
        }
    }
    entries
}

fn trash_drive_top(trash_dir: &Path) -> Option<PathBuf> {
    if trash_dir == mtrash::home() {
        return None;
    }
    let parent = trash_dir.parent()?;
    if parent.file_name().is_some_and(|n| n == ".Trash") {
        return parent.parent().map(Path::to_path_buf);
    }
    Some(parent.to_path_buf())
}

fn parse_trashinfo(
    info_path: &Path,
    drive_top: Option<&Path>,
) -> (Option<PathBuf>, Option<Timestamp>) {
    let Ok(text) = fs::read_to_string(info_path) else {
        return (None, None);
    };
    let mut original = None;
    let mut deleted = None;
    for line in text.lines() {
        if let Some(raw) = line.strip_prefix("Path=") {
            let decoded: Vec<u8> = percent_decode_str(raw.trim()).collect();
            if decoded.is_empty() || decoded.contains(&0) {
                continue;
            }
            let p = PathBuf::from(OsString::from_vec(decoded));
            if p.components().any(|c| matches!(c, Component::ParentDir)) {
                continue;
            }
            original = Some(if p.is_absolute() {
                p
            } else if let Some(top) = drive_top {
                top.join(p)
            } else {
                meridian_dirs::home().join(p)
            });
        } else if let Some(raw) = line.strip_prefix("DeletionDate=")
            && let Ok(dt) = raw.trim().parse::<civil::DateTime>()
            && let Ok(zoned) = dt.to_zoned_datetime(TimeZone::system())
        {
            deleted = Some(zoned.timestamp());
        }
    }
    (original, deleted)
}

/// Restore a trashed item back to its original path (or a unique name beside it if taken).
pub fn restore(entry: &FileEntry) -> Result<PathBuf, std::io::Error> {
    let original = entry.trash_original.as_ref().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "missing original location in trashinfo",
        )
    })?;
    if !original.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "trashinfo original path must be absolute",
        ));
    }
    if let Some(parent) = original.parent() {
        fs::create_dir_all(parent)?;
    }
    let target = loop {
        let candidate = if fs::symlink_metadata(original).is_ok() {
            crate::naming::unique_path(original)
        } else {
            original.clone()
        };
        match crate::ops::walk::rename_noreplace(&entry.path, &candidate) {
            Ok(()) => break candidate,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    if let Some(info) = &entry.trash_info {
        let _ = fs::remove_file(info);
    }
    crate::starred::restored(original, &target);
    Ok(target)
}

/// Permanently delete a single item from the trash.
pub fn delete_item(entry: &FileEntry) -> std::io::Result<()> {
    if entry.is_dir && !entry.is_symlink {
        fs::remove_dir_all(&entry.path)?;
    } else {
        fs::remove_file(&entry.path)?;
    }
    if let Some(info) = &entry.trash_info {
        let _ = fs::remove_file(info);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trashinfo_path_and_date() {
        let dir = tempfile::tempdir().unwrap();
        let info = dir.path().join("doc.txt.trashinfo");
        fs::write(
            &info,
            "[Trash Info]\nPath=/home/user/My%20Doc.txt\nDeletionDate=2026-10-15T14:30:00\n",
        )
        .unwrap();
        let (orig, deleted) = parse_trashinfo(&info, None);
        assert_eq!(orig, Some(PathBuf::from("/home/user/My Doc.txt")));
        assert!(deleted.is_some());
    }

    #[test]
    fn deepest_mount_selects_most_specific_bind_mount() {
        let tops = vec![
            PathBuf::from("/mnt/data-0"),
            PathBuf::from("/mnt/data-0/sub"),
            PathBuf::from("/media/usb"),
        ];
        assert_eq!(
            deepest_mount(Path::new("/mnt/data-0/sub/dir/file.txt"), &tops),
            Some(Path::new("/mnt/data-0/sub"))
        );
        assert_eq!(
            deepest_mount(Path::new("/mnt/data-0/other.txt"), &tops),
            Some(Path::new("/mnt/data-0"))
        );
        assert_eq!(deepest_mount(Path::new("/mnt/data-0"), &tops), None);
        assert_eq!(deepest_mount(Path::new("/tmp/foo"), &tops), None);
    }

    #[test]
    fn put_on_top_moves_file_and_writes_relative_trashinfo() {
        let top = tempfile::tempdir().unwrap();
        let sub = top.path().join("nested");
        fs::create_dir(&sub).unwrap();
        let src = sub.join("hello world.txt");
        fs::write(&src, "data").unwrap();
        let uid = rustix::process::getuid().as_raw();

        let trashed = put_on_top(&src, top.path(), uid).unwrap();
        assert!(!src.exists());
        assert!(trashed.exists());
        let info_path = top
            .path()
            .join(format!(".Trash-{uid}"))
            .join("info")
            .join("hello world.txt.trashinfo");
        let (orig, deleted) = parse_trashinfo(&info_path, Some(top.path()));
        assert_eq!(orig, Some(src));
        assert!(deleted.is_some());
    }

    #[test]
    fn put_on_top_numbers_colliding_trashed_names() {
        let top = tempfile::tempdir().unwrap();
        let uid = rustix::process::getuid().as_raw();
        let src = top.path().join("dup.txt");
        fs::write(&src, "first").unwrap();
        let first = put_on_top(&src, top.path(), uid).unwrap();
        assert_eq!(first.file_name().unwrap(), "dup.txt");

        fs::write(&src, "second").unwrap();
        let second = put_on_top(&src, top.path(), uid).unwrap();
        assert_eq!(second.file_name().unwrap(), "dup.2.txt");
    }

    #[test]
    fn absolute_keeping_name_rejects_root_without_file_name() {
        let err = absolute_keeping_name(Path::new("/")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn mount_trash_dir_rejects_symlink_at_trash_path() {
        let top = tempfile::tempdir().unwrap();
        let uid = rustix::process::getuid().as_raw();
        let outside = top.path().join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, top.path().join(format!(".Trash-{uid}"))).unwrap();

        let err = mount_trash_dir(top.path(), uid).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn parse_trashinfo_rejects_traversal_and_nul_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let traversal = dir.path().join("escape.trashinfo");
        fs::write(
            &traversal,
            "[Trash Info]\nPath=../../etc/passwd\nDeletionDate=2026-10-15T14:30:00\n",
        )
        .unwrap();
        assert_eq!(parse_trashinfo(&traversal, Some(dir.path())).0, None);

        let nul = dir.path().join("nul.trashinfo");
        fs::write(
            &nul,
            "[Trash Info]\nPath=/tmp/a%00b\nDeletionDate=2026-10-15T14:30:00\n",
        )
        .unwrap();
        assert_eq!(parse_trashinfo(&nul, None).0, None);
    }

    #[test]
    fn restore_does_not_overwrite_dangling_symlink_at_original_path() {
        let dir = tempfile::tempdir().unwrap();
        let trashed_file = dir.path().join("trashed.txt");
        fs::write(&trashed_file, "restored").unwrap();
        let original = dir.path().join("target.txt");
        std::os::unix::fs::symlink(dir.path().join("missing"), &original).unwrap();

        let mut entry = file_utils::inspect_path(&trashed_file, false).unwrap();
        entry.trash_original = Some(original.clone());
        let landed = restore(&entry).unwrap();
        assert_ne!(landed, original);
        assert!(
            fs::symlink_metadata(&original)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&landed).unwrap(), "restored");
    }

    #[test]
    fn parse_trashinfo_resolves_relative_home_path_against_home_dir() {
        let dir = tempfile::tempdir().unwrap();
        let info = dir.path().join("relative.trashinfo");
        fs::write(
            &info,
            "[Trash Info]\nPath=Documents/report%201.txt\nDeletionDate=2026-10-15T14:30:00\n",
        )
        .unwrap();
        let (orig, _) = parse_trashinfo(&info, None);
        assert_eq!(
            orig,
            Some(meridian_dirs::home().join("Documents/report 1.txt"))
        );
    }
}
