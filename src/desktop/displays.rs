//! Multi-display desktop icon ownership: each icon belongs to one display and visits
//! the main display when its home display is disconnected.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;

use super::placement::Point;
use super::positions::{Place, format_ini, key_of, parse_ini, state_home};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    pub model: String,
    pub port: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    key: String,
    model: String,
    port: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    keys: Vec<String>,
    main: Option<String>,
    every: bool,
}

impl Layout {
    pub fn new(connected: &[(String, Point)], chosen: Option<&str>, every: bool) -> Self {
        let mut ordered: Vec<&(String, Point)> = connected.iter().collect();
        ordered.sort_by(|(_, a), (_, b)| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
        let keys: Vec<String> = ordered.into_iter().map(|(key, _)| key.clone()).collect();
        let main = chosen
            .filter(|chosen| keys.iter().any(|key| key == chosen))
            .map(str::to_owned)
            .or_else(|| keys.first().cloned());
        Self { keys, main, every }
    }

    pub fn main(&self) -> Option<&str> {
        self.main.as_deref()
    }

    pub fn shown(&self) -> Vec<&str> {
        self.keys
            .iter()
            .map(String::as_str)
            .filter(|key| self.every || Some(*key) == self.main())
            .collect()
    }

    pub fn shown_on<'a>(&'a self, home: Option<&'a str>) -> Option<&'a str> {
        match home {
            Some(home) if self.shown().contains(&home) => Some(home),
            _ => self.main(),
        }
    }
}

pub struct Displays {
    path: PathBuf,
    records: Vec<Record>,
    homes: HashMap<Place, String>,
}

const HOMES: &str = "homes";
const SPECIAL_HOMES: &str = "homes special";
const DISPLAY: &str = "display ";
/// Bounds persisted monitor records and desktop icon display assignments.
const MAX_DISPLAYS_BYTES: u64 = 1024 * 1024;

impl Displays {
    pub fn default_path() -> PathBuf {
        state_home().join("spiral").join("desktop-displays")
    }

    pub fn open(path: &Path) -> Self {
        let groups = match spiral_vfs_common::read_to_string_bounded(path, MAX_DISPLAYS_BYTES) {
            Ok(text) => parse_ini(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                tracing::warn!(
                    "could not read desktop displays from {}: {e}",
                    path.display()
                );
                BTreeMap::new()
            }
        };
        let mut records = Vec::new();
        for (group, entries) in &groups {
            let Some(key) = group.strip_prefix(DISPLAY) else {
                continue;
            };
            records.push(Record {
                key: key.to_owned(),
                model: entries.get("model").cloned().unwrap_or_default(),
                port: entries.get("port").cloned().unwrap_or_default(),
            });
        }
        let mut homes = HashMap::new();
        for (group, special) in [(HOMES, false), (SPECIAL_HOMES, true)] {
            let Some(entries) = groups.get(group) else {
                continue;
            };
            for (escaped, home) in entries {
                let name = percent_decode_str(escaped).decode_utf8_lossy().into_owned();
                let place = if special {
                    Place::Special(name)
                } else {
                    Place::File(name)
                };
                homes.insert(place, home.clone());
            }
        }
        Self {
            path: path.to_owned(),
            records,
            homes,
        }
    }

    pub fn recognise(&mut self, connected: &[Monitor]) -> Vec<String> {
        let mut keys: Vec<Option<String>> = vec![None; connected.len()];
        let mut taken = vec![false; self.records.len()];
        let mut find = |same_port: bool, keys: &mut Vec<Option<String>>| {
            for (at, monitor) in connected.iter().enumerate() {
                if keys[at].is_some() {
                    continue;
                }
                let found = self.records.iter().enumerate().position(|(i, record)| {
                    !taken[i]
                        && record.model == monitor.model
                        && (!same_port || record.port == monitor.port)
                });
                if let Some(i) = found {
                    taken[i] = true;
                    self.records[i].port.clone_from(&monitor.port);
                    keys[at] = Some(self.records[i].key.clone());
                }
            }
        };
        find(true, &mut keys);
        find(false, &mut keys);
        for (at, monitor) in connected.iter().enumerate() {
            if keys[at].is_some() {
                continue;
            }
            let base = if monitor.model.is_empty() {
                monitor.port.clone()
            } else {
                format!("{} ({})", monitor.model, monitor.port)
            };
            let mut key = base.clone();
            let mut n = 2usize;
            while self.records.iter().any(|r| r.key == key) {
                key = format!("{base} #{n}");
                n += 1;
            }
            self.records.push(Record {
                key: key.clone(),
                model: monitor.model.clone(),
                port: monitor.port.clone(),
            });
            keys[at] = Some(key);
        }
        keys.into_iter().flatten().collect()
    }

    pub fn known_keys(&self) -> Vec<String> {
        self.records.iter().map(|r| r.key.clone()).collect()
    }

    pub fn home(&self, place: &Place) -> Option<&str> {
        self.homes.get(place).map(String::as_str)
    }

    pub fn set_home(&mut self, place: Place, display: String) {
        self.homes.insert(place, display);
    }

    pub fn save(&self) {
        let mut groups: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for rec in &self.records {
            let mut map = BTreeMap::new();
            map.insert("model".into(), rec.model.clone());
            map.insert("port".into(), rec.port.clone());
            groups.insert(format!("{DISPLAY}{}", rec.key), map);
        }
        let mut file_homes = BTreeMap::new();
        let mut special_homes = BTreeMap::new();
        for (place, home) in &self.homes {
            match place {
                Place::File(_) => {
                    file_homes.insert(key_of(place), home.clone());
                }
                Place::Special(_) => {
                    special_homes.insert(key_of(place), home.clone());
                }
            }
        }
        if !file_homes.is_empty() {
            groups.insert(HOMES.into(), file_homes);
        }
        if !special_homes.is_empty() {
            groups.insert(SPECIAL_HOMES.into(), special_homes);
        }
        let text = format_ini(&groups);
        if let Err(e) = meridian_files::write_whole(
            &self.path,
            text.as_bytes(),
            meridian_files::WriteOptions::DEFAULT_SYNCED,
        ) {
            tracing::warn!(
                "could not save desktop displays to {}: {e}",
                self.path.display()
            );
        }
    }
}

#[cfg(test)]
mod tests;
