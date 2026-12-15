use std::collections::HashMap;

use spiral_vfs_fuse::{RemoteId, VfsError, VfsResult};

use crate::path::{join_relative, normalize_case_key};

const ROOT_NODE_NUM: u64 = 1;

#[derive(Debug, Clone)]
struct NodeRecord {
    canonical_rel: String,
    folded_key: String,
    index_number: Option<u64>,
}

/// Maps stable opaque remote IDs to mount-relative paths while preserving server casing.
pub struct PathCatalog {
    next_id: u64,
    by_id: HashMap<RemoteId, NodeRecord>,
    by_key: HashMap<String, Vec<RemoteId>>,
}

impl PathCatalog {
    pub fn new() -> Self {
        let root_id = Self::root_id();
        let mut by_id = HashMap::new();
        let mut by_key = HashMap::new();
        by_id.insert(
            root_id.clone(),
            NodeRecord {
                canonical_rel: String::new(),
                folded_key: String::new(),
                index_number: None,
            },
        );
        by_key.insert(String::new(), vec![root_id]);
        Self {
            next_id: ROOT_NODE_NUM + 1,
            by_id,
            by_key,
        }
    }

    pub fn root_id() -> RemoteId {
        RemoteId::from_u64(ROOT_NODE_NUM)
    }

    pub fn path_for(&self, id: &RemoteId) -> VfsResult<String> {
        self.by_id
            .get(id)
            .map(|record| record.canonical_rel.clone())
            .ok_or(VfsError::Stale)
    }

    pub fn child_path(&self, parent: &RemoteId, name: &str) -> VfsResult<String> {
        let parent_rel = self.path_for(parent)?;
        join_relative(&parent_rel, name)
    }

    pub fn register(
        &mut self,
        rel_path: &str,
        index_number: Option<u64>,
        authoritative_case: bool,
    ) -> VfsResult<RemoteId> {
        if rel_path.is_empty() {
            if let Some(root) = self.by_id.get_mut(&Self::root_id())
                && index_number.is_some()
            {
                root.index_number = index_number;
            }
            return Ok(Self::root_id());
        }
        let folded = normalize_case_key(rel_path);
        if let Some(matched) = self.find_match(&folded, rel_path, index_number) {
            if let Some(record) = self.by_id.get_mut(&matched) {
                if authoritative_case {
                    rel_path.clone_into(&mut record.canonical_rel);
                }
                if index_number.is_some() {
                    record.index_number = index_number;
                }
            }
            return Ok(matched);
        }
        // Detach a stale exact-path record when the server reports a different file index.
        if index_number.is_some() {
            self.remove_exact_key(&folded, rel_path);
        }
        self.insert_fresh(rel_path.to_owned(), folded, index_number)
    }

    pub fn register_created(&mut self, rel_path: &str) -> VfsResult<RemoteId> {
        if rel_path.is_empty() {
            return Ok(Self::root_id());
        }
        let folded = normalize_case_key(rel_path);
        self.remove_exact_key(&folded, rel_path);
        self.insert_fresh(rel_path.to_owned(), folded, None)
    }

    pub fn remove_child(&mut self, parent: &RemoteId, name: &str) -> VfsResult<()> {
        let parent_rel = self.path_for(parent)?;
        let candidate = join_relative(&parent_rel, name)?;
        let folded = normalize_case_key(&candidate);
        if let Some(removed) = self.take_matching_id(&folded, &candidate) {
            self.by_id.remove(&removed);
        }
        Ok(())
    }

    pub fn forget_id(&mut self, id: &RemoteId) {
        if *id == Self::root_id() {
            return;
        }
        let Some(record) = self.by_id.remove(id) else {
            return;
        };
        if let Some(bucket) = self.by_key.get_mut(&record.folded_key) {
            bucket.retain(|entry| entry != id);
            if bucket.is_empty() {
                self.by_key.remove(&record.folded_key);
            }
        }
    }

