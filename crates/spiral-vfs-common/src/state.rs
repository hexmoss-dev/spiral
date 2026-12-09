use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::paths::ensure_private_dir;
use crate::uri::RemoteUri;

const START_TIME_INDEX_AFTER_COMM: usize = 19;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum StateError {
    #[error("invalid mount record id: {0}")]
    InvalidId(String),
    #[error("state file I/O failed for {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("failed to serialize mount record {id}: {source}")]
    Serialize {
        id: String,
        source: toml::ser::Error,
    },
    #[error("failed to parse mount record {path}: {source}")]
    Deserialize {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("malformed /proc stat content for pid {pid}")]
    MalformedProcStat { pid: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountRecord {
    pub id: String,
    pub pid: u32,
    pub start_ticks: u64,
    pub uri: RemoteUri,
    pub mount_path: PathBuf,
    pub control_socket: PathBuf,
}

fn validate_id(id: &str) -> Result<(), StateError> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(StateError::InvalidId(id.to_owned()));
    }
    Ok(())
}

fn record_path(state_dir: &Path, id: &str) -> Result<PathBuf, StateError> {
    validate_id(id)?;
    Ok(state_dir.join(format!("{id}.toml")))
}

pub fn write_mount_record(state_dir: &Path, record: &MountRecord) -> Result<PathBuf, StateError> {
    let target = record_path(state_dir, &record.id)?;
    ensure_private_dir(state_dir).map_err(|source| StateError::Io {
        path: state_dir.to_path_buf(),
        source,
    })?;
    let encoded = toml::to_string(record).map_err(|source| StateError::Serialize {
        id: record.id.clone(),
        source,
    })?;
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = state_dir.join(format!(".tmp-{}-{}-{seq}", record.id, std::process::id()));
    let write_outcome = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)?;
        file.write_all(encoded.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp_path, &target)
    })();
    if let Err(source) = write_outcome {
        let _ = fs::remove_file(&temp_path);
        return Err(StateError::Io {
            path: target,
            source,
        });
    }
    Ok(target)
}

pub fn read_mount_record(path: &Path) -> Result<MountRecord, StateError> {
    let text = fs::read_to_string(path).map_err(|source| StateError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    toml::from_str(&text).map_err(|source| StateError::Deserialize {
        path: path.to_path_buf(),
        source,
    })
}

pub fn remove_mount_record(state_dir: &Path, id: &str) -> Result<(), StateError> {
    let target = record_path(state_dir, id)?;
    match fs::remove_file(&target) {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(StateError::Io {
            path: target,
            source,
        }),
    }
}

pub fn list_mount_records(state_dir: &Path) -> Result<Vec<MountRecord>, StateError> {
    let entries = match fs::read_dir(state_dir) {
        Ok(entries) => entries,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(StateError::Io {
                path: state_dir.to_path_buf(),
                source,
            });
        }
    };
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| StateError::Io {
            path: state_dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) == Some("toml") {
            records.push(read_mount_record(&path)?);
        }
    }
    Ok(records)
}

pub fn process_start_ticks(pid: u32) -> Result<u64, StateError> {
    let path = PathBuf::from(format!("/proc/{pid}/stat"));
    let stat = fs::read_to_string(&path).map_err(|source| StateError::Io { path, source })?;
    parse_proc_stat_start_ticks(&stat).ok_or(StateError::MalformedProcStat { pid })
}

pub fn parse_proc_stat_start_ticks(stat: &str) -> Option<u64> {
    let after_comm = stat.rsplit_once(") ")?.1;
    after_comm
        .split_ascii_whitespace()
        .nth(START_TIME_INDEX_AFTER_COMM)?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn writes_reads_lists_and_removes_mount_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join(".state");
        let uri = RemoteUri::parse("smb://nas.local/media").expect("uri");
        let record = MountRecord {
            id: uri.mount_id(),
            pid: 4242,
            start_ticks: 987_654,
            uri,
            mount_path: PathBuf::from("/run/user/1000/spiral-vfs/smb-nas-local-media-1234"),
            control_socket: PathBuf::from("/run/user/1000/spiral-vfs/.state/ctl.sock"),
        };
        let path = write_mount_record(&state, &record).expect("write record");
        assert_eq!(
            fs::metadata(&state).expect("dir meta").permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).expect("file meta").permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(read_mount_record(&path).expect("read record"), record);
        assert_eq!(
            list_mount_records(&state).expect("list"),
            vec![record.clone()]
        );
        remove_mount_record(&state, &record.id).expect("remove");
        assert!(
            list_mount_records(&state)
                .expect("list after remove")
                .is_empty()
        );
    }

    #[test]
    fn rejects_traversal_in_record_id() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(matches!(
            remove_mount_record(dir.path(), "../escape"),
            Err(StateError::InvalidId(_))
        ));
    }

    #[test]
    fn parses_proc_stat_with_spaces_and_parens_in_comm() {
        let fake =
            "1234 (spiral (worker) 1) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 556677 99";
        assert_eq!(parse_proc_stat_start_ticks(fake), Some(556_677));
        assert!(process_start_ticks(std::process::id()).is_ok());
    }
}
