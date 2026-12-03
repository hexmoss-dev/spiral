//! The XDG Templates folder (`XDG_TEMPLATES_DIR`), which fills the "New Document" menu.

use std::path::{Path, PathBuf};

use meridian_files::user::{self, Folder};

#[derive(Debug, Clone)]
pub enum Entry {
    File { name: String, path: PathBuf },
    Folder { name: String, children: Vec<Entry> },
}

const PER_FOLDER: usize = 30;
const MAX_DEPTH: u32 = 5;

fn folder() -> Option<PathBuf> {
    let path = user::folder(Folder::Templates)?;
    (path != meridian_dirs::home() && path.is_dir()).then_some(path)
}

#[derive(Debug, Clone)]
pub struct TemplateItem {
    pub label: String,
    pub path: PathBuf,
}

pub fn list() -> Vec<TemplateItem> {
    fn collect(items: &[Entry], prefix: &str, out: &mut Vec<TemplateItem>) {
        for item in items {
            match item {
                Entry::File { name, path } => {
                    let label = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    out.push(TemplateItem {
                        label,
                        path: path.clone(),
                    });
                }
                Entry::Folder { name, children } => {
                    let next = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    collect(children, &next, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    collect(&entries(), "", &mut out);
    out
}

pub fn entries() -> Vec<Entry> {
    let Some(root) = folder() else {
        return Vec::new();
    };
    scan(&root, MAX_DEPTH)
}

fn scan(dir: &Path, depth: u32) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut items: Vec<(String, PathBuf, bool)> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let path = e.path();
            let is_dir = path.is_dir();
            Some((name, path, is_dir))
        })
        .collect();
    items.sort_by(|a, b| crate::file_utils::natural_cmp(&a.0, &b.0));

    let mut out = Vec::new();
    for (name, path, is_dir) in items.into_iter().take(PER_FOLDER) {
        if is_dir {
            if depth == 0 {
                continue;
            }
            let children = scan(&path, depth - 1);
            if !children.is_empty() {
                out.push(Entry::Folder { name, children });
            }
        } else {
            out.push(Entry::File { name, path });
        }
    }
    out
}
