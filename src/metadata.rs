//! Sandboxed file metadata reading via `spiral-thumbnailer --probe` and `Facts` formatting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::tr;

use crate::file_utils::FileEntry;

mod display;
mod document;
mod image;
mod media;

use document::{probe_document, probe_pdf};
use image::probe_image;
use media::probe_media;

const LIMIT: Duration = Duration::from_secs(4);
const TEXT_MAX: usize = 200;
const CACHE_ENTRIES: usize = 256;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Facts {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub taken: Option<String>,
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub aperture: Option<f64>,
    pub exposure: Option<f64>,
    pub iso: Option<u32>,
    pub focal: Option<f64>,
    pub duration: Option<u64>,
    pub video: Option<String>,
    pub fps: Option<f64>,
    pub audio: Option<String>,
    pub channels: Option<u32>,
    pub rate: Option<u32>,
    pub bitrate: Option<u32>,
    pub depth: Option<u32>,
    pub audio_tracks: Option<u32>,
    pub subtitles: Option<String>,
    pub subtitle_tracks: Option<u32>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub pages: Option<u32>,
    pub words: Option<u32>,
    pub slides: Option<u32>,
    pub page_width: Option<f64>,
    pub page_height: Option<f64>,
    pub paper: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub genre: Option<String>,
    pub track: Option<u32>,
    pub tracks: Option<u32>,
    pub year: Option<u32>,
}

pub fn kind_of(content_type: &str) -> Option<&'static str> {
    let db = crate::file_utils::mime_db();
    if content_type == "application/pdf" {
        Some("pdf")
    } else if content_type.starts_with("application/vnd.oasis.opendocument.")
        || content_type.starts_with("application/vnd.openxmlformats-officedocument.")
        || content_type == "application/epub+zip"
    {
        Some("document")
    } else if db.is_a(content_type, "image/x-dcraw") {
        Some("raw")
    } else if content_type.starts_with("image/") {
        Some("image")
    } else if content_type.starts_with("audio/") || content_type.starts_with("video/") {
        Some("media")
    } else {
        None
    }
}

/// Run inside the sandbox helper: emit `key<TAB>value` lines for `path`.
pub fn probe(kind: &str, path: &Path) -> String {
    use std::fmt::Write;
    let facts = match kind {
        "image" => probe_image(path, false),
        "raw" => probe_image(path, true),
        "media" => probe_media(path),
        "pdf" => probe_pdf(path),
        "document" => probe_document(path),
        _ => Vec::new(),
    };
    let mut out = String::new();
    for (key, value) in facts {
        let _ = writeln!(out, "{key}\t{}", one_line(&value));
    }
    out
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_owned()
}

type CacheKey = (PathBuf, u64, i64);

fn cache() -> &'static Mutex<HashMap<CacheKey, Option<Arc<Facts>>>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, Option<Arc<Facts>>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Read metadata for `entry` inside the bubblewrap sandbox, cached by `(path, size, mtime)`.
pub async fn read(entry: &FileEntry) -> Option<Arc<Facts>> {
    if entry.is_dir || entry.is_broken_symlink {
        return None;
    }
    let kind = kind_of(&entry.mime_type)?;
    let path = entry.path.clone();
    let mtime = entry.modified.map_or(0, jiff::Timestamp::as_second);
    let key = (path.clone(), entry.size, mtime);
    if let Ok(guard) = cache().lock()
        && let Some(cached) = guard.get(&key)
    {
        return cached.clone();
    }

    let facts = blocking::unblock(move || probe_sandboxed(kind, &path))
        .await
        .map(Arc::new);
    if let Ok(mut guard) = cache().lock() {
        if guard.len() >= CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(key, facts.clone());
    }
    facts
}

/// Runs on a worker thread: how many pages the PDF at `path` has, as `pdfinfo` in the
/// sandbox says.
pub(crate) fn pdf_pages(path: &Path) -> Option<u32> {
    probe_sandboxed("pdf", path)?.pages
}

