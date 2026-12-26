//! Lockfile coordination, install/uninstall workflows, and idempotent `~/Applications` sync.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use meridian_desktop::keyfile::KeyFile;
use meridian_files::{WriteOptions, write_whole};
use rustix::fs::{FlockOperation, flock};

use super::config::{exec_fingerprint, load_store, remove_app_config_unlocked};
use super::desktop::{DESKTOP_GROUP, build_desktop_entry, fallback_app_name};
use super::extract::{ExtractedMetadata, extract_metadata_sandboxed};
use super::{APPLICATIONS_DIR_NAME, AppImageError, appimage_id, is_type2_appimage};

pub(crate) const MANAGED_PREFIX: &str = "spiral-appimage-";
pub(crate) const MANAGED_KEY: &str = "X-Spiral-Managed";
pub(crate) const SOURCE_KEY: &str = "X-Spiral-AppImage-Source";
pub(crate) const MTIME_KEY: &str = "X-Spiral-AppImage-MTime";
pub(crate) const SIZE_KEY: &str = "X-Spiral-AppImage-Size";
pub(crate) const EXEC_HASH_KEY: &str = "X-Spiral-AppImage-ExecHash";

#[cfg(test)]
thread_local! {
    static TEST_PATHS: std::cell::RefCell<Option<AppImagePaths>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) struct PathsGuard;

#[cfg(test)]
impl Drop for PathsGuard {
    fn drop(&mut self) {
        TEST_PATHS.with(|slot| *slot.borrow_mut() = None);
    }
}

#[cfg(test)]
pub(crate) fn use_paths(paths: AppImagePaths) -> PathsGuard {
    TEST_PATHS.with(|slot| *slot.borrow_mut() = Some(paths));
    PathsGuard
}

/// Filesystem roots used for `AppImage` storage, desktop launchers, icons, config, and locking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AppImagePaths {
    pub applications_dir: PathBuf,
    pub desktop_dir: PathBuf,
    pub icons_dir: PathBuf,
    pub lock_path: PathBuf,
    pub config_path: PathBuf,
}

impl AppImagePaths {
    pub(crate) fn system() -> Self {
        let home = meridian_dirs::home();
        let data = meridian_dirs::data_home();
        let state = meridian_dirs::state_home();
        let config = meridian_dirs::config_home();
        Self {
            applications_dir: home.join(APPLICATIONS_DIR_NAME),
            desktop_dir: data.join("applications"),
            icons_dir: data.join("spiral").join("appimage-icons"),
            lock_path: state.join("spiral").join("appimages.lock"),
            config_path: config.join(crate::config::APP_ID).join("appimages.toml"),
        }
    }

    pub(crate) fn current() -> Self {
        #[cfg(test)]
        if let Some(paths) = TEST_PATHS.with(|slot| slot.borrow().clone()) {
            return paths;
        }
        Self::system()
    }

    pub(crate) fn desktop_file(&self, id: &str) -> PathBuf {
        self.desktop_dir
            .join(format!("{MANAGED_PREFIX}{id}.desktop"))
    }

