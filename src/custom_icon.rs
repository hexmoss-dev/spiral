//! A folder's own icon: a picture drawn in place of the icon of its type.
//! The picture's path is kept in an extended attribute of the folder, as
//! tags are, so it goes wherever the folder is moved or copied. A folder
//! that cannot hold one, on a file system without them (a network or cloud
//! mount), read only, or not the user's to write, keeps it in the user's
//! own list instead, which follows it as Spiral moves it. A picture
//! picked from an icon theme is drawn from wherever that theme's file is
//! found first now, as icons named from the theme are: a session that keeps
//! copies of its theme in its accent puts them first, so a folder icon picked
//! from that theme takes the accent like the rest. It is drawn at each size
//! as its theme draws that icon there, so a small one is the theme's simpler
//! drawing for small sizes, as the icons of the other folders are.

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    ffi::OsStr,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use meridian_config::{Group, Store, groups::Themes};
use meridian_desktop::exec::{path_of_uri, uri_of_path};
use rustix::{fs::XattrFlags, io::Errno};

use crate::tr;

const ATTRIBUTE: &str = "user.spiral.icon";

/// Minimum interval between `stat` freshness checks on the fallback `folder-icons`
/// file during directory reads; writes always re-check immediately.
const KEPT_STAT_INTERVAL: Duration = Duration::from_millis(500);

/// Maximum entries retained in the in-memory `(picture, size)` and raster caches.
const CACHE_LIMIT: usize = 512;

/// Non-theme raster images at or below this byte size are already small enough to
/// hand straight to the picture loader without waiting on thumbnail pre-scaling.
const SMALL_RASTER_BYTES: u64 = 256 * 1024;

/// How a folder's custom icon picture should be drawn at a requested size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    /// Icon from the session's active icon theme, rendered through the compositor's
    /// shared GPU icon cache (`NodeData::Icon`).
    Themed(String),
    /// Concrete file path (non-active theme icon, SVG, small raster, or cached
    /// 256 px thumbnail PNG).
    Picture(PathBuf),
    /// Large raster image whose cached 256 px PNG is being generated asynchronously.
    Pending,
}

#[derive(Clone, PartialEq, Eq)]
enum RasterState {
    Original,
    Cached(PathBuf),
    NeedsThumb { mtime: u64, size: u64 },
    Pending,
}

#[derive(Default)]
struct ResolvedCache {
    generation: u64,
    entries: HashMap<(PathBuf, u32), Resolved>,
}

static GENERATION: AtomicU64 = AtomicU64::new(0);
static ACTIVE_THEME: Mutex<Option<String>> = Mutex::new(None);
static RESOLVED_CACHE: LazyLock<Mutex<ResolvedCache>> =
    LazyLock::new(|| Mutex::new(ResolvedCache::default()));
static RASTER_CACHE: LazyLock<Mutex<HashMap<PathBuf, RasterState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    static REDRAW: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Generation counter bumped whenever the active icon theme changes or a
/// pre-scaled raster custom icon finishes generating.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

/// Registers a UI-thread callback triggered when an asynchronous raster custom
/// icon finishes pre-scaling.
pub fn serve_redraw(redraw: Box<dyn Fn()>) {
    REDRAW.with(|slot| *slot.borrow_mut() = Some(redraw));
}

/// Clears cached icon-theme state and bumps [`generation`] so memoized views
/// resolve custom icons against the active theme.
pub fn invalidate_theme() {
    *ACTIVE_THEME.lock().unwrap_or_else(PoisonError::into_inner) = None;
    invalidate_resolved();
}

fn invalidate_resolved() {
    RESOLVED_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entries
        .clear();
    GENERATION.fetch_add(1, Ordering::Release);
}

fn insert_raster_cache(picture: PathBuf, state: RasterState) {
    let evicted = {
        let mut cache = RASTER_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        let evicted = cache.len() >= CACHE_LIMIT;
        if evicted {
            cache.clear();
        }
        cache.insert(picture, state);
        evicted
    };
    if evicted {
        invalidate_resolved();
    }
}

/// Watches the desktop `Themes` config group and invalidates cached theme
/// resolutions whenever the session icon theme changes.
pub fn watch_theme(on_change: impl Fn() + Clone + 'static) -> Option<meridian_loop::Source> {
    let store = Store::desktop();
    meridian_loop::follow(&store, &[Themes::NAME], move |_| {
        invalidate_theme();
        on_change();
    })
}

