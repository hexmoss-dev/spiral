use std::collections::HashMap;
use std::hash::Hash;
use std::time::Duration;

use tokio::time::Instant;

use crate::backend::NodeAttr;

struct TimedValue<V> {
    value: V,
    expires_at: Instant,
}

pub struct MetadataCache {
    ttl: Duration,
    max_entries: usize,
    attrs: HashMap<u64, TimedValue<NodeAttr>>,
    lookups: HashMap<(u64, String), TimedValue<Option<u64>>>,
}

impl MetadataCache {
    pub fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries,
            attrs: HashMap::new(),
            lookups: HashMap::new(),
        }
    }

    pub fn attr(&mut self, ino: u64) -> Option<NodeAttr> {
        lookup_fresh(&mut self.attrs, &ino, Instant::now()).cloned()
    }

    pub fn lookup(&mut self, parent: u64, name: &str) -> Option<Option<u64>> {
        let key = (parent, name.to_owned());
        lookup_fresh(&mut self.lookups, &key, Instant::now()).copied()
    }

    pub fn insert_attr(&mut self, ino: u64, attr: NodeAttr) {
        if self.ttl.is_zero() || self.max_entries == 0 {
            return;
        }
        let now = Instant::now();
        insert_bounded(&mut self.attrs, ino, attr, now, self.ttl, self.max_entries);
    }

    pub fn insert_positive(&mut self, parent: u64, name: &str, ino: u64, attr: NodeAttr) {
        if self.ttl.is_zero() || self.max_entries == 0 {
            return;
        }
        let now = Instant::now();
        insert_bounded(
            &mut self.lookups,
            (parent, name.to_owned()),
            Some(ino),
            now,
            self.ttl,
            self.max_entries,
        );
        insert_bounded(&mut self.attrs, ino, attr, now, self.ttl, self.max_entries);
    }

    pub fn insert_negative(&mut self, parent: u64, name: &str) {
        if self.ttl.is_zero() || self.max_entries == 0 {
            return;
        }
        let now = Instant::now();
        insert_bounded(
            &mut self.lookups,
            (parent, name.to_owned()),
            None,
            now,
            self.ttl,
            self.max_entries,
        );
    }

    pub fn invalidate_attr(&mut self, ino: u64) {
        self.attrs.remove(&ino);
    }

    pub fn invalidate_inode(&mut self, ino: u64) {
        self.attrs.remove(&ino);
        self.lookups.retain(|_, entry| entry.value != Some(ino));
    }

    pub fn invalidate_entry(&mut self, parent: u64, name: &str) {
        self.lookups.remove(&(parent, name.to_owned()));
    }

    pub fn invalidate_dir(&mut self, parent: u64) {
        self.attrs.remove(&parent);
        self.lookups.retain(|(dir, _), _| *dir != parent);
    }

    pub fn clear(&mut self) {
        self.attrs.clear();
        self.lookups.clear();
    }

    pub fn lookup_len(&self) -> usize {
        self.lookups.len()
    }

    pub fn attr_len(&self) -> usize {
        self.attrs.len()
    }
}

fn lookup_fresh<'a, K: Eq + Hash, V>(
    map: &'a mut HashMap<K, TimedValue<V>>,
    key: &K,
    now: Instant,
) -> Option<&'a V> {
    let expired = map.get(key).is_some_and(|entry| entry.expires_at <= now);
    if expired {
        map.remove(key);
        return None;
    }
    map.get(key).map(|entry| &entry.value)
}

fn insert_bounded<K: Eq + Hash + Clone, V>(
    map: &mut HashMap<K, TimedValue<V>>,
    key: K,
    value: V,
    now: Instant,
    ttl: Duration,
    max_entries: usize,
) {
    if !map.contains_key(&key) && map.len() >= max_entries {
        map.retain(|_, entry| entry.expires_at > now);
        if map.len() >= max_entries
            && let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(entry_key, _)| entry_key.clone())
        {
            map.remove(&oldest_key);
        }
    }
    map.insert(
        key,
        TimedValue {
            value,
            expires_at: now + ttl,
        },
    );
}
