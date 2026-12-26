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

/// Reads a regular UTF-8 file up to `limit` bytes without blocking on FIFOs.
pub fn read_to_string_bounded(path: &Path, limit: u64) -> io::Result<String> {
    let fd = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )
    .map_err(io::Error::from)?;
    let file = fs::File::from(fd);
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds {limit} bytes", path.display()),
        ));
    }
    let cap = usize::try_from(meta.len().min(limit)).unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    io::Read::read_to_end(
        &mut io::Read::take(file, limit.saturating_add(1)),
        &mut bytes,
    )?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} exceeds {limit} bytes", path.display()),
        ));
    }
    String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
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
mod tests;