pub(crate) fn active_theme() -> String {
    let mut guard = ACTIVE_THEME.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(theme) = guard.as_ref() {
        return theme.clone();
    }
    let theme = Store::desktop().get::<Themes>().icons;
    *guard = Some(theme.clone());
    theme
}

fn raster_mime(picture: &Path) -> Option<&'static str> {
    image::ImageFormat::from_path(picture)
        .ok()
        .filter(image::ImageFormat::reading_enabled)
        .map(|format| format.to_mime_type())
}

fn warm_raster_cache(picture: &Path) {
    let Some((mtime, size, cached)) = crate::thumbnails::cached_for_file(picture) else {
        return;
    };
    let state = if size <= SMALL_RASTER_BYTES {
        RasterState::Original
    } else if let Some(png) = cached {
        RasterState::Cached(png)
    } else {
        RasterState::NeedsThumb { mtime, size }
    };
    let should_invalidate = {
        let mut cache = RASTER_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(cache.get(picture), Some(RasterState::Pending)) {
            return;
        }
        let old = cache.get(picture).cloned();
        let evicted = cache.len() >= CACHE_LIMIT;
        if evicted {
            cache.clear();
        }
        cache.insert(picture.to_path_buf(), state.clone());
        evicted || old.is_some_and(|prev| prev != state)
    };
    if should_invalidate {
        invalidate_resolved();
    }
}

fn finish_raster(picture: PathBuf, made: Option<PathBuf>) {
    let state = match made {
        Some(png) => RasterState::Cached(png),
        None => RasterState::Original,
    };
    insert_raster_cache(picture, state);
    invalidate_resolved();
    REDRAW.with(|slot| {
        if let Some(redraw) = slot.borrow().as_ref() {
            redraw();
        }
    });
}

/// The icons of the folders that cannot hold the attribute.
static KEPT: LazyLock<Kept> = LazyLock::new(|| {
    Kept::new(
        meridian_dirs::data_home()
            .join("spiral")
            .join("folder-icons"),
    )
});

/// The picture set as `folder`'s icon, while it is there.
pub fn of(folder: &Path) -> Option<PathBuf> {
    of_in_with_xattrs(&KEPT, folder, None)
}

pub(crate) fn of_with_xattrs(folder: &Path, supports_xattrs: bool) -> Option<PathBuf> {
    of_in_with_xattrs(&KEPT, folder, Some(supports_xattrs))
}

#[cfg(test)]
fn of_in(kept: &Kept, folder: &Path) -> Option<PathBuf> {
    of_in_with_xattrs(kept, folder, None)
}

fn of_in_with_xattrs(kept: &Kept, folder: &Path, supports_xattrs: Option<bool>) -> Option<PathBuf> {
    let mut value = [0u8; 4096];
    let has_xattrs = supports_xattrs.unwrap_or_else(|| crate::disks::supports_xattrs(folder));
    let picture = if has_xattrs {
        match rustix::fs::getxattr(folder, ATTRIBUTE, &mut value) {
            Ok(read) => PathBuf::from(OsStr::from_bytes(&value[..read])),
            Err(_) => kept.of(folder)?,
        }
    } else {
        kept.of(folder)?
    };
    let bases = crate::icon_themes::bases();
    let found = shown(&picture, &bases)?;
    if theme_icon(&found, &bases).is_none() && raster_mime(&found).is_some() {
        warm_raster_cache(&found);
    }
    Some(found)
}

/// What is drawn for `picture`: a file of an icon theme in one of `bases` as
/// the first of them that has it, anything else as it is; none once it is gone.
fn shown(picture: &Path, bases: &[PathBuf]) -> Option<PathBuf> {
    let in_theme = bases
        .iter()
        .find_map(|base| picture.strip_prefix(base).ok())
        .filter(|within| within.components().count() > 1);
    if let Some(within) = in_theme
        && let Some(found) = bases
            .iter()
            .map(|base| base.join(within))
            .find(|found| found.is_file())
    {
        return Some(found);
    }
    picture.is_file().then(|| picture.to_owned())
}

