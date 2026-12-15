use std::collections::HashMap;
use std::env;
use std::path::{Path, PathBuf};

use spiral_vfs_fuse::{RemoteId, VfsError, VfsResult, validate_entry_name};

const ROOT_NODE_ID: u64 = 1;

pub struct PathTable {
    next_id: u64,
    id_to_path: HashMap<u64, String>,
    path_to_id: HashMap<String, u64>,
}

impl PathTable {
    pub fn new(root_path: String) -> Self {
        let mut id_to_path = HashMap::new();
        let mut path_to_id = HashMap::new();
        id_to_path.insert(ROOT_NODE_ID, root_path.clone());
        path_to_id.insert(root_path, ROOT_NODE_ID);
        Self {
            next_id: ROOT_NODE_ID + 1,
            id_to_path,
            path_to_id,
        }
    }

    pub fn root_id() -> RemoteId {
        RemoteId::from_u64(ROOT_NODE_ID)
    }

    pub fn path_of(&self, id: &RemoteId) -> VfsResult<String> {
        let raw: [u8; 8] = id
            .as_bytes()
            .try_into()
            .map_err(|_| VfsError::InvalidInput("invalid remote node identifier length".into()))?;
        let node_id = u64::from_le_bytes(raw);
        self.id_to_path
            .get(&node_id)
            .cloned()
            .ok_or(VfsError::Stale)
    }

    pub fn intern(&mut self, path: String) -> RemoteId {
        if let Some(&existing) = self.path_to_id.get(&path) {
            return RemoteId::from_u64(existing);
        }
        self.insert_new(path)
    }

    pub fn allocate_fresh(&mut self, path: String) -> RemoteId {
        if let Some(previous) = self.path_to_id.remove(&path)
            && previous != ROOT_NODE_ID
        {
            self.id_to_path.remove(&previous);
        }
        self.insert_new(path)
    }

    pub fn remove(&mut self, path: &str) {
        if let Some(removed) = self.path_to_id.remove(path)
            && removed != ROOT_NODE_ID
        {
            self.id_to_path.remove(&removed);
        }
    }

    pub fn forget_id(&mut self, id: &RemoteId) {
        let Ok(raw): Result<[u8; 8], _> = id.as_bytes().try_into() else {
            return;
        };
        let node_id = u64::from_le_bytes(raw);
        if node_id == ROOT_NODE_ID {
            return;
        }
        if let Some(path) = self.id_to_path.remove(&node_id)
            && self.path_to_id.get(&path) == Some(&node_id)
        {
            self.path_to_id.remove(&path);
        }
    }

    pub fn rename(&mut self, old_path: &str, new_path: &str) {
        if old_path == new_path {
            return;
        }
        self.remove(new_path);
        let updates: Vec<(u64, String, String)> = self
            .id_to_path
            .iter()
            .filter(|&(&id, _)| id != ROOT_NODE_ID)
            .filter_map(|(&id, current)| {
                let updated = remap_renamed_path(current, old_path, new_path)?;
                Some((id, current.clone(), updated))
            })
            .collect();
        for (id, previous, _) in &updates {
            if self.path_to_id.get(previous) == Some(id) {
                self.path_to_id.remove(previous);
            }
        }
        for (id, _, updated) in updates {
            self.path_to_id.insert(updated.clone(), id);
            self.id_to_path.insert(id, updated);
        }
    }

    fn insert_new(&mut self, path: String) -> RemoteId {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("monotonic 64-bit node identifier exhausted");
        self.id_to_path.insert(id, path.clone());
        self.path_to_id.insert(path, id);
        RemoteId::from_u64(id)
    }
}

pub fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    let Some(base) = home else {
        return PathBuf::from(raw);
    };
    if raw == "~" {
        return base.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return base.join(rest);
    }
    PathBuf::from(raw)
}

pub fn initial_root_path(uri_path: &str) -> Option<String> {
    if uri_path.is_empty() {
        None
    } else {
        Some(normalize_remote_path(uri_path))
    }
}

pub fn normalize_remote_path(raw: &str) -> String {
    let mut segments = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            part => segments.push(part),
        }
    }
    if segments.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", segments.join("/"))
    }
}

pub fn join_child_str(parent: &str, name: &str) -> String {
    if parent == "/" {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    }
}

pub fn join_child_path(parent_path: &str, name: &str) -> VfsResult<String> {
    if parent_path.is_empty() || parent_path.contains('\0') || !parent_path.starts_with('/') {
        return Err(VfsError::InvalidInput(format!(
            "invalid remote path: {parent_path:?}"
        )));
    }
    let valid_name = validate_entry_name(name)?;
    Ok(join_child_str(parent_path, valid_name))
}

pub fn remap_renamed_path(current: &str, old_path: &str, new_path: &str) -> Option<String> {
    if current == old_path {
        return Some(new_path.to_owned());
    }
    let prefix = if old_path == "/" {
        current.strip_prefix('/')?
    } else {
        current.strip_prefix(old_path)?.strip_prefix('/')?
    };
    Some(join_child_str(new_path, prefix))
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern_chars: Vec<char> = pattern.chars().collect();
    let input_chars: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star_idx = None;
    let mut match_idx = 0;

    while ti < input_chars.len() {
        if pi < pattern_chars.len()
            && (pattern_chars[pi] == '?' || pattern_chars[pi] == input_chars[ti])
        {
            pi += 1;
            ti += 1;
        } else if pi < pattern_chars.len() && pattern_chars[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < pattern_chars.len() && pattern_chars[pi] == '*' {
        pi += 1;
    }
    pi == pattern_chars.len()
}
