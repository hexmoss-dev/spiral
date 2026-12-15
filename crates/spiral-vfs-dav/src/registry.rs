use std::collections::HashMap;
use std::sync::Mutex;

use spiral_vfs_fuse::{RemoteId, VfsError, VfsResult};

struct RegistryInner {
    next_id: u64,
    id_to_path: HashMap<RemoteId, String>,
    path_to_id: HashMap<String, RemoteId>,
}

/// Maps monotonic opaque backend IDs to decoded mount-relative paths across renames.
pub(crate) struct PathRegistry {
    inner: Mutex<RegistryInner>,
}

impl PathRegistry {
    pub(crate) fn create() -> Self {
        let root_id = RemoteId::root();
        let mut id_to_path = HashMap::new();
        let mut path_to_id = HashMap::new();
        id_to_path.insert(root_id.clone(), "/".to_owned());
        path_to_id.insert("/".to_owned(), root_id);
        Self {
            inner: Mutex::new(RegistryInner {
                next_id: 2,
                id_to_path,
                path_to_id,
            }),
        }
    }

    pub(crate) fn existing_id(&self, path: &str) -> VfsResult<Option<RemoteId>> {
        Ok(self.lock()?.path_to_id.get(path).cloned())
    }

    pub(crate) fn id_for_path(&self, path: &str) -> VfsResult<RemoteId> {
        let mut guard = self.lock()?;
        if let Some(existing) = guard.path_to_id.get(path) {
            return Ok(existing.clone());
        }
        let raw_id = guard.next_id;
        guard.next_id = guard
            .next_id
            .checked_add(1)
            .ok_or_else(|| VfsError::Io("remote path identifier space exhausted".to_owned()))?;
        let id = RemoteId::from_u64(raw_id);
        guard.id_to_path.insert(id.clone(), path.to_owned());
        guard.path_to_id.insert(path.to_owned(), id.clone());
        Ok(id)
    }

    pub(crate) fn path_for_id(&self, id: &RemoteId) -> VfsResult<String> {
        self.lock()?
            .id_to_path
            .get(id)
            .cloned()
            .ok_or(VfsError::Stale)
    }

    pub(crate) fn remove_subtree(&self, target: &str) -> VfsResult<()> {
        if target == "/" {
            return Ok(());
        }
        let mut guard = self.lock()?;
        detach_subtree(&mut guard, target);
        Ok(())
    }

    pub(crate) fn forget_id(&self, id: &RemoteId) {
        if *id == RemoteId::root() {
            return;
        }
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        if let Some(path) = guard.id_to_path.remove(id)
            && guard.path_to_id.get(&path) == Some(id)
        {
            guard.path_to_id.remove(&path);
        }
    }

    pub(crate) fn rename_subtree(&self, source: &str, destination: &str) -> VfsResult<()> {
        if source == destination || source == "/" || destination == "/" {
            return Ok(());
        }
        let mut guard = self.lock()?;
        detach_subtree(&mut guard, destination);
        let prefix = format!("{source}/");
        let affected: Vec<(String, RemoteId)> = guard
            .path_to_id
            .iter()
            .filter(|(path, _)| path.as_str() == source || path.starts_with(&prefix))
            .map(|(path, id)| (path.clone(), id.clone()))
            .collect();
        for (old_path, id) in affected {
            guard.path_to_id.remove(&old_path);
            let relocated = if old_path == source {
                destination.to_owned()
            } else {
                format!("{destination}{}", &old_path[source.len()..])
            };
            guard.id_to_path.insert(id.clone(), relocated.clone());
            guard.path_to_id.insert(relocated, id);
        }
        Ok(())
    }

    fn lock(&self) -> VfsResult<std::sync::MutexGuard<'_, RegistryInner>> {
        self.inner
            .lock()
            .map_err(|_| VfsError::Io("path registry lock poisoned".to_owned()))
    }
}

fn detach_subtree(guard: &mut RegistryInner, target: &str) {
    let prefix = format!("{target}/");
    let removed: Vec<String> = guard
        .path_to_id
        .keys()
        .filter(|path| path.as_str() == target || path.starts_with(&prefix))
        .cloned()
        .collect();
    for path in removed {
        if let Some(id) = guard.path_to_id.remove(&path) {
            guard.id_to_path.remove(&id);
        }
    }
}
