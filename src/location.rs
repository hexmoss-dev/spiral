//! Locations Spiral can navigate to: filesystem paths and virtual views
//! (`computer:///`, `trash:///`, `recent:///`, `starred:///`, `tag:///`).

use std::fs;
use std::path::{Path, PathBuf};

use crate::tr;
use meridian_desktop::exec::{path_of_uri, uri_of_path};
use meridian_files::user;
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use spiral_vfs_common::{RemoteUri, Scheme};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Location {
    Path(PathBuf),
    Trash,
    Recent,
    Favorites,
    Tag(String),
    Computer,
    Network,
    RemoteHost(RemoteUri),
    Remote(RemoteUri),
}

impl Location {
    pub fn home() -> Self {
        Self::Path(meridian_dirs::home())
    }

    pub fn from_uri(uri: &str) -> Option<Self> {
        let trimmed = uri.trim();
        if trimmed == "trash:" || trimmed.starts_with("trash:///") {
            return Some(Self::Trash);
        }
        if trimmed == "recent:" || trimmed.starts_with("recent:///") {
            return Some(Self::Recent);
        }
        if trimmed == "starred:" || trimmed.starts_with("starred:///") {
            return Some(Self::Favorites);
        }
        if trimmed == "computer:" || trimmed.starts_with("computer:///") {
            return Some(Self::Computer);
        }
        if trimmed == "network:" || trimmed.starts_with("network:///") {
            return Some(Self::Network);
        }
        if let Ok(remote) = RemoteUri::parse(trimmed) {
            return Some(Self::from_remote_uri(remote));
        }
        if let Some(rest) = trimmed.strip_prefix("tag:///") {
            let decoded = percent_decode_str(rest).decode_utf8_lossy().into_owned();
            let name = decoded.trim_matches('/');
            if !name.is_empty() {
                return Some(Self::Tag(name.to_owned()));
            }
            return None;
        }
        if trimmed.starts_with("file://") {
            return path_of_uri(trimmed).map(Self::Path);
        }
        if trimmed.starts_with('/') {
            return Some(Self::Path(PathBuf::from(trimmed)));
        }
        if let Some(rest) = trimmed.strip_prefix("~/") {
            return Some(Self::Path(meridian_dirs::home().join(rest)));
        }
        if trimmed == "~" {
            return Some(Self::home());
        }
        None
    }

