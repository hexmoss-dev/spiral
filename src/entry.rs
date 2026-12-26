//! File entries, filesystem inspection, MIME database access, and XDG user folder caches.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::SystemTime;

use jiff::Timestamp;
use meridian_desktop::exec::uri_of_path;
use meridian_desktop::mime::Database as MimeDb;
use meridian_files::user;

use crate::format::{
    extension, format_item_count, format_permissions, groupname, mime_description, username,
};
use crate::tr;

/// Upper bound on a `.desktop` file read when resolving launcher metadata.
const MAX_DESKTOP_ENTRY_BYTES: u64 = 256 * 1024;

static MIME_DB: OnceLock<Arc<MimeDb>> = OnceLock::new();

pub fn mime_db() -> Arc<MimeDb> {
    Arc::clone(MIME_DB.get_or_init(|| Arc::new(MimeDb::load())))
}

#[derive(Default)]
struct UserDirsCache {
    paths: Option<(PathBuf, PathBuf)>,
    mtime: Option<SystemTime>,
    folders: [Option<PathBuf>; 8],
    existing: [bool; 8],
    applications_dir: Option<PathBuf>,
    applications_exists: bool,
    icons: HashMap<PathBuf, &'static str>,
}

const USER_FOLDERS: [user::Folder; 8] = [
    user::Folder::Desktop,
    user::Folder::Documents,
    user::Folder::Downloads,
    user::Folder::Music,
    user::Folder::Pictures,
    user::Folder::PublicShare,
    user::Folder::Templates,
    user::Folder::Videos,
];

static USER_DIRS: LazyLock<Mutex<UserDirsCache>> =
    LazyLock::new(|| Mutex::new(UserDirsCache::default()));
static USER_DIRS_GEN: AtomicU64 = AtomicU64::new(0);

fn folder_slot(folder: user::Folder) -> usize {
    match folder {
        user::Folder::Desktop => 0,
        user::Folder::Documents => 1,
        user::Folder::Downloads => 2,
        user::Folder::Music => 3,
        user::Folder::Pictures => 4,
        user::Folder::PublicShare => 5,
        user::Folder::Templates => 6,
        user::Folder::Videos => 7,
    }
}

fn reload_user_dirs_cache(cache: &mut UserDirsCache, home: PathBuf, cfg: PathBuf) -> bool {
    let same_paths = cache
        .paths
        .as_ref()
        .is_some_and(|(h, c)| h == &home && c == &cfg);
    let mut changed = false;
    let mtime = fs::metadata(&cfg).ok().and_then(|m| m.modified().ok());
    if !same_paths || cache.mtime != mtime {
        let mut folders: [Option<PathBuf>; 8] = Default::default();
        let mut icons = HashMap::with_capacity(9);
        icons.insert(home.clone(), "user-home");
        for folder in USER_FOLDERS {
            let resolved = user::folder(folder);
            if let Some(ref p) = resolved {
                icons.entry(p.clone()).or_insert_with(|| folder.icon());
            }
            folders[folder_slot(folder)] = resolved;
        }
        if cache.folders != folders {
            changed = true;
        }
        cache.paths = Some((home, cfg));
        cache.mtime = mtime;
        cache.folders = folders;
        cache.icons = icons;
    }
    for i in 0..8 {
        let exists = cache.folders[i].as_deref().is_some_and(Path::is_dir);
        if cache.existing[i] != exists {
            cache.existing[i] = exists;
            changed = true;
        }
    }
    let apps_dir = crate::appimage::applications_dir();
    let apps_exists = apps_dir.is_dir();
    if cache.applications_dir.as_ref() != Some(&apps_dir)
        || cache.applications_exists != apps_exists
    {
        cache.applications_dir = Some(apps_dir);
        cache.applications_exists = apps_exists;
        changed = true;
    }
    if changed {
        USER_DIRS_GEN.fetch_add(1, AtomicOrdering::Relaxed);
    }
    changed
}

fn with_user_dirs<R>(f: impl FnOnce(&UserDirsCache) -> R) -> R {
    let home = meridian_dirs::home();
    let cfg = meridian_dirs::config_home().join("user-dirs.dirs");
    let mut cache = USER_DIRS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let same_paths = cache
        .paths
        .as_ref()
        .is_some_and(|(h, c)| h == &home && c == &cfg);
    if !same_paths {
        reload_user_dirs_cache(&mut cache, home, cfg);
    }
    f(&cache)
}