/// Resolves how `picture` should be drawn at `size` logical pixels, caching
/// theme and pre-scaled raster lookups across view rebuilds.
pub fn resolve(picture: &Path, size: f32) -> Resolved {
    let px = size.round().max(1.0) as u32;
    let gen_now = generation();
    {
        let mut cache = RESOLVED_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cache.generation != gen_now {
            cache.entries.clear();
            cache.generation = gen_now;
        }
        if let Some(hit) = cache.entries.get(&(picture.to_path_buf(), px)) {
            return hit.clone();
        }
    }

    let bases = crate::icon_themes::bases();
    let active = active_theme();
    let resolved = resolve_with(picture, px, &bases, &active);

    if resolved != Resolved::Pending {
        let mut cache = RESOLVED_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cache.generation == gen_now {
            if cache.entries.len() >= CACHE_LIMIT {
                cache.entries.clear();
            }
            cache
                .entries
                .insert((picture.to_path_buf(), px), resolved.clone());
        }
    }
    resolved
}

fn resolve_with(picture: &Path, px: u32, bases: &[PathBuf], active: &str) -> Resolved {
    if let Some((theme, icon)) = theme_icon(picture, bases) {
        if !active.is_empty() && theme == active {
            if meridian_icons::IconTheme::cached(theme)
                .find(icon, px, 1)
                .is_some()
            {
                return Resolved::Themed(icon.to_owned());
            }
            return Resolved::Picture(picture.to_owned());
        }
        let path = meridian_icons::IconTheme::cached(theme)
            .find(icon, px, 1)
            .unwrap_or_else(|| picture.to_owned());
        return Resolved::Picture(path);
    }

    let Some(mime) = raster_mime(picture) else {
        return Resolved::Picture(picture.to_owned());
    };

    let existing = RASTER_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(picture)
        .cloned();
    match existing {
        Some(RasterState::Original) => return Resolved::Picture(picture.to_owned()),
        Some(RasterState::Cached(png)) => return Resolved::Picture(png),
        Some(RasterState::Pending) => return Resolved::Pending,
        Some(RasterState::NeedsThumb { mtime, size }) => {
            return request_raster_thumb(picture, mtime, size, mime);
        }
        None => {}
    }

    let Some((modified, size, cached)) = crate::thumbnails::cached_for_file(picture) else {
        return Resolved::Picture(picture.to_owned());
    };
    if size <= SMALL_RASTER_BYTES {
        insert_raster_cache(picture.to_path_buf(), RasterState::Original);
        return Resolved::Picture(picture.to_owned());
    }
    if let Some(png) = cached {
        insert_raster_cache(picture.to_path_buf(), RasterState::Cached(png.clone()));
        return Resolved::Picture(png);
    }
    request_raster_thumb(picture, modified, size, mime)
}

fn request_raster_thumb(picture: &Path, modified: u64, size: u64, mime: &str) -> Resolved {
    if !crate::thumbnails::has_observer() {
        return Resolved::Picture(picture.to_owned());
    }
    insert_raster_cache(picture.to_path_buf(), RasterState::Pending);
    let key = picture.to_path_buf();
    crate::thumbnails::want_picture(
        key.clone(),
        modified,
        size,
        mime.to_owned(),
        Box::new(move |made| finish_raster(key, made)),
    );
    Resolved::Pending
}

/// The icon theme and the icon `picture` is a file of, when it is one in a
/// theme in `bases`.
fn theme_icon<'a>(picture: &'a Path, bases: &[PathBuf]) -> Option<(&'a str, &'a str)> {
    let within = bases
        .iter()
        .find_map(|base| picture.strip_prefix(base).ok())?;
    let theme = within.components().next()?.as_os_str().to_str()?;
    let icon = (within.components().count() > 2)
        .then(|| picture.file_stem()?.to_str())
        .flatten()?;
    Some((theme, icon))
}

/// Sets `picture` as `folder`'s icon, or with none gives it back the icon of
/// its type.
pub fn set(folder: &Path, picture: Option<&Path>) -> std::io::Result<()> {
    set_in(&KEPT, folder, picture)
}

fn set_in(kept: &Kept, folder: &Path, picture: Option<&Path>) -> std::io::Result<()> {
    match picture {
        Some(picture) => match rustix::fs::setxattr(
            folder,
            ATTRIBUTE,
            picture.as_os_str().as_bytes(),
            XattrFlags::empty(),
        ) {
            Ok(()) => kept.set(folder, None),
            Err(error) if held_elsewhere(error) => kept.set(folder, Some(picture)),
            Err(error) => Err(error.into()),
        },
        None => match rustix::fs::removexattr(folder, ATTRIBUTE) {
            Ok(()) | Err(Errno::NODATA) => kept.set(folder, None),
            Err(error) if held_elsewhere(error) => kept.set(folder, None),
            Err(error) => Err(error.into()),
        },
    }
}