    /// Resolve text typed by the user in the location bar, relative to `current` when not absolute.
    pub fn from_user_input(input: &str, current: &Self) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Some(loc) = Self::from_uri(trimmed) {
            return Some(loc);
        }
        if let Some(rest) = trimmed.strip_prefix('~')
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return Some(Self::Path(
                meridian_dirs::home().join(rest.trim_start_matches('/')),
            ));
        }
        if let Self::Path(base) = current {
            let joined = base.join(trimmed);
            return Some(Self::Path(joined));
        }
        None
    }

    pub fn from_remote_uri(uri: RemoteUri) -> Self {
        if uri.is_host_only() {
            Self::RemoteHost(uri)
        } else {
            Self::Remote(uri)
        }
    }

    pub fn to_uri(&self) -> String {
        match self {
            Self::Path(p) => crate::vfs::remote_uri_for_path(p)
                .map_or_else(|| uri_of_path(p), |remote| remote.as_str().to_owned()),
            Self::Trash => "trash:///".to_owned(),
            Self::Recent => "recent:///".to_owned(),
            Self::Favorites => "starred:///".to_owned(),
            Self::Computer => "computer:///".to_owned(),
            Self::Network => "network:///".to_owned(),
            Self::RemoteHost(uri) | Self::Remote(uri) => uri.as_str().to_owned(),
            Self::Tag(name) => {
                let encoded = utf8_percent_encode(name, NON_ALPHANUMERIC);
                format!("tag:///{encoded}")
            }
        }
    }

    pub fn as_path(&self) -> Option<&Path> {
        match self {
            Self::Path(p) => Some(p.as_path()),
            _ => None,
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Self::Path(path) if crate::disks::is_local_path(path))
    }

    pub fn is_virtual(&self) -> bool {
        !matches!(self, Self::Path(_))
    }

    pub fn display_name(&self) -> String {
        match self {
            Self::Path(p) => {
                if let Some(friendly) = crate::vfs::friendly_display_name_for_path(p) {
                    friendly
                } else if *p == meridian_dirs::home() {
                    tr!("home")
                } else if *p == Path::new("/") {
                    tr!("file-system")
                } else {
                    p.file_name().map_or_else(
                        || p.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    )
                }
            }
            Self::Trash => tr!("trash"),
            Self::Recent => tr!("recent"),
            Self::Favorites => tr!("favorites"),
            Self::Computer => tr!("computer"),
            Self::Network => tr!("network"),
            Self::RemoteHost(uri) | Self::Remote(uri) => uri.display_label(),
            Self::Tag(name) => name.clone(),
        }
    }

    pub fn icon_name(&self) -> &'static str {
        match self {
            Self::Path(p) => {
                if let Some(friendly) = crate::vfs::friendly_icon_for_path(p) {
                    friendly
                } else if *p == Path::new("/") {
                    "drive-harddisk-symbolic"
                } else {
                    user::icon_of(p).unwrap_or("folder-symbolic")
                }
            }
            Self::Trash => "user-trash-symbolic",
            Self::Recent => "document-open-recent-symbolic",
            Self::Favorites => "starred-symbolic",
            Self::Computer => "computer-symbolic",
            Self::Network => "network-workgroup-symbolic",
            Self::RemoteHost(_) => "network-server-symbolic",
            Self::Remote(uri) => uri.scheme().icon_name(),
            Self::Tag(_) => "tag-symbolic",
        }
    }

    /// Symbolic icon for compact chrome such as tabs.
    pub fn symbolic_icon_name(&self) -> String {
        let name = self.icon_name();
        if name.ends_with("-symbolic") {
            name.to_owned()
        } else {
            format!("{name}-symbolic")
        }
    }

    /// Full-colour folder icon for large overview tiles where available.
    pub fn tile_icon_name(&self) -> &'static str {
        match self {
            Self::Path(p) if *p != Path::new("/") => user::icon_of(p).unwrap_or("folder"),
            _ => self.icon_name(),
        }
    }

    pub fn parent(&self) -> Option<Self> {
        match self {
            Self::Path(p) => {
                if let Some(managed_parent) = crate::vfs::parent_for_managed_root(p) {
                    return managed_parent;
                }
                p.parent().map(|parent| Self::Path(parent.to_path_buf()))
            }
            Self::RemoteHost(_) => Some(Self::Network),
            Self::Remote(uri) => {
                if uri.path() == "/" {
                    matches!(uri.scheme(), Scheme::Smb | Scheme::Nfs).then_some(Self::Network)
                } else {
                    uri.join_relative("..").ok().map(Self::from_remote_uri)
                }
            }
            _ => None,
        }
    }

    /// Breadcrumb steps for the path bar: `(icon, label, target_location)`.
    pub fn crumbs(&self) -> Vec<(Option<String>, String, Self)> {
        match self {
            Self::Path(p) => {
                if let Some(remote_crumbs) = crate::vfs::friendly_crumbs_for_path(p) {
                    return remote_crumbs;
                }
                let home = meridian_dirs::home();
                if let Ok(rel) = p.strip_prefix(&home) {
                    let mut out = vec![(
                        Some("user-home-symbolic".to_owned()),
                        tr!("home"),
                        Self::Path(home.clone()),
                    )];
                    let mut acc = home;
                    for comp in rel.components() {
                        acc.push(comp);
                        out.push((
                            None,
                            comp.as_os_str().to_string_lossy().into_owned(),
                            Self::Path(acc.clone()),
                        ));
                    }
                    out
                } else {
                    let mut out = vec![(
                        Some("drive-harddisk-symbolic".to_owned()),
                        "/".to_owned(),
                        Self::Path(PathBuf::from("/")),
                    )];
                    let mut acc = PathBuf::from("/");
                    if let Ok(rel) = p.strip_prefix("/") {
                        for comp in rel.components() {
                            acc.push(comp);
                            out.push((
                                None,
                                comp.as_os_str().to_string_lossy().into_owned(),
                                Self::Path(acc.clone()),
                            ));
                        }
                    }
                    out
                }
            }
            Self::RemoteHost(uri) => vec![
                (
                    Some("network-workgroup-symbolic".to_owned()),
                    tr!("network"),
                    Self::Network,
                ),
                (
                    Some("network-server-symbolic".to_owned()),
                    uri.display_label(),
                    self.clone(),
                ),
            ],
            other => vec![(
                Some(other.icon_name().to_owned()),
                other.display_name(),
                other.clone(),
            )],
        }
    }

    pub fn editable_text(&self) -> String {
        match self {
            Self::Path(p) => crate::vfs::remote_uri_for_path(p).map_or_else(
                || p.display().to_string(),
                |remote| remote.as_str().to_owned(),
            ),
            other => other.to_uri(),
        }
    }
}