/// Refreshes the cached XDG user directories from disk, returning whether any
/// folder path or existence state changed.
pub fn refresh_user_dirs() -> bool {
    let home = meridian_dirs::home();
    let cfg = meridian_dirs::config_home().join("user-dirs.dirs");
    let mut cache = USER_DIRS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    reload_user_dirs_cache(&mut cache, home, cfg)
}

/// Revision counter bumped whenever XDG user folders or their existence change.
pub fn user_dirs_generation() -> u64 {
    USER_DIRS_GEN.load(AtomicOrdering::Relaxed)
}

/// Cached lookup of an XDG user folder that exists on disk.
pub fn existing_user_folder(folder: user::Folder) -> Option<PathBuf> {
    let slot = folder_slot(folder);
    with_user_dirs(|c| c.existing[slot].then(|| c.folders[slot].clone()).flatten())
}

/// Lookup of `~/Applications` when it exists as a directory on disk.
pub fn existing_applications_dir() -> Option<PathBuf> {
    let dir = crate::appimage::applications_dir();
    let matches_cached = with_user_dirs(|c| {
        if c.applications_dir.as_ref() == Some(&dir) {
            Some(c.applications_exists)
        } else {
            None
        }
    });
    match matches_cached {
        Some(true) => Some(dir),
        Some(false) => None,
        None => dir.is_dir().then_some(dir),
    }
}

/// Snapshot of special folder icons and `~/Applications` path captured once per directory read.
#[derive(Clone)]
pub(crate) struct UserDirsSnapshot {
    applications_dir: PathBuf,
    icons: HashMap<PathBuf, &'static str>,
}

impl UserDirsSnapshot {
    fn is_applications_dir(&self, path: &Path) -> bool {
        self.applications_dir == path
    }

    fn user_folder_icon(&self, path: &Path) -> Option<&'static str> {
        self.icons.get(path).copied()
    }
}

/// Captures special folder icons and `~/Applications` once to avoid per-entry env/mutex overhead.
pub(crate) fn user_dirs_snapshot() -> UserDirsSnapshot {
    with_user_dirs(|c| UserDirsSnapshot {
        applications_dir: c
            .applications_dir
            .clone()
            .unwrap_or_else(crate::appimage::applications_dir),
        icons: c.icons.clone(),
    })
}

/// Cached lookup of the special icon for home or an XDG user folder.
pub fn user_folder_icon(path: &Path) -> Option<&'static str> {
    with_user_dirs(|c| c.icons.get(path).copied())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub name: String,
    pub display_name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_broken_symlink: bool,
    pub is_hidden: bool,
    pub is_executable: bool,
    /// Shown with a lock: it cannot be read, or cannot be changed where
    /// the folder it is in can be.
    pub is_locked: bool,
    pub size: u64,
    pub modified: Option<Timestamp>,
    pub accessed: Option<Timestamp>,
    pub created: Option<Timestamp>,
    pub mime_type: String,
    pub icon_name: String,
    pub is_launcher_icon: bool,
    pub is_type2_appimage: bool,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub symlink_target: Option<PathBuf>,
    pub tags: Vec<String>,
    pub is_starred: bool,
    pub item_count: Option<usize>,
    /// Drawn in place of its icon: a file's thumbnail once it is found or
    /// made, or the picture set as a folder's icon.
    pub thumbnail: Option<PathBuf>,
    /// For items in Trash: original location before trashing.
    pub trash_original: Option<PathBuf>,
    /// For items in Trash: deletion timestamp.
    pub trash_deleted: Option<Timestamp>,
    /// For items in Trash: the `.trashinfo` file path.
    pub trash_info: Option<PathBuf>,
    /// Target remote URI for entries listed on `network:///` or a remote host share view.
    pub target_uri: Option<String>,
    /// Untranslated protocol tag (`SMB`, `NFS`, `SFTP`, `DAV`, `DAVS`) on `network:///`.
    pub protocol_tag: Option<String>,
}

impl FileEntry {
    pub fn uri(&self) -> String {
        uri_of_path(&self.path)
    }

    /// Destination opened when activating a folder, discovered network entry, or share export.
    pub fn target_location(&self) -> Option<crate::location::Location> {
        if let Some(uri) = &self.target_uri {
            return crate::location::Location::from_uri(uri);
        }
        self.is_dir
            .then(|| crate::location::Location::Path(self.path.clone()))
    }