    pub(crate) fn icon_file(&self, id: &str) -> PathBuf {
        self.icons_dir.join(format!("{id}.png"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LaunchExec {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub size: u64,
}

impl FileFingerprint {
    pub(crate) fn from_metadata(meta: &fs::Metadata) -> Self {
        let (mtime_secs, mtime_nanos) =
            meta.modified()
                .ok()
                .map_or((0, 0), |ts| match ts.duration_since(UNIX_EPOCH) {
                    Ok(dur) => (
                        i64::try_from(dur.as_secs()).unwrap_or(i64::MAX),
                        dur.subsec_nanos(),
                    ),
                    Err(err) => {
                        let dur = err.duration();
                        (
                            -i64::try_from(dur.as_secs()).unwrap_or(i64::MAX),
                            dur.subsec_nanos(),
                        )
                    }
                });
        Self {
            mtime_secs,
            mtime_nanos,
            size: meta.len(),
        }
    }

    pub(crate) fn format_mtime(self) -> String {
        format!("{}.{}", self.mtime_secs, self.mtime_nanos)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SyncReport {
    pub integrated: usize,
    pub removed: usize,
    pub unchanged: usize,
}

/// Exclusive advisory lock file serializing `spiral` and `spiral-desktop` mutations.
pub(crate) struct LockGuard {
    _file: File,
}

pub(crate) fn acquire_lock(lock_path: &Path) -> io::Result<LockGuard> {
    if let Some(parent) = lock_path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock_path)?;
    flock(&file, FlockOperation::LockExclusive).map_err(io::Error::from)?;
    Ok(LockGuard { _file: file })
}

/// Synchronize all top-level executable Type 2 `AppImage`s in `paths.applications_dir`
/// with managed `.desktop` files and icons.
pub(crate) fn sync_all(paths: &AppImagePaths) -> Result<SyncReport, AppImageError> {
    sync_all_with(paths, extract_metadata_sandboxed)
}

pub(crate) fn sync_all_with(
    paths: &AppImagePaths,
    extractor: impl Fn(&Path) -> ExtractedMetadata,
) -> Result<SyncReport, AppImageError> {
    let _lock = acquire_lock(&paths.lock_path)?;
    let store = load_store(&paths.config_path).unwrap_or_default();
    let mut report = SyncReport::default();
    let mut active_ids = HashSet::new();

    if let Ok(read_dir) = fs::read_dir(&paths.applications_dir) {
        for item in read_dir.flatten() {
            let path = item.path();
            let Some(file_name) = path.file_name() else {
                continue;
            };
            let Some(meta) = executable_type2_metadata(&path) else {
                continue;
            };
            let id = appimage_id(file_name);
            let fingerprint = FileFingerprint::from_metadata(&meta);
            active_ids.insert(id.clone());

            let launch = file_name
                .to_str()
                .and_then(|name| store.apps.get(name))
                .and_then(|cfg| cfg.launch_exec().ok())
                .unwrap_or_default();
            let exec_hash = exec_fingerprint(&launch);

            let desktop_path = paths.desktop_file(&id);
            let icon_path = paths.icon_file(&id);
            if is_desktop_up_to_date(
                &desktop_path,
                &path,
                fingerprint,
                &exec_hash,
                &paths.icons_dir,
            ) {
                report.unchanged += 1;
                continue;
            }
            let extracted = extractor(&path);
            let saved_icon = write_or_clear_icon(&icon_path, extracted.icon_png.as_deref())?;
            let content = build_desktop_entry(
                &path,
                extracted.desktop_bytes.as_deref(),
                saved_icon.as_deref(),
                fingerprint,
                &launch,
                &exec_hash,
            );
            write_whole(
                &desktop_path,
                content.as_bytes(),
                WriteOptions::DEFAULT_SYNCED,
            )?;
            report.integrated += 1;
        }
    }

    report.removed += prune_stale_desktops(paths, &active_ids);
    prune_orphan_icons(&paths.icons_dir, &active_ids);
    Ok(report)
}

/// Friendly display name for an installed `AppImage`, read from its managed `.desktop` file
/// or derived from its filename when none exists yet.
pub(crate) fn display_name_for_installed(paths: &AppImagePaths, file_name: &str) -> String {
    let id = appimage_id(OsStr::new(file_name));
    KeyFile::load(&paths.desktop_file(&id))
        .ok()
        .and_then(|kf| kf.string(DESKTOP_GROUP, "Name"))
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| fallback_app_name(Path::new(file_name)))
}

/// Move a local Type 2 `AppImage` into `~/Applications`, mark it executable, and integrate it.
pub(crate) fn install_appimage(
    src: &Path,
    paths: &AppImagePaths,
) -> Result<PathBuf, AppImageError> {
    install_appimage_with(src, paths, extract_metadata_sandboxed)
}

pub(crate) fn install_appimage_with(
    src: &Path,
    paths: &AppImagePaths,
    extractor: impl Fn(&Path) -> ExtractedMetadata,
) -> Result<PathBuf, AppImageError> {
    if !super::is_local_type2_appimage(src) {
        return Err(AppImageError::NotType2AppImage);
    }
    fs::create_dir_all(&paths.applications_dir)?;
    let dest = if src.parent() == Some(paths.applications_dir.as_path()) {
        src.to_path_buf()
    } else {
        let file_name = src.file_name().ok_or(AppImageError::NotType2AppImage)?;
        move_into_dir(src, &paths.applications_dir, file_name)?
    };
    crate::launch::mark_executable(&dest)?;
    sync_all_with(paths, extractor)?;
    Ok(dest)
}

/// Move an installed `AppImage` in `~/Applications` to Trash and remove its managed
/// `.desktop` file and extracted icon.
pub(crate) fn uninstall_appimage(
    installed: &Path,
    paths: &AppImagePaths,
) -> Result<PathBuf, AppImageError> {
    if installed.parent() != Some(paths.applications_dir.as_path()) {
        return Err(AppImageError::NotInstalled);
    }
    let meta = fs::symlink_metadata(installed)?;
    if !meta.is_file() {
        return Err(AppImageError::NotType2AppImage);
    }
    let file_name = installed
        .file_name()
        .ok_or(AppImageError::NotType2AppImage)?
        .to_owned();
    let id = appimage_id(&file_name);

    let trashed =
        crate::trash::put(installed).map_err(|err| AppImageError::Trash(err.to_string()))?;
    let _lock = acquire_lock(&paths.lock_path)?;
    remove_managed_entry(&paths.desktop_file(&id), &paths.icon_file(&id));
    if let Some(name) = file_name.to_str() {
        remove_app_config_unlocked(&paths.config_path, name);
    }
    Ok(trashed)
}

fn executable_type2_metadata(path: &Path) -> Option<fs::Metadata> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || (meta.permissions().mode() & 0o111) == 0 {
        return None;
    }
    is_type2_appimage(path).then_some(meta)
}

fn is_desktop_up_to_date(
    desktop_path: &Path,
    source_path: &Path,
    fingerprint: FileFingerprint,
    exec_hash: &str,
    icons_dir: &Path,
) -> bool {
    let Ok(kf) = KeyFile::load(desktop_path) else {
        return false;
    };
    if kf.boolean(DESKTOP_GROUP, MANAGED_KEY) != Some(true) {
        return false;
    }
    let source = source_path.to_string_lossy();
    if kf.string(DESKTOP_GROUP, SOURCE_KEY).as_deref() != Some(source.as_ref()) {
        return false;
    }
    if kf.string(DESKTOP_GROUP, MTIME_KEY).as_deref() != Some(fingerprint.format_mtime().as_str()) {
        return false;
    }
    if kf.uint64(DESKTOP_GROUP, SIZE_KEY) != Some(fingerprint.size) {
        return false;
    }
    if kf.string(DESKTOP_GROUP, EXEC_HASH_KEY).as_deref() != Some(exec_hash) {
        return false;
    }
    if let Some(icon) = kf.string(DESKTOP_GROUP, "Icon") {
        let icon_path = Path::new(&icon);
        if icon_path.starts_with(icons_dir) && !icon_path.is_file() {
            return false;
        }
    }
    true
}

fn write_or_clear_icon(icon_path: &Path, png: Option<&[u8]>) -> io::Result<Option<PathBuf>> {
    if let Some(bytes) = png {
        write_whole(icon_path, bytes, WriteOptions::DEFAULT_SYNCED)?;
        Ok(Some(icon_path.to_path_buf()))
    } else {
        let _ = fs::remove_file(icon_path);
        Ok(None)
    }
}

fn prune_stale_desktops(paths: &AppImagePaths, active_ids: &HashSet<String>) -> usize {
    let Ok(read_dir) = fs::read_dir(&paths.desktop_dir) else {
        return 0;
    };
    let mut removed = 0;
    for item in read_dir.flatten() {
        let path = item.path();
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        let Some(id) = name
            .strip_prefix(MANAGED_PREFIX)
            .and_then(|rest| rest.strip_suffix(".desktop"))
        else {
            continue;
        };
        if active_ids.contains(id) {
            continue;
        }
        if remove_managed_entry(&path, &paths.icon_file(id)) {
            removed += 1;
        }
    }
    removed
}

fn remove_managed_entry(desktop_path: &Path, icon_path: &Path) -> bool {
    let Ok(kf) = KeyFile::load(desktop_path) else {
        return false;
    };
    if kf.boolean(DESKTOP_GROUP, MANAGED_KEY) != Some(true) {
        return false;
    }
    let removed = fs::remove_file(desktop_path).is_ok();
    let _ = fs::remove_file(icon_path);
    removed
}

fn prune_orphan_icons(icons_dir: &Path, active_ids: &HashSet<String>) {
    let Ok(read_dir) = fs::read_dir(icons_dir) else {
        return;
    };
    for item in read_dir.flatten() {
        let path = item.path();
        let Some(stem) = path
            .file_name()
            .and_then(OsStr::to_str)
            .and_then(|name| name.strip_suffix(".png"))
        else {
            continue;
        };
        if !active_ids.contains(stem) {
            let _ = fs::remove_file(&path);
        }
    }
}

fn move_into_dir(src: &Path, dest_dir: &Path, file_name: &OsStr) -> io::Result<PathBuf> {
    let base = dest_dir.join(file_name);
    for attempt in 0..1024 {
        let dest = if attempt == 0 {
            base.clone()
        } else {
            crate::naming::unique_path(&base)
        };
        match crate::ops::walk::rename_noreplace(src, &dest) {
            Ok(()) => return Ok(dest),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
                return copy_then_remove_across_fs(src, dest_dir, &base);
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not find a free filename in Applications",
    ))
}

fn copy_then_remove_across_fs(src: &Path, dest_dir: &Path, base: &Path) -> io::Result<PathBuf> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(src)?;
    let src_meta = input.metadata()?;
    if !src_meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "AppImage source is not a regular file",
        ));
    }
    let temp = dest_dir.join(format!(
        ".spiral-install-{}-{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(&temp)?;
    let copy_result = (|| -> io::Result<()> {
        io::copy(&mut input, &mut out)?;
        out.sync_all()?;
        out.set_permissions(fs::Permissions::from_mode(
            src_meta.permissions().mode() & 0o777,
        ))?;
        Ok(())
    })();
    drop(out);
    if let Err(err) = copy_result {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }

    let dest = commit_temp_unique(&temp, base)?;
    if let Err(err) = fs::remove_file(src) {
        tracing::warn!(
            "copied AppImage to {} but could not remove source {}: {err}",
            dest.display(),
            src.display()
        );
    }
    Ok(dest)
}

fn commit_temp_unique(temp: &Path, base: &Path) -> io::Result<PathBuf> {
    for attempt in 0..1024 {
        let candidate = if attempt == 0 {
            base.to_path_buf()
        } else {
            crate::naming::unique_path(base)
        };
        match crate::ops::walk::rename_noreplace(temp, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => {
                let _ = fs::remove_file(temp);
                return Err(err);
            }
        }
    }
    let _ = fs::remove_file(temp);
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not find a free filename in Applications",
    ))
}
