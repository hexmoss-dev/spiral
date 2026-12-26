//! Persisted desktop icon cell positions per display and resolution in
//! `$XDG_STATE_HOME/spiral/desktop-positions`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

use super::placement::{Point, rescale};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Place {
    File(String),
    Special(String),
}

const SPECIAL_GROUP: &str = " special";
const DISPLAY: &str = "display ";
/// Bounds persisted desktop icon coordinate tables across displays and resolutions.
const MAX_POSITIONS_BYTES: u64 = 4 * 1024 * 1024;

pub struct Positions {
    path: PathBuf,
    groups: BTreeMap<String, BTreeMap<String, String>>,
}

impl Positions {
    pub fn default_path() -> PathBuf {
        state_home().join("spiral").join("desktop-positions")
    }

    pub fn open(path: &Path) -> Self {
        let groups = match spiral_vfs_common::read_to_string_bounded(path, MAX_POSITIONS_BYTES) {
            Ok(text) => parse_ini(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                tracing::warn!(
                    "could not read desktop positions from {}: {e}",
                    path.display()
                );
                BTreeMap::new()
            }
        };
        Self {
            path: path.to_owned(),
            groups,
        }
    }

    pub fn kept(
        &self,
        display: &str,
        main: bool,
        size: Point,
        cell: Point,
        margin: f64,
    ) -> HashMap<Place, Point> {
        let sizes: Vec<Point> = self
            .groups
            .keys()
            .filter_map(|group| {
                let (key, sz) = group.strip_prefix(DISPLAY)?.rsplit_once(' ')?;
                (key == display).then(|| parse_size(sz)).flatten()
            })
            .collect();
        if sizes.contains(&size) {
            return self.read(&display_group(display, size));
        }
        if let Some(&from) = sizes
            .iter()
            .min_by(|a, b| distance(**a, size).total_cmp(&distance(**b, size)))
        {
            return rescale(&self.read(&display_group(display, from)), from, size);
        }
        if main {
            self.kept_shared(size, cell, margin)
        } else {
            HashMap::new()
        }
    }

    fn kept_shared(&self, size: Point, cell: Point, margin: f64) -> HashMap<Place, Point> {
        let in_cells = |places: HashMap<Place, Point>| {
            places
                .into_iter()
                .map(|(place, at)| {
                    (
                        place,
                        Point::new((at.x - margin) / cell.x, (at.y - margin) / cell.y),
                    )
                })
                .collect()
        };
        let sizes = |display: bool| {
            self.groups
                .keys()
                .filter_map(move |group| match group.strip_prefix(DISPLAY) {
                    Some(sz) if display => parse_size(sz),
                    None if !display => parse_size(group),
                    _ => None,
                })
        };
        let nearest = |display: bool| {
            sizes(display).min_by(|a, b| distance(*a, size).total_cmp(&distance(*b, size)))
        };
        if sizes(true).any(|kept| kept == size) {
            return self.read(&shared_group(size));
        }
        if let Some(area) = sizes(false)
            .filter(|area| area.x.total_cmp(&size.x).is_eq() && area.y <= size.y)
            .min_by(|a, b| a.y.total_cmp(&b.y))
        {
            return in_cells(self.read(&group_name(area)));
        }
        if let Some(from) = nearest(true) {
            return rescale(&self.read(&shared_group(from)), from, size);
        }
        match nearest(false) {
            Some(from) => in_cells(rescale(&self.read(&group_name(from)), from, size)),
            None => HashMap::new(),
        }
    }

    fn read(&self, group: &str) -> HashMap<Place, Point> {
        let mut out = HashMap::new();
        for (name, special) in [
            (group.to_owned(), false),
            (format!("{group}{SPECIAL_GROUP}"), true),
        ] {
            let Some(entries) = self.groups.get(&name) else {
                continue;
            };
            for (k, v) in entries {
                let decoded = percent_decode_str(k).decode_utf8_lossy().into_owned();
                let Some(point) = parse_point(v) else {
                    continue;
                };
                let place = if special {
                    Place::Special(decoded)
                } else {
                    Place::File(decoded)
                };
                out.insert(place, point);
            }
        }
        out
    }

    pub fn keep(&mut self, display: &str, size: Point, places: &HashMap<Place, Point>) {
        let files = display_group(display, size);
        let specials = format!("{files}{SPECIAL_GROUP}");
        self.groups.remove(&files);
        self.groups.remove(&specials);
        let mut file_map = BTreeMap::new();
        let mut special_map = BTreeMap::new();
        for (place, point) in places {
            let value = format!("{};{}", number(point.x), number(point.y));
            match place {
                Place::File(_) => {
                    file_map.insert(key_of(place), value);
                }
                Place::Special(_) => {
                    special_map.insert(key_of(place), value);
                }
            }
        }
        if !file_map.is_empty() {
            self.groups.insert(files, file_map);
        }
        if !special_map.is_empty() {
            self.groups.insert(specials, special_map);
        }
    }

    pub fn save(&self) {
        let text = format_ini(&self.groups);
        if let Err(e) = meridian_files::write_whole(
            &self.path,
            text.as_bytes(),
            meridian_files::WriteOptions::DEFAULT_SYNCED,
        ) {
            tracing::warn!(
                "could not save desktop positions to {}: {e}",
                self.path.display()
            );
        }
    }
}

pub fn state_home() -> PathBuf {
    meridian_dirs::state_home()
}

pub fn key_of(place: &Place) -> String {
    let raw = match place {
        Place::File(n) | Place::Special(n) => n,
    };
    utf8_percent_encode(raw, NON_ALPHANUMERIC).to_string()
}

pub(crate) fn parse_ini(text: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut groups: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[')
            && let Some(name) = rest.strip_suffix(']')
        {
            current = Some(name.to_owned());
            groups.entry(name.to_owned()).or_default();
        } else if let Some(group) = &current
            && let Some((k, v)) = trimmed.split_once('=')
        {
            groups
                .entry(group.clone())
                .or_default()
                .insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    groups
}

pub(crate) fn format_ini(groups: &BTreeMap<String, BTreeMap<String, String>>) -> String {
    let mut out = String::new();
    for (group, entries) in groups {
        if entries.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push('[');
        out.push_str(group);
        out.push_str("]\n");
        for (k, v) in entries {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
    }
    out
}

fn display_group(display: &str, size: Point) -> String {
    format!("{DISPLAY}{display} {}", group_name(size))
}

fn shared_group(size: Point) -> String {
    format!("{DISPLAY}{}", group_name(size))
}

fn group_name(size: Point) -> String {
    format!("{}x{}", size.x.round() as i64, size.y.round() as i64)
}

fn parse_size(s: &str) -> Option<Point> {
    let (w, h) = s.split_once('x')?;
    Some(Point::new(w.parse().ok()?, h.parse().ok()?))
}

fn parse_point(s: &str) -> Option<Point> {
    let (x, y) = s.split_once(';')?;
    Some(Point::new(x.parse().ok()?, y.parse().ok()?))
}

fn distance(a: Point, b: Point) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

fn number(v: f64) -> String {
    let rounded = (v * 100.0).round() / 100.0;
    if (rounded.fract()).abs() < 1e-6 {
        format!("{}", rounded as i64)
    } else {
        format!("{rounded:.2}")
    }
}

#[cfg(test)]
mod tests;