fn probe_sandboxed(kind: &str, path: &Path) -> Option<Facts> {
    let helper = crate::thumbnails::bundled_helper()?;
    let sandbox = crate::sandbox::command(&helper.to_string_lossy())?;
    let input_seen = Path::new("/tmp/in");
    let mut cmd = std::process::Command::new(&sandbox.argv[0]);
    cmd.args(&sandbox.argv[1..]);
    cmd.arg("--ro-bind").arg(path).arg(input_seen);
    cmd.arg("--")
        .arg(&helper)
        .args(["--probe", kind])
        .arg(input_seen);
    let ran = crate::sandbox::run_bounded(&mut cmd, sandbox.seccomp, LIMIT).ok()?;
    if !ran.ok {
        return None;
    }
    let text = String::from_utf8_lossy(&ran.stdout);
    let facts = parse(&text);
    (facts != Facts::default()).then_some(facts)
}

pub fn parse(text: &str) -> Facts {
    let mut f = Facts::default();
    let clean = |s: &str| {
        let out: String = s
            .chars()
            .filter(|c| !c.is_control())
            .take(TEXT_MAX)
            .collect();
        let trimmed = out.trim().to_owned();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    let num_f64 = |s: &str| s.parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0);
    for line in text.lines() {
        let Some((key, val)) = line.split_once('\t') else {
            continue;
        };
        let val = val.trim();
        match key {
            "width" => f.width = val.parse().ok(),
            "height" => f.height = val.parse().ok(),
            "taken" => f.taken = clean(val),
            "camera" => f.camera = clean(val),
            "lens" => f.lens = clean(val),
            "aperture" => f.aperture = num_f64(val),
            "exposure" => f.exposure = num_f64(val),
            "iso" => f.iso = val.parse().ok(),
            "focal" => f.focal = num_f64(val),
            "duration" => f.duration = val.parse().ok(),
            "video" => f.video = clean(val),
            "fps" => f.fps = num_f64(val),
            "audio" => f.audio = clean(val),
            "channels" => f.channels = val.parse().ok(),
            "rate" => f.rate = val.parse().ok(),
            "bitrate" => f.bitrate = val.parse().ok(),
            "depth" => f.depth = val.parse().ok(),
            "audio_tracks" => f.audio_tracks = val.parse().ok(),
            "subtitles" => f.subtitles = clean(val),
            "subtitle_tracks" => f.subtitle_tracks = val.parse().ok(),
            "title" => f.title = clean(val),
            "author" => f.author = clean(val),
            "pages" => f.pages = val.parse().ok(),
            "words" => f.words = val.parse().ok(),
            "slides" => f.slides = val.parse().ok(),
            "page_width" => f.page_width = num_f64(val),
            "page_height" => f.page_height = num_f64(val),
            "paper" => f.paper = clean(val),
            "artist" => f.artist = clean(val),
            "album" => f.album = clean(val),
            "album_artist" => f.album_artist = clean(val),
            "genre" => f.genre = clean(val),
            "track" => f.track = val.parse().ok(),
            "tracks" => f.tracks = val.parse().ok(),
            "year" => f.year = val.parse().ok(),
            _ => {}
        }
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_key_tab_value_facts() {
        let raw = "width\t4000\nheight\t3000\ncamera\tFujifilm X-T5\naperture\t2.8\n";
        let facts = parse(raw);
        assert_eq!(facts.width, Some(4000));
        assert_eq!(facts.height, Some(3000));
        assert_eq!(facts.camera.as_deref(), Some("Fujifilm X-T5"));
        assert_eq!(facts.aperture, Some(2.8));
        assert_ne!(facts.rows(true), Vec::new());
        let rows_24 = Facts {
            taken: Some("2026-05-10T14:35:00".into()),
            ..Facts::default()
        }
        .rows(true);
        let rows_12 = Facts {
            taken: Some("2026-05-10T14:35:00".into()),
            ..Facts::default()
        }
        .rows(false);
        assert!(rows_24.iter().any(|(_, v)| v == "2026-05-10, 14:35"));
        assert!(rows_12.iter().any(|(_, v)| v == "2026-05-10, 2:35 PM"));
    }

    #[test]
    fn header_size_rejects_short_jpeg_segment_length() {
        let malformed = [0xff, 0xd8, 0xff, 0xe1, 0x00, 0x01, 0xff, 0xc0];
        assert_eq!(image::header_size(&malformed), None);
    }
}