    /// Icon name fallback chain from most specific to generic for themed icon lookup.
    pub fn icon_names(&self) -> Vec<String> {
        if self.is_launcher_icon && !self.icon_name.is_empty() {
            let fallback = if self.icon_name.ends_with("-symbolic") {
                "application-x-executable"
            } else {
                "application-x-executable-symbolic"
            };
            return vec![self.icon_name.clone(), fallback.to_owned()];
        }
        let mut names = Vec::with_capacity(3);
        if !self.icon_name.is_empty() {
            names.push(self.icon_name.clone());
        }
        if self.is_dir {
            if !names.iter().any(|n| n == "folder") {
                names.push("folder".to_owned());
            }
        } else {
            let generic = mime_db().generic_icon(&self.mime_type);
            if !generic.is_empty() && !names.iter().any(|n| n == &generic) {
                names.push(generic);
            }
            if !names.iter().any(|n| n == "text-x-generic") {
                names.push("text-x-generic".to_owned());
            }
        }
        names
    }

    pub fn type_description(&self) -> String {
        if self.is_dir {
            tr!("folder")
        } else if self.is_broken_symlink {
            tr!("broken-link")
        } else {
            mime_description(&self.mime_type)
        }
    }

    /// The type as a word, for a column with little room: the extension,
    /// lowercased, with the description kept for names that carry none.
    pub fn short_type(&self) -> String {
        if self.is_dir || self.is_broken_symlink {
            return self.type_description();
        }
        extension(&self.display_name).unwrap_or_else(|| self.type_description())
    }

    pub fn permissions_string(&self) -> String {
        format_permissions(self.mode, self.is_dir, self.is_symlink)
    }

    pub fn owner_name(&self) -> String {
        username(self.uid).unwrap_or_else(|| self.uid.to_string())
    }

    pub fn group_name(&self) -> String {
        groupname(self.gid).unwrap_or_else(|| self.gid.to_string())
    }

    pub fn caption(&self, kind: &str, clock_24h: bool) -> Option<String> {
        match kind {
            "size" => {
                if self.is_dir {
                    self.item_count.map(format_item_count)
                } else {
                    Some(crate::prefs::size(self.size))
                }
            }
            "date_modified" => self
                .modified
                .as_ref()
                .map(|ts| crate::prefs::date(ts, clock_24h)),
            "permissions" => Some(self.permissions_string()),
            "type" => Some(self.type_description()),
            "mime_type" => Some(self.mime_type.clone()),
            "owner" => Some(self.owner_name()),
            "group" => Some(self.group_name()),
            _ => None,
        }
    }

    /// Whether this file is a local program that can be launched on click
    /// (`AppImage`, ELF executable, or `Type=Application` `.desktop` entry).
    pub fn is_launchable_program(&self) -> bool {
        if self.is_dir || self.is_broken_symlink || !crate::disks::is_local_path(&self.path) {
            return false;
        }
        matches!(
            self.mime_type.as_str(),
            "application/vnd.appimage"
                | "application/x-executable"
                | "application/x-pie-executable"
                | "application/x-sharedlib"
                | "application/x-desktop"
        )
    }

    pub fn is_script(&self) -> bool {
        !self.is_dir
            && (self.mime_type == "application/x-shellscript"
                || self.mime_type == "text/x-python"
                || self.mime_type == "text/x-perl"
                || self.mime_type == "text/x-ruby")
    }
}

/// Inspect a local filesystem path into a [`FileEntry`].
pub fn inspect_path(path: &Path, read_tags: bool) -> Option<FileEntry> {
    inspect_path_in_dir(path, None, read_tags)
}

/// Inspect `path`, reusing `parent_writable` when listing a directory so
/// `access(parent, W_OK)` is checked once per folder rather than per entry.
pub fn inspect_path_in_dir(
    path: &Path,
    parent_writable: Option<bool>,
    read_tags: bool,
) -> Option<FileEntry> {
    let db = mime_db();
    let supports_xattrs = read_tags.then(|| crate::disks::supports_xattrs(path));
    inspect_path_inner(
        path,
        parent_writable,
        supports_xattrs.unwrap_or(false),
        supports_xattrs,
        &db,
        None,
        None,
        None,
    )
}