/// What completes `typed`, a path being typed, with the folders in the
/// one it names: the rest of the name all those starting with what follows
/// its last slash share, ignoring case, and a slash after a name only one
/// has. A path not from the root or the home folder is from `current`.
pub fn folder_completion(typed: &str, current: &Location) -> Option<String> {
    if typed.contains("://") || typed.ends_with('/') {
        return None;
    }
    let (dir, prefix) = typed.rsplit_once('/')?;
    let dir = if dir.is_empty() {
        PathBuf::from("/")
    } else {
        Location::from_user_input(dir, current)?
            .as_path()?
            .to_owned()
    };
    let folded = prefix.to_lowercase();
    let mut names: Vec<String> = fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                || fs::metadata(entry.path()).is_ok_and(|meta| meta.is_dir())
        })
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.to_lowercase().starts_with(&folded))
        .collect();
    names.sort_unstable();
    let (first, rest) = names.split_first()?;
    let common = rest.iter().fold(first.len(), |common, name| {
        let shared = first
            .char_indices()
            .zip(name.chars())
            .take_while(|((_, a), b)| a.to_lowercase().eq(b.to_lowercase()))
            .last()
            .map_or(0, |((at, a), _)| at + a.len_utf8());
        common.min(shared)
    });
    let start = first
        .char_indices()
        .nth(prefix.chars().count())
        .map_or(first.len(), |(at, _)| at);
    let mut suffix = first.get(start..common)?.to_owned();
    if rest.is_empty() {
        suffix.push('/');
    }
    (!suffix.is_empty()).then_some(suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_and_path_uris_round_trip() {
        assert_eq!(Location::from_uri("trash:///"), Some(Location::Trash));
        assert_eq!(Location::from_uri("recent:///"), Some(Location::Recent));
        assert_eq!(Location::from_uri("starred:///"), Some(Location::Favorites));
        assert_eq!(Location::from_uri("computer:///"), Some(Location::Computer));
        assert_eq!(
            Location::from_uri("tag:///Work%20Files"),
            Some(Location::Tag("Work Files".into()))
        );
        let tag = Location::Tag("Work Files".into());
        assert_eq!(Location::from_uri(&tag.to_uri()), Some(tag));

        let path = Location::Path(PathBuf::from("/tmp/hello world"));
        assert_eq!(Location::from_uri(&path.to_uri()), Some(path));

        assert_eq!(Location::from_uri("network:///"), Some(Location::Network));
        assert_eq!(
            Location::from_uri("smb://NAS.local/"),
            Some(Location::RemoteHost(
                RemoteUri::parse("smb://nas.local/").unwrap()
            ))
        );
        assert_eq!(
            Location::from_uri("nfs://NAS.local/"),
            Some(Location::RemoteHost(
                RemoteUri::parse("nfs://nas.local/").unwrap()
            ))
        );
        for raw in [
            "smb://nas.local/media",
            "sftp://alice@box.local/srv",
            "ssh://box.local:2222/home",
            "dav://nas.local/files",
            "davs://cloud.example/dav",
            "mtp://usb-001-002/",
            "nfs://nas.local/srv/export",
        ] {
            let loc = Location::from_uri(raw).expect(raw);
            assert!(matches!(loc, Location::Remote(_)), "{raw}");
            assert!(!loc.is_local(), "{raw}");
            assert_eq!(Location::from_uri(&loc.to_uri()), Some(loc));
        }
        assert_eq!(Location::from_uri("ftp://example.com/"), None);
    }

    #[test]
    fn crumbs_root_under_home_when_inside_home() {
        let home = meridian_dirs::home();
        let sub = Location::Path(home.join("Documents/Reports"));
        let crumbs = sub.crumbs();
        assert_eq!(crumbs.len(), 3);
        assert_eq!(crumbs[1].1, "Documents");
        assert_eq!(crumbs[2].1, "Reports");
    }

    #[test]
    fn a_folder_being_typed_completes_with_what_its_matches_share() {
        let dir = tempfile::tempdir().expect("a temporary folder");
        for name in ["Documents", "Downloads", "docs-old", ".config"] {
            fs::create_dir(dir.path().join(name)).expect("a folder");
        }
        fs::write(dir.path().join("Doctor.txt"), "").expect("a file");
        std::os::unix::fs::symlink(dir.path().join("Documents"), dir.path().join("Linked"))
            .expect("a link");
        let base = dir.path().display().to_string();
        let complete =
            |typed: &str| folder_completion(&format!("{base}/{typed}"), &Location::Trash);
        assert_eq!(complete("Docu").as_deref(), Some("ments/"));
        assert_eq!(
            complete("dow").as_deref(),
            Some("nloads/"),
            "in the folder's case"
        );
        assert_eq!(complete("Do"), None, "nothing all three share");
        assert_eq!(complete("Doct"), None, "files are not completed");
        assert_eq!(complete(".c").as_deref(), Some("onfig/"));
        assert_eq!(
            complete("Li").as_deref(),
            Some("nked/"),
            "a link to a folder"
        );
        assert_eq!(complete("Documents/"), None);
        let current = Location::Path(dir.path().to_owned());
        assert_eq!(
            folder_completion("./Downl", &current).as_deref(),
            Some("oads/"),
            "from the folder shown"
        );
    }

    #[test]
    fn a_path_from_the_home_folder_is_typed_with_a_tilde() {
        let here = Location::Path(PathBuf::from("/tmp"));
        assert_eq!(
            Location::from_user_input("~/Music", &here),
            Some(Location::Path(meridian_dirs::home().join("Music")))
        );
        assert_eq!(
            Location::from_user_input("~", &here),
            Some(Location::home())
        );
        assert_eq!(
            Location::from_user_input("~x", &here),
            Some(Location::Path(PathBuf::from("/tmp/~x")))
        );
    }
}