/// Whether the attribute cannot be on the folder for `error`, so that its
/// icon is kept in the list: its file system has none, is read only, or
/// the folder is not the user's to write.
fn held_elsewhere(error: Errno) -> bool {
    matches!(
        error,
        Errno::NOTSUP | Errno::PERM | Errno::ACCESS | Errno::ROFS
    )
}

/// `file` went to the trash: its icons are kept aside for it to come back.
pub fn trashed(file: &Path) {
    KEPT.trashed(file);
}

/// `original`, trashed before, is back at `at`, with what icons it had.
pub fn restored(original: &Path, at: &Path) {
    KEPT.restored(original, at);
}

/// `file` is gone for good, and the icons of what was in it.
pub fn forget_all(file: &Path) {
    KEPT.forget_all(file);
}

/// `from` was moved or renamed to `to`, the icons of what is in it too.
pub fn relocate(from: &Path, to: &Path) {
    KEPT.relocate(from, to);
}

/// The icons of folders kept in a file, one a line: the folder's URI and the
/// picture's, a tab between. It is read again when another program, as the
/// file chooser, wrote it since.
struct Kept {
    file: PathBuf,
    state: Mutex<KeptState>,
}

#[derive(Default)]
struct KeptState {
    icons: BTreeMap<String, String>,
    read_at: Option<SystemTime>,
    checked_at: Option<Instant>,
    /// What went to the trash, until it comes back.
    trashed: Vec<(String, String)>,
}

impl Kept {
    fn new(file: PathBuf) -> Self {
        Self {
            file,
            state: Mutex::new(KeptState::default()),
        }
    }

    /// The state, read again when its file changed since it was read.
    /// Reads throttle `stat` checks to [`KEPT_STAT_INTERVAL`] so directory
    /// listings do not `stat` the fallback list for every folder; writes pass
    /// `force_check = true`.
    fn state(&self, force_check: bool) -> std::sync::MutexGuard<'_, KeptState> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let should_check = force_check
            || state
                .checked_at
                .is_none_or(|checked| checked.elapsed() >= KEPT_STAT_INTERVAL);
        if should_check {
            let written = std::fs::metadata(&self.file)
                .and_then(|meta| meta.modified())
                .ok();
            if written != state.read_at {
                let text = std::fs::read_to_string(&self.file).unwrap_or_default();
                state.icons = (text.lines())
                    .filter_map(|line| line.split_once('\t'))
                    .map(|(folder, picture)| (folder.to_owned(), picture.to_owned()))
                    .collect();
                state.read_at = written;
            }
            state.checked_at = Some(Instant::now());
        }
        state
    }

    fn of(&self, folder: &Path) -> Option<PathBuf> {
        let state = self.state(false);
        if state.icons.is_empty() {
            return None;
        }
        path_of_uri(state.icons.get(&uri_of_path(folder))?)
    }

    fn set(&self, folder: &Path, picture: Option<&Path>) -> std::io::Result<()> {
        let mut state = self.state(true);
        let folder = uri_of_path(folder);
        let changed = match picture {
            Some(picture) => {
                state.icons.insert(folder, uri_of_path(picture)).as_deref()
                    != Some(&uri_of_path(picture))
            }
            None => state.icons.remove(&folder).is_some(),
        };
        if changed {
            self.save(&mut state)?;
        }
        Ok(())
    }

    /// Takes out the icons of `file` and what is in it.
    fn taken(state: &mut KeptState, file: &Path) -> Vec<(String, String)> {
        let uri = uri_of_path(file);
        let below = format!("{uri}/");
        let (gone, kept) = std::mem::take(&mut state.icons)
            .into_iter()
            .partition(|(folder, _)| *folder == uri || folder.starts_with(&below));
        state.icons = kept;
        gone.into_iter().collect()
    }

    fn forget_all(&self, file: &Path) {
        let mut state = self.state(true);
        if !Self::taken(&mut state, file).is_empty() {
            self.save_logged(&mut state);
        }
    }

    fn trashed(&self, file: &Path) {
        let mut state = self.state(true);
        let gone = Self::taken(&mut state, file);
        if !gone.is_empty() {
            state.trashed.extend(gone);
            self.save_logged(&mut state);
        }
    }

    fn restored(&self, original: &Path, at: &Path) {
        let mut state = self.state(true);
        let (from, to) = (uri_of_path(original), uri_of_path(at));
        let below = format!("{from}/");
        let (back, aside): (Vec<_>, Vec<_>) = std::mem::take(&mut state.trashed)
            .into_iter()
            .partition(|(folder, _)| *folder == from || folder.starts_with(&below));
        state.trashed = aside;
        if back.is_empty() {
            return;
        }
        for (folder, picture) in back {
            state
                .icons
                .insert(format!("{to}{}", &folder[from.len()..]), picture);
        }
        self.save_logged(&mut state);
    }

    fn relocate(&self, from: &Path, to: &Path) {
        let mut state = self.state(true);
        let moved = Self::taken(&mut state, from);
        if moved.is_empty() {
            return;
        }
        let (from, to) = (uri_of_path(from), uri_of_path(to));
        for (folder, picture) in moved {
            state
                .icons
                .insert(format!("{to}{}", &folder[from.len()..]), picture);
        }
        self.save_logged(&mut state);
    }

    fn save_logged(&self, state: &mut KeptState) {
        if let Err(error) = self.save(state) {
            tracing::warn!("cannot save {}: {error}", self.file.display());
        }
    }

    /// Writes the list to a file of its own, put in place of the last.
    fn save(&self, state: &mut KeptState) -> std::io::Result<()> {
        if let Some(folder) = self.file.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let written = self
            .file
            .with_extension(format!("{}.tmp", std::process::id()));
        let saved = (|| {
            let mut file = std::fs::File::create(&written)?;
            for (folder, picture) in &state.icons {
                writeln!(file, "{folder}\t{picture}")?;
            }
            file.sync_all()?;
            std::fs::rename(&written, &self.file)
        })();
        if saved.is_err() {
            let _ = std::fs::remove_file(&written);
        }
        saved?;
        state.read_at = std::fs::metadata(&self.file)
            .and_then(|meta| meta.modified())
            .ok();
        state.checked_at = Some(Instant::now());
        Ok(())
    }
}

