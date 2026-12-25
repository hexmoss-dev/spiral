//! Desktop icon placement, multi-display layout, persisted positions, and special items.

use std::path::PathBuf;

use meridian_files::user::{self, Folder};

pub mod displays;
pub mod placement;
pub mod positions;
pub mod specials;

/// The user's desktop folder (`~/Desktop` by default), created if missing.
pub fn desktop_dir() -> PathBuf {
    let path =
        user::folder(Folder::Desktop).unwrap_or_else(|| meridian_dirs::home().join("Desktop"));
    let _ = std::fs::create_dir_all(&path);
    path
}
