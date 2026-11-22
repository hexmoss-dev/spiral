//! Freedesktop Trash listing, trashing, restoring and emptying on top of `meridian_files::trash`.

use std::fs;
use std::path::{Path, PathBuf};

use jiff::{Timestamp, civil, tz::TimeZone};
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
    let trashed = mtrash::put(path)?;
    crate::starred::trashed(path);
    Ok(trashed)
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
            let decoded = percent_decode_str(raw.trim()).decode_utf8_lossy();
            let p = PathBuf::from(decoded.as_ref());
            original = Some(if p.is_absolute() {
                p
            } else if let Some(top) = drive_top {
                top.join(p)
            } else {
                p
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
    if let Some(parent) = original.parent() {
        fs::create_dir_all(parent)?;
    }
    let target = if original.exists() {
        crate::naming::unique_path(original)
    } else {
        original.clone()
    };
    fs::rename(&entry.path, &target)?;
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
}