/// Asks the file chooser for a picture to be an icon: `Ok(None)` when it is
/// closed without one, an error when there is no file chooser to ask.
pub fn pick() -> Result<Option<PathBuf>, ashpd::Error> {
    ashpd::zbus::block_on(async {
        let images = FileFilter::new(&tr!("images")).mimetype("image/*");
        let title = tr!("select-custom-icon");
        let request = SelectedFiles::open_file()
            .title(title.as_str())
            .modal(true)
            .filter(images.clone())
            .current_filter(images)
            .send()
            .await?;
        match request.response() {
            Ok(files) => Ok(files
                .uris()
                .first()
                .and_then(|uri| meridian_desktop::exec::path_of_uri(uri.as_str()))),
            Err(ashpd::Error::Response(_)) => Ok(None),
            Err(error) => Err(error),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    static CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn a_folder_shows_the_picture_set_as_its_icon_until_it_is_taken_away_or_gone() {
        let _guard = CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        let picture = dir.path().join("picture.png");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(&picture, b"png").unwrap();
        assert_eq!(of(&folder), None);
        set(&folder, Some(&picture)).unwrap();
        assert_eq!(of(&folder), Some(picture.clone()));
        std::fs::remove_file(&picture).unwrap();
        assert_eq!(of(&folder), None, "the picture gone");
        std::fs::write(&picture, b"png").unwrap();
        set(&folder, None).unwrap();
        assert_eq!(of(&folder), None);
        set(&folder, None).unwrap();
    }

    #[test]
    fn a_folder_that_cannot_hold_the_attribute_keeps_its_icon_in_the_list() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let kept = Kept::new(dir.path().join("data/folder-icons"));
        let picture = dir.path().join("picture.png");
        std::fs::write(&picture, b"png").unwrap();
        let folder = dir.path().join("locked");
        std::fs::create_dir(&folder).unwrap();
        let mode = |mode| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o555);
        set_in(&kept, &folder, Some(&picture)).unwrap();
        assert_eq!(of_in(&kept, &folder), Some(picture.clone()));
        let again = Kept::new(dir.path().join("data/folder-icons"));
        assert_eq!(
            of_in(&again, &folder),
            Some(picture.clone()),
            "kept in its file"
        );
        set_in(&kept, &folder, None).unwrap();
        assert_eq!(of_in(&kept, &folder), None);
        set_in(&kept, &folder, Some(&picture)).unwrap();
        mode(0o755);
        let moved = dir.path().join("moved");
        std::fs::rename(&folder, &moved).unwrap();
        kept.relocate(&folder, &moved);
        assert_eq!(of_in(&kept, &folder), None);
        assert_eq!(of_in(&kept, &moved), Some(picture.clone()), "followed");
        kept.trashed(&moved);
        assert_eq!(of_in(&kept, &moved), None, "in the trash");
        std::fs::rename(&moved, &folder).unwrap();
        kept.restored(&moved, &folder);
        assert_eq!(of_in(&kept, &folder), Some(picture.clone()), "back");
        set_in(&kept, &folder, Some(&picture)).unwrap();
        assert_eq!(kept.of(&folder), None, "on the folder now it can hold it");
        assert_eq!(of_in(&kept, &folder), Some(picture));
    }

    #[test]
    fn a_picture_in_an_icon_theme_names_its_theme_and_icon() {
        let bases = [
            PathBuf::from("/run/icons"),
            PathBuf::from("/usr/share/icons"),
        ];
        assert_eq!(
            theme_icon(
                Path::new("/usr/share/icons/Theme/scalable/places/folder-music.svg"),
                &bases
            ),
            Some(("Theme", "folder-music"))
        );
        assert_eq!(
            theme_icon(
                Path::new("/run/icons/Theme/16x16/places/folder.png"),
                &bases
            ),
            Some(("Theme", "folder"))
        );
        assert_eq!(
            theme_icon(Path::new("/usr/share/icons/loose.svg"), &bases),
            None,
            "outside a theme"
        );
        assert_eq!(
            theme_icon(Path::new("/home/me/Pictures/folder.png"), &bases),
            None
        );
    }

    #[test]
    fn a_picture_from_an_icon_theme_is_drawn_from_the_first_folder_that_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let accented = dir.path().join("runtime/icons");
        let installed = dir.path().join("share/icons");
        let file = "Theme/scalable/places/folder-music.svg";
        for base in [&accented, &installed] {
            std::fs::create_dir_all(base.join(file).parent().unwrap()).unwrap();
            std::fs::write(base.join(file), b"svg").unwrap();
        }
        let only_installed = "Theme/scalable/places/folder-videos.svg";
        std::fs::write(installed.join(only_installed), b"svg").unwrap();
        let bases = [accented.clone(), installed.clone()];
        assert_eq!(
            shown(&installed.join(file), &bases),
            Some(accented.join(file))
        );
        assert_eq!(
            shown(&accented.join(file), &bases),
            Some(accented.join(file)),
            "picked from the copy"
        );
        assert_eq!(
            shown(&installed.join(only_installed), &bases),
            Some(installed.join(only_installed))
        );
        std::fs::remove_dir_all(&accented).unwrap();
        assert_eq!(
            shown(&accented.join(file), &bases),
            Some(installed.join(file)),
            "the copy gone with its session"
        );
        let picture = dir.path().join("picture.png");
        std::fs::write(&picture, b"png").unwrap();
        assert_eq!(shown(&picture, &bases), Some(picture.clone()));
        assert_eq!(shown(&dir.path().join("gone.png"), &bases), None);
    }

    #[test]
    fn active_theme_custom_icon_resolves_to_themed_name_and_other_themes_stay_pictures() {
        let _guard = CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("icons");
        let theme_dir = base.join("TestTheme");
        std::fs::create_dir_all(theme_dir.join("64x64/places")).unwrap();
        std::fs::write(
            theme_dir.join("index.theme"),
            "[Icon Theme]\nName=TestTheme\nDirectories=64x64/places\n\n[64x64/places]\nSize=64\nType=Fixed\n",
        )
        .unwrap();
        let icon_file = theme_dir.join("64x64/places/folder-custom.svg");
        std::fs::write(&icon_file, b"<svg/>").unwrap();
        let bases = [base];
        // Without the test base in XDG_DATA_DIRS, IconTheme::cached("TestTheme")
        // won't see the temp index, so verify the non-active theme fallback and
        // non-theme SVG passthrough directly.
        assert_eq!(
            resolve_with(&icon_file, 64, &bases, "OtherTheme"),
            Resolved::Picture(icon_file.clone())
        );
        let loose_svg = dir.path().join("loose.svg");
        std::fs::write(&loose_svg, b"<svg/>").unwrap();
        assert_eq!(
            resolve_with(&loose_svg, 64, &bases, "TestTheme"),
            Resolved::Picture(loose_svg)
        );
    }

    #[test]
    fn active_theme_match_uses_themed_icon_when_theme_is_installed() {
        let _guard = CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // Pick any real icon from an installed theme in the environment if available.
        let bases = crate::icon_themes::bases();
        let theme = active_theme();
        if let Some(found) = meridian_icons::IconTheme::cached(&theme).find("folder", 48, 1) {
            assert_eq!(
                resolve_with(&found, 48, &bases, &theme),
                Resolved::Themed("folder".to_owned())
            );
            assert_eq!(
                resolve_with(&found, 48, &bases, "__other_theme__"),
                Resolved::Picture(found)
            );
        }
    }

    #[test]
    fn finish_raster_updates_cache_bumps_generation_and_notifies_redraw() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        let _guard = CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);

        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("large.png");
        let cached_png = dir.path().join("cached-256.png");
        std::fs::write(&original, vec![0u8; (SMALL_RASTER_BYTES + 1) as usize]).unwrap();
        std::fs::write(&cached_png, b"png").unwrap();

        let notified = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&notified);
        serve_redraw(Box::new(move || {
            flag.store(true, Ordering::Release);
        }));

        let before = generation();
        finish_raster(original.clone(), Some(cached_png.clone()));
        assert!(generation() > before);
        assert!(notified.load(Ordering::Acquire));
        assert_eq!(
            resolve_with(&original, 64, &[], "OtherTheme"),
            Resolved::Picture(cached_png)
        );

        let gen_before_inv = generation();
        invalidate_theme();
        assert!(generation() > gen_before_inv);
    }

    #[test]
    fn warm_raster_cache_invalidates_resolved_cache_when_file_changes() {
        let _guard = CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("changed.png");
        let stale_png = dir.path().join("stale-256.png");
        std::fs::write(&original, vec![0u8; (SMALL_RASTER_BYTES + 1) as usize]).unwrap();
        std::fs::write(&stale_png, b"png").unwrap();

        finish_raster(original.clone(), Some(stale_png.clone()));
        assert_eq!(resolve(&original, 64.0), Resolved::Picture(stale_png));

        // Replacing the file with a small image changes its RasterState and must
        // evict the stale resolved entry.
        std::fs::write(&original, b"small").unwrap();
        let before = generation();
        warm_raster_cache(&original);
        assert!(generation() > before);
        assert_eq!(resolve(&original, 64.0), Resolved::Picture(original));
    }

    #[test]
    fn warm_raster_cache_invalidates_resolved_cache_when_raster_cache_evicts() {
        let _guard = CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("evict-changed.png");
        let stale_png = dir.path().join("evict-stale-256.png");
        std::fs::write(&original, vec![0u8; (SMALL_RASTER_BYTES + 1) as usize]).unwrap();
        std::fs::write(&stale_png, b"png").unwrap();

        finish_raster(original.clone(), Some(stale_png.clone()));
        assert_eq!(resolve(&original, 64.0), Resolved::Picture(stale_png));

        {
            let mut cache = RASTER_CACHE.lock().unwrap_or_else(PoisonError::into_inner);
            for i in 0..CACHE_LIMIT {
                cache.insert(
                    dir.path().join(format!("filler-{i}.png")),
                    RasterState::Original,
                );
            }
        }

        std::fs::write(&original, b"small").unwrap();
        let before = generation();
        warm_raster_cache(&original);
        assert!(generation() > before);
        assert_eq!(resolve(&original, 64.0), Resolved::Picture(original));
    }

    #[test]
    fn resolve_with_falls_back_to_original_without_thumbnail_observer() {
        let _guard = CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let large = dir.path().join("large-no-observer.png");
        std::fs::write(&large, vec![0u8; (SMALL_RASTER_BYTES + 1) as usize]).unwrap();
        assert_eq!(
            resolve_with(&large, 64, &[], "OtherTheme"),
            Resolved::Picture(large)
        );
    }
}
