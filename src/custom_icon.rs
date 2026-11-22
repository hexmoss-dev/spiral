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
    collections::BTreeMap,
    ffi::OsStr,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, PoisonError},
    time::SystemTime,
};

use ashpd::desktop::file_chooser::{FileFilter, SelectedFiles};
use meridian_desktop::exec::{path_of_uri, uri_of_path};
use rustix::{fs::XattrFlags, io::Errno};

use crate::tr;

const ATTRIBUTE: &str = "user.spiral.icon";

/// The icons of the folders that cannot hold the attribute.
static KEPT: LazyLock<Kept> = LazyLock::new(|| {
    Kept::new(
        meridian_files::user::data_home()
            .join("spiral")
            .join("folder-icons"),
    )
});

/// The picture set as `folder`'s icon, while it is there.
pub fn of(folder: &Path) -> Option<PathBuf> {
    of_in(&KEPT, folder)
}

fn of_in(kept: &Kept, folder: &Path) -> Option<PathBuf> {
    let mut value = vec![0; 4096];
    let picture = match rustix::fs::getxattr(folder, ATTRIBUTE, &mut value) {
        Ok(read) => PathBuf::from(OsStr::from_bytes(&value[..read])),
        Err(_) => kept.of(folder)?,
    };
    shown(&picture, &crate::icon_themes::bases())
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

/// The file to draw for `picture` `size` pixels large: for a file of an icon
/// theme, the file its theme draws that icon with at that size; anything else
/// as it is.
pub fn at_size(picture: &Path, size: f32) -> PathBuf {
    theme_icon(picture, &crate::icon_themes::bases())
        .and_then(|(theme, icon)| {
            meridian_icons::IconTheme::cached(theme).find(icon, size.round() as u32, 1)
        })
        .unwrap_or_else(|| picture.to_owned())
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
    fn state(&self) -> std::sync::MutexGuard<'_, KeptState> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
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
        state
    }

    fn of(&self, folder: &Path) -> Option<PathBuf> {
        path_of_uri(self.state().icons.get(&uri_of_path(folder))?)
    }

    fn set(&self, folder: &Path, picture: Option<&Path>) -> std::io::Result<()> {
        let mut state = self.state();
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
    fn taken(&self, state: &mut KeptState, file: &Path) -> Vec<(String, String)> {
        let uri = uri_of_path(file);
        let below = format!("{uri}/");
        let (gone, kept) = std::mem::take(&mut state.icons)
            .into_iter()
            .partition(|(folder, _)| *folder == uri || folder.starts_with(&below));
        state.icons = kept;
        gone.into_iter().collect()
    }

    fn forget_all(&self, file: &Path) {
        let mut state = self.state();
        if !self.taken(&mut state, file).is_empty() {
            self.save_logged(&mut state);
        }
    }

    fn trashed(&self, file: &Path) {
        let mut state = self.state();
        let gone = self.taken(&mut state, file);
        if !gone.is_empty() {
            state.trashed.extend(gone);
            self.save_logged(&mut state);
        }
    }

    fn restored(&self, original: &Path, at: &Path) {
        let mut state = self.state();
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
        let mut state = self.state();
        let moved = self.taken(&mut state, from);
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
        let mut file = std::fs::File::create(&written)?;
        for (folder, picture) in &state.icons {
            writeln!(file, "{folder}\t{picture}")?;
        }
        file.sync_all()?;
        std::fs::rename(&written, &self.file)?;
        state.read_at = std::fs::metadata(&self.file)
            .and_then(|meta| meta.modified())
            .ok();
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

    #[test]
    fn a_folder_shows_the_picture_set_as_its_icon_until_it_is_taken_away_or_gone() {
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
}
