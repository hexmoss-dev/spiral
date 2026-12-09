use std::env;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, Permissions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

const RUNTIME_SUBDIR: &str = "spiral-vfs";
const STATE_SUBDIR: &str = ".state";
const SPOOL_SUBDIR: &str = "spool";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PathError {
    #[error("environment variable {var} is not set or empty")]
    MissingEnvVar { var: &'static str },
    #[error("environment variable {var} must be an absolute path: {value}")]
    RelativeEnvVar { var: &'static str, value: String },
}

pub fn mount_root() -> Result<PathBuf, PathError> {
    mount_root_from(env::var_os("XDG_RUNTIME_DIR").as_deref())
}

pub fn state_dir() -> Result<PathBuf, PathError> {
    Ok(mount_root()?.join(STATE_SUBDIR))
}

pub fn spool_root() -> Result<PathBuf, PathError> {
    spool_root_from(
        env::var_os("XDG_CACHE_HOME").as_deref(),
        env::var_os("HOME").as_deref(),
    )
}

fn mount_root_from(runtime_dir: Option<&OsStr>) -> Result<PathBuf, PathError> {
    let base = require_abs_dir("XDG_RUNTIME_DIR", runtime_dir)?;
    Ok(base.join(RUNTIME_SUBDIR))
}

fn spool_root_from(cache_home: Option<&OsStr>, home: Option<&OsStr>) -> Result<PathBuf, PathError> {
    let cache_base = match cache_home.filter(|value| !value.is_empty()) {
        Some(dir) => require_abs_dir("XDG_CACHE_HOME", Some(dir))?,
        None => require_abs_dir("HOME", home)?.join(".cache"),
    };
    Ok(cache_base.join(RUNTIME_SUBDIR).join(SPOOL_SUBDIR))
}

fn require_abs_dir(var: &'static str, raw: Option<&OsStr>) -> Result<PathBuf, PathError> {
    let value = raw
        .filter(|entry| !entry.is_empty())
        .ok_or(PathError::MissingEnvVar { var })?;
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(PathError::RelativeEnvVar {
            var,
            value: path.to_string_lossy().into_owned(),
        });
    }
    Ok(path)
}

/// Creates `dir` (and missing parents) and restricts `dir` permissions to mode `0700`.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    fs::set_permissions(dir, Permissions::from_mode(0o700))
}

/// Returns `true` when `path` lexically resolves inside a mount directory under `mount_root`.
pub fn is_remote_path(path: impl AsRef<Path>, mount_root: impl AsRef<Path>) -> bool {
    let normalized_path = normalize_lexical(path.as_ref());
    let normalized_root = normalize_lexical(mount_root.as_ref());
    let Ok(relative) = normalized_path.strip_prefix(&normalized_root) else {
        return false;
    };
    let Some(first) = relative.components().next() else {
        return false;
    };
    matches!(first, Component::Normal(segment) if segment != OsStr::new(STATE_SUBDIR))
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() && !path.is_absolute() {
                    normalized.push(component.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_and_spool_paths_resolve_from_xdg_values() {
        let root = mount_root_from(Some(OsStr::new("/run/user/1000"))).expect("runtime dir");
        assert_eq!(root, PathBuf::from("/run/user/1000/spiral-vfs"));

        let spool = spool_root_from(
            Some(OsStr::new("/var/cache/me")),
            Some(OsStr::new("/home/me")),
        )
        .expect("cache dir");
        assert_eq!(spool, PathBuf::from("/var/cache/me/spiral-vfs/spool"));

        let fallback = spool_root_from(None, Some(OsStr::new("/home/me"))).expect("home fallback");
        assert_eq!(fallback, PathBuf::from("/home/me/.cache/spiral-vfs/spool"));
    }

    #[test]
    fn relative_or_missing_env_vars_fail() {
        assert_eq!(
            mount_root_from(None),
            Err(PathError::MissingEnvVar {
                var: "XDG_RUNTIME_DIR"
            })
        );
        assert_eq!(
            mount_root_from(Some(OsStr::new("relative/dir"))),
            Err(PathError::RelativeEnvVar {
                var: "XDG_RUNTIME_DIR",
                value: "relative/dir".to_owned()
            })
        );
        assert_eq!(
            spool_root_from(None, Some(OsStr::new(""))),
            Err(PathError::MissingEnvVar { var: "HOME" })
        );
    }

    #[test]
    fn is_remote_path_rejects_root_siblings_state_and_traversal() {
        let root = Path::new("/run/user/1000/spiral-vfs");
        assert!(is_remote_path(
            "/run/user/1000/spiral-vfs/smb-host-1234",
            root
        ));
        assert!(is_remote_path(
            "/run/user/1000/spiral-vfs/smb-host-1234/docs/file.txt",
            root
        ));
        assert!(!is_remote_path("/run/user/1000/spiral-vfs", root));
        assert!(!is_remote_path(
            "/run/user/1000/spiral-vfs/.state/abc.toml",
            root
        ));
        assert!(!is_remote_path(
            "/run/user/1000/spiral-vfs-other/share",
            root
        ));
        assert!(!is_remote_path(
            "/run/user/1000/spiral-vfs/smb-host-1234/../../etc/passwd",
            root
        ));
    }
}
