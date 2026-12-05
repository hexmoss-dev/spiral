//! Where icon themes are found, in the order the icon theme specification
//! looks in them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

struct CachedBases {
    xdg_data_dirs: Option<OsString>,
    xdg_data_home: Option<OsString>,
    home: Option<OsString>,
    bases: Arc<[PathBuf]>,
}

static BASES: Mutex<Option<CachedBases>> = Mutex::new(None);

/// The folders icon themes are looked for in, in the order they are looked in.
pub(crate) fn bases() -> Arc<[PathBuf]> {
    let xdg_data_dirs = std::env::var_os("XDG_DATA_DIRS");
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    let mut guard = BASES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(cached) = guard.as_ref()
        && cached.xdg_data_dirs == xdg_data_dirs
        && cached.xdg_data_home == xdg_data_home
        && cached.home == home
    {
        return Arc::clone(&cached.bases);
    }
    let data_dirs = xdg_data_dirs
        .as_deref()
        .and_then(|v| v.to_str())
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or("/usr/local/share:/usr/share");
    let mut list = vec![
        meridian_dirs::home().join(".icons"),
        meridian_dirs::data_home().join("icons"),
    ];
    list.extend(
        data_dirs
            .split(':')
            .map(Path::new)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("icons")),
    );
    let bases: Arc<[PathBuf]> = Arc::from(list);
    *guard = Some(CachedBases {
        xdg_data_dirs,
        xdg_data_home,
        home,
        bases: Arc::clone(&bases),
    });
    bases
}

/// Whether a theme in `bases` has an icon called `name`, at any size.
pub(crate) fn has_icon(name: &str, bases: &[PathBuf]) -> bool {
    let folders = |dir: &Path| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect::<Vec<_>>()
    };
    let files = ["png", "svg", "xpm"].map(|extension| format!("{name}.{extension}"));
    bases.iter().flat_map(|base| folders(base)).any(|theme| {
        folders(&theme).iter().any(|size| {
            folders(size)
                .iter()
                .any(|context| files.iter().any(|file| context.join(file).is_file()))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icon_is_had_by_a_theme_holding_it_at_any_size_in_any_base() {
        let dir = tempfile::tempdir().unwrap();
        let (empty, share) = (dir.path().join("empty"), dir.path().join("share"));
        let apps = share.join("hicolor/96x96/apps");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(apps.join("distro-logo.png"), b"png").unwrap();
        let bases = [empty, share];
        assert!(has_icon("distro-logo", &bases));
        assert!(!has_icon("other-logo", &bases));
        assert!(!has_icon("distro", &bases));
    }
}