pub(crate) struct ResolvedMeta {
    pub meta: fs::Metadata,
    pub is_symlink: bool,
    pub is_broken_symlink: bool,
    pub symlink_target: Option<PathBuf>,
}

pub(crate) fn resolve_path_meta(path: &Path) -> Option<ResolvedMeta> {
    let sym = fs::symlink_metadata(path).ok()?;
    let is_symlink = sym.file_type().is_symlink();
    let symlink_target = if is_symlink {
        fs::read_link(path).ok()
    } else {
        None
    };
    let (meta, is_broken_symlink) = if is_symlink {
        match fs::metadata(path) {
            Ok(target_meta) => (target_meta, false),
            Err(_) => (sym, true),
        }
    } else {
        (sym, false)
    };
    Some(ResolvedMeta {
        meta,
        is_symlink,
        is_broken_symlink,
        symlink_target,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "reuses per-directory prechecked metadata, xattr flag, MIME database, and user-dir snapshot"
)]
pub(crate) fn inspect_dir_entry_prechecked(
    path: &Path,
    parent_writable: bool,
    read_tags: bool,
    dir_xattrs: Option<bool>,
    db: &MimeDb,
    resolved: Option<ResolvedMeta>,
    known_mime: Option<String>,
    user_dirs: Option<&UserDirsSnapshot>,
) -> Option<FileEntry> {
    inspect_path_inner(
        path,
        Some(parent_writable),
        read_tags,
        dir_xattrs,
        db,
        resolved,
        known_mime,
        user_dirs,
    )
}

fn is_path_locked(path: &Path, is_broken_symlink: bool, parent_writable: Option<bool>) -> bool {
    use rustix::fs::Access;

    if is_broken_symlink {
        return false;
    }
    let may = |p: &Path, access| rustix::fs::access(p, access).is_ok();
    match parent_writable {
        Some(true) => !may(path, Access::READ_OK | Access::WRITE_OK),
        Some(false) => !may(path, Access::READ_OK),
        None => {
            if may(path, Access::READ_OK | Access::WRITE_OK) {
                false
            } else {
                !may(path, Access::READ_OK)
                    || path.parent().is_some_and(|dir| may(dir, Access::WRITE_OK))
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal entry builder taking optional prechecked directory state"
)]
fn inspect_path_inner(
    path: &Path,
    parent_writable: Option<bool>,
    read_tags: bool,
    dir_xattrs: Option<bool>,
    db: &MimeDb,
    resolved: Option<ResolvedMeta>,
    known_mime: Option<String>,
    user_dirs: Option<&UserDirsSnapshot>,
) -> Option<FileEntry> {
    let ResolvedMeta {
        meta,
        is_symlink,
        is_broken_symlink,
        symlink_target,
    } = match resolved {
        Some(resolved) => resolved,
        None => resolve_path_meta(path)?,
    };
    let is_dir = !is_broken_symlink && meta.is_dir();
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let is_hidden = name.starts_with('.');
    let mode = meta.permissions().mode();
    let is_executable = !is_dir && (mode & 0o111) != 0;
    let is_locked = is_path_locked(path, is_broken_symlink, parent_writable);

    let mime_type = resolve_mime_type(
        path,
        &name,
        &meta,
        is_dir,
        is_broken_symlink,
        known_mime,
        db,
    );
    let is_apps_dir = is_dir
        && user_dirs.map_or_else(
            || crate::appimage::is_applications_dir(path),
            |s| s.is_applications_dir(path),
        );
    let icon_name = icon_for_with(
        path,
        is_dir,
        is_broken_symlink,
        is_apps_dir,
        &mime_type,
        db,
        user_dirs,
    );
    let tags = if read_tags {
        crate::tags::read_xattr_unchecked(path)
    } else {
        Vec::new()
    };
    let is_starred =
        !crate::starred::is_empty() && crate::starred::is_starred_uri(&uri_of_path(path));
    let thumbnail = is_dir
        .then(|| match dir_xattrs {
            Some(has_xattrs) => crate::custom_icon::of_with_xattrs(path, has_xattrs),
            None => crate::custom_icon::of(path),
        })
        .flatten();

    let display_name = if is_apps_dir {
        tr!("applications")
    } else {
        name.clone()
    };
    let is_type2_appimage = !is_dir
        && !is_broken_symlink
        && meta.is_file()
        && mime_type == "application/vnd.appimage"
        && crate::appimage::is_local_type2_appimage(path);

    let mut entry = FileEntry {
        path: path.to_path_buf(),
        display_name,
        name,
        is_dir,
        is_symlink,
        is_broken_symlink,
        is_hidden,
        is_executable,
        is_locked,
        size: if is_dir { 0 } else { meta.len() },
        modified: meta.modified().ok().and_then(system_time_to_timestamp),
        accessed: meta.accessed().ok().and_then(system_time_to_timestamp),
        created: meta.created().ok().and_then(system_time_to_timestamp),
        mime_type,
        icon_name,
        is_launcher_icon: false,
        is_type2_appimage,
        mode,
        uid: meta.uid(),
        gid: meta.gid(),
        symlink_target,
        tags,
        is_starred,
        item_count: None,
        thumbnail,
        trash_original: None,
        trash_deleted: None,
        trash_info: None,
        target_uri: None,
        protocol_tag: None,
    };
    apply_desktop_launcher(&mut entry, &meta);
    Some(entry)
}

fn resolve_mime_type(
    path: &Path,
    name: &str,
    meta: &fs::Metadata,
    is_dir: bool,
    is_broken_symlink: bool,
    known_mime: Option<String>,
    db: &MimeDb,
) -> String {
    if is_dir {
        return meridian_desktop::mime::FOLDER.to_owned();
    }
    if is_broken_symlink {
        return meridian_desktop::mime::UNKNOWN.to_owned();
    }
    if let Some(known) = known_mime {
        return known;
    }
    if meta.is_file() {
        let mut by_name = db.by_name(name);
        if by_name.len() == 1 {
            return by_name.pop().expect("length checked");
        }
    }
    db.guess_file(path)
}

fn apply_desktop_launcher(entry: &mut FileEntry, meta: &fs::Metadata) {
    if entry.is_dir
        || entry.is_broken_symlink
        || !entry.is_executable
        || entry.mime_type != "application/x-desktop"
        || !meta.is_file()
        || meta.len() > MAX_DESKTOP_ENTRY_BYTES
        || !crate::disks::is_local_path(&entry.path)
    {
        return;
    }
    let Some(desktop) = meridian_desktop::DesktopEntry::load(entry.name.clone(), &entry.path)
    else {
        return;
    };
    if desktop.kind().as_deref() != Some("Application") {
        return;
    }
    if let Some(title) = desktop
        .locale_string("Name")
        .filter(|title| !title.trim().is_empty())
    {
        entry.display_name = title;
    }
    match desktop.icon() {
        Some(meridian_desktop::entry::Icon::Named(icon)) if !icon.trim().is_empty() => {
            entry.icon_name = icon;
            entry.is_launcher_icon = true;
        }
        Some(meridian_desktop::entry::Icon::File(icon_path)) if icon_path.is_file() => {
            entry.thumbnail = Some(icon_path);
        }
        _ => {}
    }
}

fn system_time_to_timestamp(t: SystemTime) -> Option<Timestamp> {
    Timestamp::try_from(t).ok()
}

pub fn icon_for(
    path: &Path,
    is_dir: bool,
    is_broken_symlink: bool,
    mime_type: &str,
    db: &MimeDb,
) -> String {
    let is_apps_dir = is_dir && crate::appimage::is_applications_dir(path);
    icon_for_with(
        path,
        is_dir,
        is_broken_symlink,
        is_apps_dir,
        mime_type,
        db,
        None,
    )
}

fn icon_for_with(
    path: &Path,
    is_dir: bool,
    is_broken_symlink: bool,
    is_apps_dir: bool,
    mime_type: &str,
    db: &MimeDb,
    user_dirs: Option<&UserDirsSnapshot>,
) -> String {
    if is_broken_symlink {
        return "dialog-warning".to_owned();
    }
    if is_dir {
        if is_apps_dir {
            return "folder-applications".to_owned();
        }
        let special = user_dirs.map_or_else(
            || user_folder_icon(path),
            |snapshot| snapshot.user_folder_icon(path),
        );
        if let Some(special) = special {
            return special.to_owned();
        }
        return "folder".to_owned();
    }
    let ic = db.icon(mime_type);
    if ic.is_empty() {
        db.generic_icon(mime_type)
    } else {
        ic
    }
}

#[cfg(test)]
mod tests;
