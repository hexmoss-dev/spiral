//! File inspection, MIME detection, human formatting, natural sorting, and launching.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ffi::CStr;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::tr;
use jiff::{Timestamp, tz::TimeZone};
use meridian_desktop::defaults::Associations;
use meridian_desktop::exec::{Target, uri_of_path};
use meridian_desktop::launch::{Launch, launch};
use meridian_desktop::mime::Database as MimeDb;
use meridian_desktop::{DesktopEntry, apps, terminal};
use meridian_files::user;

use crate::enums::{SizeUnits, SortKey};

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

/// Cached lookup of the special icon for home or an XDG user folder.
pub fn user_folder_icon(path: &Path) -> Option<&'static str> {
    with_user_dirs(|c| c.icons.get(path).copied())
}

/// All installed desktop applications and MIME associations.
pub fn load_apps() -> (Vec<DesktopEntry>, Associations) {
    (apps::all(), Associations::load())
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

pub(crate) fn inspect_dir_entry_prechecked(
    path: &Path,
    parent_writable: bool,
    read_tags: bool,
    dir_xattrs: Option<bool>,
    db: &MimeDb,
    resolved: Option<ResolvedMeta>,
    known_mime: Option<String>,
) -> Option<FileEntry> {
    inspect_path_inner(
        path,
        Some(parent_writable),
        read_tags,
        dir_xattrs,
        db,
        resolved,
        known_mime,
    )
}

fn inspect_path_inner(
    path: &Path,
    parent_writable: Option<bool>,
    read_tags: bool,
    dir_xattrs: Option<bool>,
    db: &MimeDb,
    resolved: Option<ResolvedMeta>,
    known_mime: Option<String>,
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
    let may = |path: &Path, access| rustix::fs::access(path, access).is_ok();
    let is_locked = !is_broken_symlink
        && (!may(path, rustix::fs::Access::READ_OK)
            || (parent_writable.unwrap_or_else(|| {
                path.parent()
                    .is_some_and(|dir| may(dir, rustix::fs::Access::WRITE_OK))
            }) && !may(path, rustix::fs::Access::WRITE_OK)));

    let mime_type = if is_dir {
        meridian_desktop::mime::FOLDER.to_owned()
    } else if is_broken_symlink {
        meridian_desktop::mime::UNKNOWN.to_owned()
    } else if let Some(known) = known_mime {
        known
    } else if meta.is_file() {
        let mut by_name = db.by_name(&name);
        if by_name.len() == 1 {
            by_name.pop().expect("length checked")
        } else {
            db.guess_file(path)
        }
    } else {
        db.guess_file(path)
    };
    let icon_name = icon_for(path, is_dir, is_broken_symlink, &mime_type, db);
    let tags = if read_tags {
        crate::tags::read_xattr_unchecked(path)
    } else {
        Vec::new()
    };
    let is_starred = if crate::starred::is_empty() {
        false
    } else {
        crate::starred::is_starred_uri(&uri_of_path(path))
    };
    let thumbnail = is_dir
        .then(|| match dir_xattrs {
            Some(has_xattrs) => crate::custom_icon::of_with_xattrs(path, has_xattrs),
            None => crate::custom_icon::of(path),
        })
        .flatten();

    Some(FileEntry {
        path: path.to_path_buf(),
        display_name: name.clone(),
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
    })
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
    if is_broken_symlink {
        return "dialog-warning".to_owned();
    }
    if is_dir {
        if let Some(special) = user_folder_icon(path) {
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

/// Columns the list can show beside the name, in the order they show:
/// key and title.
pub fn optional_columns() -> [(&'static str, String); 8] {
    [
        ("size", tr!("size")),
        ("type", tr!("type")),
        ("modified", tr!("modified")),
        ("accessed", tr!("accessed")),
        ("created", tr!("created")),
        ("owner", tr!("owner")),
        ("group", tr!("group")),
        ("permissions", tr!("permissions")),
    ]
}

/// What the grid can show under a name: key and title.
pub fn caption_kinds() -> [(&'static str, String); 8] {
    [
        ("none", tr!("none")),
        ("size", tr!("size")),
        ("date_modified", tr!("date-modified")),
        ("type", tr!("type")),
        ("mime_type", tr!("mime-type")),
        ("permissions", tr!("permissions")),
        ("owner", tr!("owner")),
        ("group", tr!("group")),
    ]
}

/// The extension of `name`, if it looks like one: after a dot that is not
/// the first character, short, alphanumeric and not a bare number, so
/// `libfoo.so.6` and `page.1` keep their description. Compound archive
/// suffixes keep their `tar`.
fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty()
        || ext.len() > 8
        || !ext.chars().all(char::is_alphanumeric)
        || !ext.chars().any(char::is_alphabetic)
    {
        return None;
    }
    let ext = ext.to_lowercase();
    match stem.rsplit_once('.') {
        Some((_, "tar")) => Some(format!("tar.{ext}")),
        _ => Some(ext),
    }
}

/// `folder` as a list says where an item is: from `~` within the home
/// folder.
pub fn folder_shown(folder: &Path) -> String {
    let home = meridian_dirs::home();
    match folder.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => folder.display().to_string(),
    }
}

pub fn mime_description(mime: &str) -> String {
    if let Some(sub) = mime.strip_prefix("image/") {
        return format!("{} {}", sub.to_uppercase(), tr!("image"));
    }
    if let Some(sub) = mime.strip_prefix("video/") {
        return format!("{} {}", sub.to_uppercase(), tr!("video"));
    }
    if let Some(sub) = mime.strip_prefix("audio/") {
        return format!("{} {}", sub.to_uppercase(), tr!("audio"));
    }
    match mime {
        "inode/directory" => tr!("folder"),
        "text/plain" => tr!("plain-text"),
        "text/markdown" => tr!("markdown-document"),
        "text/html" => tr!("html-document"),
        "text/x-rust" => tr!("rust-source"),
        "text/x-python" => tr!("python-script"),
        "application/pdf" => tr!("pdf-document"),
        "application/zip" => tr!("zip-archive"),
        "application/x-tar" => tr!("tar-archive"),
        "application/x-compressed-tar" => tr!("gzip-tar-archive"),
        "application/x-xz-compressed-tar" => tr!("xz-tar-archive"),
        "application/x-zstd-compressed-tar" => tr!("zstandard-tar-archive"),
        "application/x-7z-compressed" => tr!("n-7-zip-archive"),
        "application/vnd.appimage" => tr!("appimage"),
        "application/x-executable" | "application/x-pie-executable" => tr!("program"),
        "application/x-desktop" => tr!("desktop-entry"),
        "application/json" => tr!("json-document"),
        "application/toml" => tr!("toml-document"),
        "application/octet-stream" => tr!("binary-file"),
        other => other.to_owned(),
    }
}

fn decimal_unit(step: usize) -> String {
    match step {
        0 => tr!("unit-bytes"),
        1 => tr!("unit-kb"),
        2 => tr!("unit-mb"),
        3 => tr!("unit-gb"),
        4 => tr!("unit-tb"),
        _ => tr!("unit-pb"),
    }
}

fn binary_unit(step: usize) -> String {
    match step {
        0 => tr!("unit-bytes"),
        1 => tr!("unit-kib"),
        2 => tr!("unit-mib"),
        3 => tr!("unit-gib"),
        4 => tr!("unit-tib"),
        _ => tr!("unit-pib"),
    }
}

pub fn format_size(bytes: u64, units: SizeUnits) -> String {
    const MAX_STEP: usize = 5;
    let base = match units {
        SizeUnits::Decimal => 1000.0,
        SizeUnits::Binary => 1024.0,
    };
    if bytes < base as u64 {
        return format!("{bytes} {}", tr!("unit-bytes"));
    }
    let mut val = bytes as f64;
    let mut step = 0usize;
    while val >= base && step < MAX_STEP {
        val /= base;
        step += 1;
    }
    let unit = match units {
        SizeUnits::Decimal => decimal_unit(step),
        SizeUnits::Binary => binary_unit(step),
    };
    if val >= 100.0 {
        format!("{val:.0} {unit}")
    } else if val >= 10.0 {
        format!("{val:.1} {unit}")
    } else {
        format!("{val:.2} {unit}")
    }
}

pub fn format_item_count(count: usize) -> String {
    tr!("count-item", count = count)
}

pub fn full_date(ts: &Timestamp, clock_24h: bool) -> String {
    let zoned = ts.to_zoned_datetime(TimeZone::system());
    let fmt = if clock_24h {
        "%Y-%m-%d, %H:%M"
    } else {
        "%Y-%m-%d, %-I:%M %p"
    };
    zoned.strftime(fmt).to_string()
}

pub fn relative_date(ts: &Timestamp, clock_24h: bool) -> String {
    use std::cell::RefCell;

    struct TodayCache {
        at: Instant,
        tz: TimeZone,
        today: jiff::civil::Date,
        yesterday: Option<jiff::civil::Date>,
    }

    thread_local! {
        static TODAY: RefCell<Option<TodayCache>> = const { RefCell::new(None) };
    }

    let (tz, today, yesterday) = TODAY.with(|cell| {
        let now_inst = Instant::now();
        let mut slot = cell.borrow_mut();
        let fresh = slot
            .as_ref()
            .is_some_and(|c| now_inst.saturating_duration_since(c.at) < Duration::from_secs(1));
        if !fresh {
            let tz = TimeZone::system();
            let today = Timestamp::now().to_zoned_datetime(tz.clone()).date();
            let yesterday = today.yesterday().ok();
            *slot = Some(TodayCache {
                at: now_inst,
                tz,
                today,
                yesterday,
            });
        }
        let c = slot.as_ref().expect("today populated");
        (c.tz.clone(), c.today, c.yesterday)
    });

    let then = ts.to_zoned_datetime(tz);
    let date = then.date();
    if date == today {
        let fmt = if clock_24h { "%H:%M" } else { "%-I:%M %p" };
        return then.strftime(fmt).to_string();
    }
    if yesterday == Some(date) {
        return tr!("yesterday");
    }
    if date.year() == today.year() {
        return then.strftime("%b %-d").to_string();
    }
    then.strftime("%b %-d, %Y").to_string()
}

pub fn format_permissions(mode: u32, is_dir: bool, is_symlink: bool) -> String {
    let lead = if is_symlink {
        'l'
    } else if is_dir {
        'd'
    } else {
        '-'
    };
    let bit = |mask: u32, ch: char| if mode & mask != 0 { ch } else { '-' };
    format!(
        "{lead}{}{}{}{}{}{}{}{}{}",
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        bit(0o100, 'x'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        bit(0o010, 'x'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        bit(0o001, 'x'),
    )
}

/// The bits of one class (owner, group, others) each access level of a file
/// gives: none, read only, read and write.
pub const FILE_LEVELS: [u32; 3] = [0, 4, 6];

/// The same for a folder: none, list files only, access files, create and
/// delete files.
pub const DIR_LEVELS: [u32; 4] = [0, 4, 5, 7];

/// Which of its levels the class of `mode` at `shift` (6 owner, 3 group, 0
/// others) has; for bits no level gives, the nearest one under them.
pub fn access_level(mode: u32, shift: u32, is_dir: bool) -> usize {
    let bits = (mode >> shift) & 7;
    if is_dir {
        match (bits & 4 != 0, bits & 2 != 0, bits & 1 != 0) {
            (false, _, _) => 0,
            (true, false, false) => 1,
            (true, false, true) => 2,
            (true, true, _) => 3,
        }
    } else {
        match bits & 6 {
            0 => 0,
            4 => 1,
            _ => 2,
        }
    }
}

/// `mode` with the class at `shift` given `level`. A file keeps that
/// class's execute bit, which the levels say nothing of.
pub fn with_access_level(mode: u32, shift: u32, level: usize, is_dir: bool) -> u32 {
    let class = (mode >> shift) & 7;
    let bits = if is_dir {
        DIR_LEVELS[level.min(DIR_LEVELS.len() - 1)]
    } else {
        FILE_LEVELS[level.min(FILE_LEVELS.len() - 1)] | (class & 1)
    };
    (mode & !(7 << shift)) | (bits << shift)
}

static USER_NAMES: LazyLock<Mutex<HashMap<u32, Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static GROUP_NAMES: LazyLock<Mutex<HashMap<u32, Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const ID_LOOKUP_MAX_BUF: usize = 64 * 1024;

pub fn username(uid: u32) -> Option<String> {
    if let Some(cached) = USER_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&uid)
    {
        return cached.clone();
    }
    let mut size = 1024usize;
    let found = loop {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::zeroed();
        let mut buf = vec![0u8; size];
        let mut result = std::ptr::null_mut();
        #[expect(unsafe_code, reason = "getpwuid_r is only reached through libc")]
        // SAFETY: libc::getpwuid_r writes into our stack-allocated passwd and buffer.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &raw mut result,
            )
        };
        if rc == libc::ERANGE && size < ID_LOOKUP_MAX_BUF {
            size *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            break None;
        }
        #[expect(unsafe_code, reason = "reading passwd initialized by getpwuid_r")]
        // SAFETY: rc == 0 and result is non-null, so pwd is initialized and pw_name lives in buf.
        let pwd = unsafe { pwd.assume_init() };
        if pwd.pw_name.is_null() {
            break None;
        }
        #[expect(unsafe_code, reason = "reading pw_name C string from getpwuid_r")]
        // SAFETY: pw_name is a valid NUL-terminated C string inside buf.
        break Some(
            unsafe { CStr::from_ptr(pwd.pw_name) }
                .to_string_lossy()
                .into_owned(),
        );
    };
    USER_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(uid, found.clone());
    found
}

pub fn groupname(gid: u32) -> Option<String> {
    if let Some(cached) = GROUP_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&gid)
    {
        return cached.clone();
    }
    let mut size = 1024usize;
    let found = loop {
        let mut grp = std::mem::MaybeUninit::<libc::group>::zeroed();
        let mut buf = vec![0u8; size];
        let mut result = std::ptr::null_mut();
        #[expect(unsafe_code, reason = "getgrgid_r is only reached through libc")]
        // SAFETY: libc::getgrgid_r writes into our stack-allocated group and buffer.
        let rc = unsafe {
            libc::getgrgid_r(
                gid,
                grp.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &raw mut result,
            )
        };
        if rc == libc::ERANGE && size < ID_LOOKUP_MAX_BUF {
            size *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            break None;
        }
        #[expect(unsafe_code, reason = "reading group initialized by getgrgid_r")]
        // SAFETY: rc == 0 and result is non-null, so grp is initialized and gr_name lives in buf.
        let grp = unsafe { grp.assume_init() };
        if grp.gr_name.is_null() {
            break None;
        }
        #[expect(unsafe_code, reason = "reading gr_name C string from getgrgid_r")]
        // SAFETY: gr_name is a valid NUL-terminated C string inside buf.
        break Some(
            unsafe { CStr::from_ptr(grp.gr_name) }
                .to_string_lossy()
                .into_owned(),
        );
    };
    GROUP_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(gid, found.clone());
    found
}

/// Natural case-insensitive comparison so `file2` comes before `file10`.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        let (ac, bc) = (ab[i], bb[j]);
        if ac.is_ascii_digit() && bc.is_ascii_digit() {
            let a0 = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let b0 = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let an = &ab[a0..i];
            let bn = &bb[b0..j];
            let at = an
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |p| &an[p..]);
            let bt = bn
                .iter()
                .position(|&c| c != b'0')
                .map_or(&[][..], |p| &bn[p..]);
            let ord = at
                .len()
                .cmp(&bt.len())
                .then_with(|| at.cmp(bt))
                .then_with(|| an.len().cmp(&bn.len()));
            if ord != Ordering::Equal {
                return ord;
            }
        } else if ac.is_ascii() && bc.is_ascii() {
            let ord = ac.to_ascii_lowercase().cmp(&bc.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        } else {
            let ach = a[i..].chars().next().unwrap_or_default();
            let bch = b[j..].chars().next().unwrap_or_default();
            let ord = ach.to_lowercase().cmp(bch.to_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += ach.len_utf8();
            j += bch.len_utf8();
        }
    }
    if i < ab.len() {
        Ordering::Greater
    } else if j < bb.len() {
        Ordering::Less
    } else {
        a.cmp(b)
    }
}

pub fn cmp_entries(
    a: &FileEntry,
    b: &FileEntry,
    key: SortKey,
    reversed: bool,
    folders_first: bool,
) -> Ordering {
    if folders_first && a.is_dir != b.is_dir {
        return if a.is_dir {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let ord = match key {
        SortKey::Name => natural_cmp(&a.display_name, &b.display_name),
        SortKey::Size => a
            .size
            .cmp(&b.size)
            .then_with(|| natural_cmp(&a.display_name, &b.display_name)),
        SortKey::Type => a
            .type_description()
            .cmp(&b.type_description())
            .then_with(|| natural_cmp(&a.display_name, &b.display_name)),
        SortKey::Modified => a
            .modified
            .cmp(&b.modified)
            .then_with(|| natural_cmp(&a.display_name, &b.display_name)),
        SortKey::Trashed => a
            .trash_deleted
            .cmp(&b.trash_deleted)
            .then_with(|| natural_cmp(&a.display_name, &b.display_name)),
    };
    let ord = if reversed { ord.reverse() } else { ord };
    ord.then_with(|| a.path.cmp(&b.path))
}

pub(crate) fn precompute_type_descriptions(entries: &[FileEntry]) -> Vec<String> {
    let folder = tr!("folder");
    let broken = tr!("broken-link");
    let mut cache: HashMap<&str, String> = HashMap::new();
    entries
        .iter()
        .map(|entry| {
            if entry.is_dir {
                folder.clone()
            } else if entry.is_broken_symlink {
                broken.clone()
            } else {
                cache
                    .entry(entry.mime_type.as_str())
                    .or_insert_with(|| mime_description(&entry.mime_type))
                    .clone()
            }
        })
        .collect()
}

pub(crate) fn apply_permutation<T>(slice: &mut [T], order: &[usize]) {
    let mut placed = vec![false; order.len()];
    for start in 0..order.len() {
        if placed[start] || order[start] == start {
            placed[start] = true;
            continue;
        }
        let mut cur = start;
        while !placed[cur] {
            placed[cur] = true;
            let next = order[cur];
            if !placed[next] {
                slice.swap(cur, next);
            }
            cur = next;
        }
    }
}

fn cmp_type_precomputed(
    a: &FileEntry,
    a_type: &str,
    b: &FileEntry,
    b_type: &str,
    reversed: bool,
    folders_first: bool,
) -> Ordering {
    if folders_first && a.is_dir != b.is_dir {
        return if a.is_dir {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let ord = a_type
        .cmp(b_type)
        .then_with(|| natural_cmp(&a.display_name, &b.display_name));
    let ord = if reversed { ord.reverse() } else { ord };
    ord.then_with(|| a.path.cmp(&b.path))
}

pub fn sort_entries(entries: &mut [FileEntry], key: SortKey, reversed: bool, folders_first: bool) {
    if key != SortKey::Type || entries.len() < 2 {
        entries.sort_unstable_by(|a, b| cmp_entries(a, b, key, reversed, folders_first));
        return;
    }
    let types = precompute_type_descriptions(entries);
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_unstable_by(|&ia, &ib| {
        cmp_type_precomputed(
            &entries[ia],
            &types[ia],
            &entries[ib],
            &types[ib],
            reversed,
            folders_first,
        )
    });
    apply_permutation(entries, &order);
}

/// Merges `incoming` into an already-sorted `target` in `O(N + B)` time,
/// avoiding repeated full-list sorts during streaming directory loads.
pub fn merge_sorted_entries(
    target: &mut Vec<FileEntry>,
    incoming: Vec<FileEntry>,
    key: SortKey,
    reversed: bool,
    folders_first: bool,
) {
    if incoming.is_empty() {
        return;
    }
    if key == SortKey::Type {
        merge_sorted_by_type(target, incoming, reversed, folders_first);
    } else {
        merge_sorted_direct(target, incoming, key, reversed, folders_first);
    }
}

fn merge_two_sorted(
    target: &mut Vec<FileEntry>,
    suffix: Vec<FileEntry>,
    incoming: Vec<FileEntry>,
    mut le: impl FnMut(&FileEntry, usize, &FileEntry, usize) -> bool,
) {
    target.reserve(suffix.len() + incoming.len());
    let (mut si, mut ii) = (0usize, 0usize);
    let mut suffix_iter = suffix.into_iter();
    let mut incoming_iter = incoming.into_iter();
    let mut next_s = suffix_iter.next();
    let mut next_i = incoming_iter.next();
    while let (Some(se), Some(ie)) = (next_s.as_ref(), next_i.as_ref()) {
        if le(se, si, ie, ii) {
            target.push(next_s.take().expect("checked Some"));
            si += 1;
            next_s = suffix_iter.next();
        } else {
            target.push(next_i.take().expect("checked Some"));
            ii += 1;
            next_i = incoming_iter.next();
        }
    }
    if let Some(se) = next_s {
        target.push(se);
        target.extend(suffix_iter);
    }
    if let Some(ie) = next_i {
        target.push(ie);
        target.extend(incoming_iter);
    }
}

fn merge_sorted_direct(
    target: &mut Vec<FileEntry>,
    mut incoming: Vec<FileEntry>,
    key: SortKey,
    reversed: bool,
    folders_first: bool,
) {
    if !incoming
        .windows(2)
        .all(|w| cmp_entries(&w[0], &w[1], key, reversed, folders_first) != Ordering::Greater)
    {
        incoming.sort_unstable_by(|a, b| cmp_entries(a, b, key, reversed, folders_first));
    }
    if target.is_empty() {
        *target = incoming;
        return;
    }
    if let Some(last) = target.last()
        && cmp_entries(last, &incoming[0], key, reversed, folders_first) != Ordering::Greater
    {
        target.extend(incoming);
        return;
    }
    let split = target.partition_point(|e| {
        cmp_entries(e, &incoming[0], key, reversed, folders_first) != Ordering::Greater
    });
    let suffix: Vec<FileEntry> = target.drain(split..).collect();
    merge_two_sorted(target, suffix, incoming, |se, _, ie, _| {
        cmp_entries(se, ie, key, reversed, folders_first) != Ordering::Greater
    });
}

fn merge_sorted_by_type(
    target: &mut Vec<FileEntry>,
    mut incoming: Vec<FileEntry>,
    reversed: bool,
    folders_first: bool,
) {
    let mut incoming_types = precompute_type_descriptions(&incoming);
    let already_sorted = (1..incoming.len()).all(|i| {
        cmp_type_precomputed(
            &incoming[i - 1],
            &incoming_types[i - 1],
            &incoming[i],
            &incoming_types[i],
            reversed,
            folders_first,
        ) != Ordering::Greater
    });
    if !already_sorted {
        let mut order: Vec<usize> = (0..incoming.len()).collect();
        order.sort_unstable_by(|&ia, &ib| {
            cmp_type_precomputed(
                &incoming[ia],
                &incoming_types[ia],
                &incoming[ib],
                &incoming_types[ib],
                reversed,
                folders_first,
            )
        });
        apply_permutation(&mut incoming, &order);
        apply_permutation(&mut incoming_types, &order);
    }
    if target.is_empty() {
        *target = incoming;
        return;
    }
    let first_type = &incoming_types[0];
    if let Some(last) = target.last()
        && cmp_type_precomputed(
            last,
            &last.type_description(),
            &incoming[0],
            first_type,
            reversed,
            folders_first,
        ) != Ordering::Greater
    {
        target.extend(incoming);
        return;
    }
    let split = target.partition_point(|e| {
        cmp_type_precomputed(
            e,
            &e.type_description(),
            &incoming[0],
            first_type,
            reversed,
            folders_first,
        ) != Ordering::Greater
    });
    let suffix: Vec<FileEntry> = target.drain(split..).collect();
    let suffix_types = precompute_type_descriptions(&suffix);
    merge_two_sorted(target, suffix, incoming, |se, si, ie, ii| {
        cmp_type_precomputed(
            se,
            &suffix_types[si],
            ie,
            &incoming_types[ii],
            reversed,
            folders_first,
        ) != Ordering::Greater
    });
}

/// Find an executable in `PATH`.
pub fn find_program_in_path(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.is_absolute() {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(name);
        if is_executable_file(&full) {
            return Some(full);
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

/// Open a local file with its default application without blocking the UI thread.
pub fn open_with_default_async(
    path: PathBuf,
    known_mime: String,
    on_error: impl FnOnce(String) + 'static,
) {
    let target = Target::Path(path.clone());
    meridian_loop::Task::start(async move {
        let resolved = blocking::unblock(move || {
            let db = mime_db();
            let mime = if known_mime.is_empty() {
                db.guess_file(&path)
            } else {
                known_mime
            };
            let (all_apps, assoc) = load_apps();
            let app = assoc.default_for(&mime, &all_apps, &db)?.clone();
            let term = terminal::preferred(&all_apps, &[]).cloned();
            Some((app, term))
        })
        .await;
        let Some((app, term)) = resolved else {
            on_error(tr!("no-application-is-installed-to-open"));
            return;
        };
        let opts = Launch {
            terminal: term.as_ref(),
            ..Launch::default()
        };
        if let Err(err) = launch(&app, &[target], &opts).await {
            tracing::warn!("failed to open with {}: {err}", app.id());
        }
    })
    .detach();
}

/// Open a local file with its default application.
pub fn open_with_default(path: &Path) -> Result<(), String> {
    let db = mime_db();
    let mime = db.guess_file(path);
    let (all_apps, assoc) = load_apps();
    let Some(app) = assoc.default_for(&mime, &all_apps, &db) else {
        return Err(tr!("no-application-is-installed-to-open"));
    };
    let app = app.clone();
    let term = terminal::preferred(&all_apps, &[]).cloned();
    let target = Target::Path(path.to_path_buf());
    meridian_loop::Task::start(async move {
        let opts = Launch {
            terminal: term.as_ref(),
            ..Launch::default()
        };
        if let Err(err) = launch(&app, &[target], &opts).await {
            tracing::warn!("failed to open with {}: {err}", app.id());
        }
    })
    .detach();
    Ok(())
}

/// Open files with a specific desktop entry.
pub fn open_with_entry(app: DesktopEntry, paths: Vec<PathBuf>) {
    let targets: Vec<Target> = paths.into_iter().map(Target::Path).collect();
    meridian_loop::Task::start(async move {
        let term = blocking::unblock(|| {
            let (all_apps, _) = load_apps();
            terminal::preferred(&all_apps, &[]).cloned()
        })
        .await;
        let opts = Launch {
            terminal: term.as_ref(),
            ..Launch::default()
        };
        if let Err(err) = launch(&app, &targets, &opts).await {
            tracing::warn!("failed to launch {}: {err}", app.id());
        }
    })
    .detach();
}

/// Execute a local binary/AppImage directly, or launch a `.desktop` entry.
pub fn run_program(path: &Path) -> Result<(), String> {
    if !crate::disks::is_local_path(path) {
        return Err(tr!("cannot-run-remote-program"));
    }
    if path.extension().is_some_and(|e| e == "desktop") {
        let id = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(entry) = DesktopEntry::load(id, path)
            && entry.kind().as_deref() == Some("Application")
        {
            open_with_entry(entry, Vec::new());
            return Ok(());
        }
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("/"));
    std::process::Command::new(path)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The command line the launcher at `path` starts, if it is one.
pub fn launcher_command(path: &Path) -> Option<String> {
    let id = path.file_name()?.to_string_lossy().into_owned();
    DesktopEntry::load(id, path)
        .filter(|entry| entry.kind().as_deref() == Some("Application"))?
        .exec()
}

/// Make a file executable for every class that can read it.
pub fn mark_executable(path: &Path) -> std::io::Result<()> {
    let meta = fs::metadata(path)?;
    let mode = meta.permissions().mode();
    let add = ((mode & 0o444) >> 2) | 0o100;
    fs::set_permissions(path, fs::Permissions::from_mode(mode | add))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sorting_orders_numbers_numerically() {
        let mut names = vec!["file10.txt", "file2.txt", "File1.txt", "file20.txt"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            ["File1.txt", "file2.txt", "file10.txt", "file20.txt"]
        );
    }

    #[test]
    fn size_formatting_respects_decimal_and_binary() {
        assert_eq!(format_size(500, SizeUnits::Decimal), "500 B");
        assert_eq!(format_size(1500, SizeUnits::Decimal), "1.50 kB");
        assert_eq!(format_size(2_500_000, SizeUnits::Decimal), "2.50 MB");
        assert_eq!(format_size(1024, SizeUnits::Binary), "1.00 KiB");
        assert_eq!(format_size(1024 * 1024, SizeUnits::Binary), "1.00 MiB");
        assert_eq!(format_size(1024_u64.pow(5), SizeUnits::Binary), "1.00 PiB");
    }

    #[test]
    fn a_type_is_a_word_from_the_name_where_it_has_an_extension() {
        assert_eq!(extension("Report.PDF").as_deref(), Some("pdf"));
        assert_eq!(extension("backup.tar.gz").as_deref(), Some("tar.gz"));
        assert_eq!(extension(".bashrc"), None, "a dot first");
        assert_eq!(extension("libfoo.so.6"), None, "a bare number");
        assert_eq!(extension("notes.longer-than"), None);
        assert_eq!(extension("photo.jpeg2000x"), None, "past eight");
        assert_eq!(extension("Makefile"), None);
    }

    #[test]
    fn a_folder_in_the_home_folder_is_shown_from_the_tilde() {
        let home = meridian_dirs::home();
        assert_eq!(folder_shown(&home), "~");
        assert_eq!(folder_shown(&home.join("Music/Live")), "~/Music/Live");
        assert_eq!(folder_shown(Path::new("/usr/share")), "/usr/share");
    }

    #[test]
    fn an_access_level_reads_back_as_it_was_set() {
        for shift in [6, 3, 0] {
            for level in 0..FILE_LEVELS.len() {
                let mode = with_access_level(0o751, shift, level, false);
                assert_eq!(access_level(mode, shift, false), level);
            }
            for level in 0..DIR_LEVELS.len() {
                let mode = with_access_level(0o751, shift, level, true);
                assert_eq!(access_level(mode, shift, true), level);
            }
        }
    }

    #[test]
    fn a_file_keeps_its_execute_bits_and_other_classes_through_a_level() {
        assert_eq!(with_access_level(0o755, 3, 0, false), 0o715);
        assert_eq!(with_access_level(0o644, 0, 2, false), 0o646);
        assert_eq!(with_access_level(0o700, 6, 1, true), 0o400);
        assert_eq!(access_level(0o300, 6, true), 0, "writing without reading");
        assert_eq!(access_level(0o600, 6, true), 3);
    }

    #[test]
    fn permissions_string_matches_unix_format() {
        assert_eq!(format_permissions(0o755, true, false), "drwxr-xr-x");
        assert_eq!(format_permissions(0o644, false, false), "-rw-r--r--");
        assert_eq!(format_permissions(0o777, false, true), "lrwxrwxrwx");
    }

    #[test]
    fn pre_epoch_system_time_converts_without_error() {
        let pre = SystemTime::UNIX_EPOCH - Duration::new(1, 500_000_000);
        let ts = system_time_to_timestamp(pre).expect("pre-epoch timestamp");
        assert_eq!(ts.as_second(), -1);
        assert_eq!(ts.subsec_nanosecond(), -500_000_000);
    }

    #[test]
    fn with_access_level_clamps_out_of_bounds_level() {
        assert_eq!(
            with_access_level(0o600, 6, 99, false),
            with_access_level(0o600, 6, FILE_LEVELS.len() - 1, false)
        );
        assert_eq!(
            with_access_level(0o700, 6, 99, true),
            with_access_level(0o700, 6, DIR_LEVELS.len() - 1, true)
        );
    }

    #[test]
    fn full_and_relative_dates_follow_clock_format() {
        let tz = TimeZone::system();
        let today = Timestamp::now().to_zoned_datetime(tz.clone()).date();
        let afternoon = tz
            .to_ambiguous_zoned_datetime(today.at(14, 35, 0, 0))
            .compatible()
            .expect("local afternoon timestamp")
            .timestamp();

        assert!(full_date(&afternoon, true).ends_with(", 14:35"));
        assert!(full_date(&afternoon, false).ends_with(", 2:35 PM"));
        assert_eq!(relative_date(&afternoon, true), "14:35");
        assert_eq!(relative_date(&afternoon, false), "2:35 PM");
    }

    #[test]
    fn merge_sorted_entries_matches_single_pass_sort_across_all_keys_and_batches() {
        let make = |name: &str, is_dir: bool, size: u64, mime: &str, sec: i64| FileEntry {
            path: PathBuf::from(format!("/tmp/merge/{name}")),
            name: name.to_owned(),
            display_name: name.to_owned(),
            is_dir,
            size,
            mime_type: mime.to_owned(),
            modified: Some(Timestamp::from_second(sec).unwrap()),
            trash_deleted: Some(Timestamp::from_second(sec + 5).unwrap()),
            ..FileEntry::default()
        };
        let all = vec![
            make("file10.txt", false, 300, "text/plain", 500),
            make("dir_b", true, 0, "inode/directory", 200),
            make("file2.png", false, 150, "image/png", 900),
            make("dir_a", true, 0, "inode/directory", 800),
            make("archive.tar", false, 150, "application/x-tar", 100),
            make("file1.txt", false, 999, "text/plain", 400),
            make("notes.md", false, 20, "text/markdown", 700),
            make("dir_c", true, 0, "inode/directory", 300),
        ];

        for key in [
            SortKey::Name,
            SortKey::Size,
            SortKey::Type,
            SortKey::Modified,
            SortKey::Trashed,
        ] {
            for reversed in [false, true] {
                for folders_first in [false, true] {
                    let mut expected = all.clone();
                    sort_entries(&mut expected, key, reversed, folders_first);

                    // Pre-sorted batches (streaming worker path)
                    let mut streamed = Vec::new();
                    for chunk in all.chunks(3) {
                        let mut batch = chunk.to_vec();
                        sort_entries(&mut batch, key, reversed, folders_first);
                        merge_sorted_entries(&mut streamed, batch, key, reversed, folders_first);
                    }
                    let got_names: Vec<&str> = streamed.iter().map(|e| e.name.as_str()).collect();
                    let exp_names: Vec<&str> = expected.iter().map(|e| e.name.as_str()).collect();
                    assert_eq!(
                        got_names, exp_names,
                        "pre-sorted merge mismatch for {key:?} rev={reversed} ff={folders_first}"
                    );

                    // Unsorted incoming batches (fallback path, e.g. mid-stream sort change)
                    let mut unsorted_merged = Vec::new();
                    for chunk in all.chunks(3) {
                        merge_sorted_entries(
                            &mut unsorted_merged,
                            chunk.to_vec(),
                            key,
                            reversed,
                            folders_first,
                        );
                    }
                    let unsorted_names: Vec<&str> =
                        unsorted_merged.iter().map(|e| e.name.as_str()).collect();
                    assert_eq!(
                        unsorted_names, exp_names,
                        "unsorted merge mismatch for {key:?} rev={reversed} ff={folders_first}"
                    );
                }
            }
        }
    }
}