    pub fn rename_path(&mut self, old_rel: &str, new_rel: &str) {
        let old_folded = normalize_case_key(old_rel);
        let new_folded = normalize_case_key(new_rel);
        if old_folded != new_folded
            && let Some(displaced) = self.take_matching_id(&new_folded, new_rel)
        {
            self.by_id.remove(&displaced);
        }
        let Some(moved_id) = self.take_matching_id(&old_folded, old_rel) else {
            return;
        };
        if let Some(record) = self.by_id.get_mut(&moved_id) {
            new_rel.clone_into(&mut record.canonical_rel);
            new_folded.clone_into(&mut record.folded_key);
        }
        self.by_key.entry(new_folded).or_default().push(moved_id);
        self.rewrite_descendants(&old_folded, new_rel);
    }

    fn find_match(
        &self,
        folded: &str,
        rel_path: &str,
        index_number: Option<u64>,
    ) -> Option<RemoteId> {
        let ids = self.by_key.get(folded)?;
        for id in ids {
            if let Some(record) = self.by_id.get(id)
                && record.canonical_rel == rel_path
            {
                return compatible_index(record.index_number, index_number).then(|| id.clone());
            }
        }
        ids.iter().find_map(|id| {
            let record = self.by_id.get(id)?;
            compatible_index(record.index_number, index_number).then(|| id.clone())
        })
    }

    fn insert_fresh(
        &mut self,
        canonical_rel: String,
        folded_key: String,
        index_number: Option<u64>,
    ) -> VfsResult<RemoteId> {
        let num = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("SMB path catalog exhausted".to_owned()))?;
        let id = RemoteId::from_u64(num);
        self.by_id.insert(
            id.clone(),
            NodeRecord {
                canonical_rel,
                folded_key: folded_key.clone(),
                index_number,
            },
        );
        self.by_key.entry(folded_key).or_default().push(id.clone());
        Ok(id)
    }

    fn remove_exact_key(&mut self, folded: &str, rel_path: &str) {
        let mut remove_bucket = false;
        if let Some(ids) = self.by_key.get_mut(folded) {
            ids.retain(|id| {
                let is_exact = self
                    .by_id
                    .get(id)
                    .is_some_and(|record| record.canonical_rel == rel_path);
                if is_exact {
                    self.by_id.remove(id);
                }
                !is_exact
            });
            remove_bucket = ids.is_empty();
        }
        if remove_bucket {
            self.by_key.remove(folded);
        }
    }

    fn take_matching_id(&mut self, folded: &str, rel_path: &str) -> Option<RemoteId> {
        let ids = self.by_key.get_mut(folded)?;
        let pos = ids
            .iter()
            .position(|id| {
                self.by_id
                    .get(id)
                    .is_some_and(|record| record.canonical_rel == rel_path)
            })
            .or_else(|| (ids.len() == 1).then_some(0))?;
        let removed = ids.remove(pos);
        if ids.is_empty() {
            self.by_key.remove(folded);
        }
        Some(removed)
    }

    fn rewrite_descendants(&mut self, old_folded: &str, new_rel: &str) {
        let prefix = format!("{old_folded}/");
        let old_depth = old_folded.split('/').count();
        let descendants: Vec<RemoteId> = self
            .by_id
            .iter()
            .filter(|(_, record)| record.folded_key.starts_with(&prefix))
            .map(|(id, _)| id.clone())
            .collect();
        for id in descendants {
            let Some(record) = self.by_id.get_mut(&id) else {
                continue;
            };
            let suffix: Vec<&str> = record.canonical_rel.split('/').skip(old_depth).collect();
            let updated_rel = if suffix.is_empty() {
                new_rel.to_owned()
            } else {
                format!("{new_rel}/{}", suffix.join("/"))
            };
            let updated_folded = normalize_case_key(&updated_rel);
            let previous_folded = std::mem::replace(&mut record.folded_key, updated_folded.clone());
            record.canonical_rel = updated_rel;
            if let Some(bucket) = self.by_key.get_mut(&previous_folded) {
                bucket.retain(|entry| entry != &id);
                if bucket.is_empty() {
                    self.by_key.remove(&previous_folded);
                }
            }
            self.by_key.entry(updated_folded).or_default().push(id);
        }
    }
}

fn compatible_index(existing: Option<u64>, incoming: Option<u64>) -> bool {
    match (existing, incoming) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    }
}
