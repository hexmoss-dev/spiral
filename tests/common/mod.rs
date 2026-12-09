//! Shared isolated fixture helpers for headless integration tests.

use std::fs;
use std::path::{Path, PathBuf};

use spiral_core::file_utils::FileEntry;
use tempfile::TempDir;

/// Isolated temporary workspace with a dedicated per-thread settings directory.
pub struct TestWorkspace {
    _settings: TempDir,
    files: TempDir,
}

impl TestWorkspace {
    pub fn new() -> Self {
        let settings = tempfile::tempdir().expect("create settings tempdir");
        spiral_core::prefs::use_folder(settings.path());
        let files = tempfile::tempdir().expect("create fixture tempdir");
        Self {
            _settings: settings,
            files,
        }
    }

    pub fn root(&self) -> &Path {
        self.files.path()
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.files.path().join(rel)
    }

    pub fn create_dir(&self, rel: &str) -> PathBuf {
        let target = self.path(rel);
        fs::create_dir_all(&target).expect("create fixture directory");
        target
    }

    pub fn write_file(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let target = self.path(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent directory");
        }
        fs::write(&target, bytes).expect("write fixture file");
        target
    }
}

pub fn entry_names(entries: &[FileEntry]) -> Vec<String> {
    entries.iter().map(|e| e.display_name.clone()).collect()
}
