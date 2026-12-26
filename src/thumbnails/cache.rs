use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use md5::{Digest, Md5};

use super::SEQ;

/// The eight bytes every PNG starts with.
pub(super) const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Largest thumbnail PNG read back to insert `Thumb::URI` and `Thumb::MTime` chunks.
const MAX_STAMP_PNG_BYTES: u64 = 16 * 1024 * 1024;

struct CacheDirs {
    root: PathBuf,
    fail: PathBuf,
    large: PathBuf,
    xx_large: PathBuf,
    x_large: PathBuf,
    normal: PathBuf,
}

fn cache_dirs() -> &'static CacheDirs {
    static DIRS: OnceLock<CacheDirs> = OnceLock::new();
    DIRS.get_or_init(|| {
        let root = meridian_dirs::cache_home().join("thumbnails");
        CacheDirs {
            fail: root.join("fail").join("spiral"),
            large: root.join("large"),
            xx_large: root.join("xx-large"),
            x_large: root.join("x-large"),
            normal: root.join("normal"),
            root,
        }
    })
}

/// Path in `$XDG_CACHE_HOME/thumbnails/large` where a thumbnail for `uri` lives.
pub fn cache_path(uri: &str) -> PathBuf {
    cache_dirs().large.join(cache_name(uri))
}

fn cache_name(uri: &str) -> String {
    use std::fmt::Write;
    let mut name = String::with_capacity(36);
    for byte in Md5::digest(uri.as_bytes()) {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".png");
    name
}

/// What the freedesktop cache holds for a file: a thumbnail made for this version of it,
/// a note that making one failed, or nothing.
pub(super) enum Cached {
    Png(PathBuf),
    Failed,
    Missing,
}

pub(super) fn cached_thumbnail(uri: &str, mtime: u64) -> Cached {
    let dirs = cache_dirs();
    let name = cache_name(uri);
    let large = dirs.large.join(&name);
    if stamped_for(&large, mtime) {
        return Cached::Png(large);
    }
    // A file that has already defeated a thumbnailer is not handed to one again on every
    // start. Only Spiral's own notes count: the spec keeps them per program because
    // programs draw with different tools, and a file another program gave up on before a
    // codec was installed is not one this one cannot draw.
    if stamped_for(&dirs.fail.join(&name), mtime) {
        return Cached::Failed;
    }
    for dir in [&dirs.xx_large, &dirs.x_large, &dirs.normal] {
        let png = dir.join(&name);
        if stamped_for(&png, mtime) {
            return Cached::Png(png);
        }
    }
    Cached::Missing
}

/// Whether `mtime` is this second or the one before, as the clock has it now.
pub(super) fn recent(mtime: u64) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    now <= mtime.saturating_add(1)
}

/// Whether the file at `path` is still as it was when its row was read: written in the
/// same second, and as long.
pub(super) fn still(path: &Path, mtime: u64, size: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).is_ok_and(|meta| meta.mtime().max(0) as u64 == mtime && meta.len() == size)
}

fn fail_path(name: &str) -> PathBuf {
    cache_dirs().fail.join(name)
}

/// Leave a note that this file cannot be drawn, so the next run does not try again. The
/// note is a one-pixel PNG carrying the name and time of the file, which is what makes it
/// stale when the file is written again.
pub(super) fn remember_failure(uri: &str, mtime: u64) {
    let png = fail_path(&cache_name(uri));
    let Some(dir) = png.parent() else { return };
    if private_dir(dir).is_err() {
        return;
    }
    let mut blank = Vec::new();
    let encoded = image::RgbaImage::new(1, 1).write_to(
        &mut std::io::Cursor::new(&mut blank),
        image::ImageFormat::Png,
    );
    if encoded.is_ok()
        && let Some(note) = with_text(&blank, uri, mtime)
    {
        let _ = replace_private(&png, "fail.png", &note);
    }
}

fn replace_private(target: &Path, suffix: &str, bytes: &[u8]) -> bool {
    let Some(parent) = target.parent() else {
        return false;
    };
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".spiral-tmp-{}-{seq}.{suffix}", std::process::id()));
    if write_new(&tmp, bytes) && fs::rename(&tmp, target).is_ok() {
        return true;
    }
    let _ = fs::remove_file(&tmp);
    false
}

/// Whether `png` is a thumbnail carrying the `Thumb::MTime` of a file last changed at
/// `mtime`, which is what the spec calls valid. The text chunks sit at the head of the
/// file, so this reads a few kilobytes and decodes nothing.
pub(super) fn stamped_for(png: &Path, mtime: u64) -> bool {
    thumb_mtime(png) == Some(mtime)
}

pub(super) fn thumb_mtime(png: &Path) -> Option<u64> {
    let mut head = [0u8; 8192];
    let mut file = fs::File::open(png).ok()?;
    let read = std::io::Read::read(&mut file, &mut head).ok()?;
    let head = &head[..read];
    if !head.starts_with(PNG_SIGNATURE) {
        return None;
    }
    let mut at = 8;
    while at + 8 <= head.len() {
        let len = u32::from_be_bytes(head[at..at + 4].try_into().ok()?) as usize;
        let kind = &head[at + 4..at + 8];
        // Everything a thumbnail says about itself comes before the pixels.
        if kind == b"IDAT" || kind == b"IEND" {
            return None;
        }
        let start = at + 8;
        let end = start.checked_add(len)?;
        if end > head.len() {
            return None;
        }
        if kind == b"tEXt"
            && let Some(stamp) = head[start..end].strip_prefix(b"Thumb::MTime\0")
        {
            return std::str::from_utf8(stamp).ok()?.trim().parse().ok();
        }
        at = end + 4;
    }
    None
}

/// Write the `Thumb::URI` and `Thumb::MTime` a thumbnailer's PNG was made for, straight into
/// the file as PNG text chunks: a read and a write of a few tens of kilobytes, where
/// decoding and encoding it again would be most of the work of making it. A file that is
/// not a PNG they can go into is no thumbnail.
pub(super) fn stamp(png: &Path, uri: &str, mtime: u64) -> bool {
    crate::sandbox::read_output(png, MAX_STAMP_PNG_BYTES)
        .and_then(|bytes| with_text(&bytes, uri, mtime))
        .is_some_and(|stamped| replace_private(png, "stamp.png", &stamped))
}

/// `bytes` with the two text chunks put in after the header, or None if it does not begin
/// like a PNG whose header is where the format says it is.
pub(super) fn with_text(bytes: &[u8], uri: &str, mtime: u64) -> Option<Vec<u8>> {
    // Signature, then IHDR: length (13), type, thirteen bytes of it, and the checksum.
    const AFTER_HEADER: usize = 8 + 4 + 4 + 13 + 4;
    if bytes.len() < AFTER_HEADER
        || !bytes.starts_with(PNG_SIGNATURE)
        || &bytes[8..16] != b"\x00\x00\x00\x0dIHDR"
    {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() + 128);
    out.extend_from_slice(&bytes[..AFTER_HEADER]);
    for (key, value) in [("Thumb::URI", uri), ("Thumb::MTime", &mtime.to_string())] {
        let mut data = Vec::with_capacity(key.len() + 1 + value.len());
        data.extend_from_slice(key.as_bytes());
        data.push(0);
        data.extend_from_slice(value.as_bytes());
        out.extend_from_slice(&u32::try_from(data.len()).ok()?.to_be_bytes());
        out.extend_from_slice(b"tEXt");
        out.extend_from_slice(&data);
        let mut crc = b"tEXt".to_vec();
        crc.extend_from_slice(&data);
        out.extend_from_slice(&crc32(&crc).to_be_bytes());
    }
    out.extend_from_slice(&bytes[AFTER_HEADER..]);
    Some(out)
}

/// The checksum PNG puts after every chunk.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Makes `dir` and what is missing above it for this user alone, and takes the others'
/// way into the thumbnail folders made before: a thumbnail shows what the file it was
/// made from holds, and the spec has the cache 0700 and its files 0600.
pub(super) fn private_dir(dir: &Path) -> std::io::Result<()> {
    private_dir_in(&cache_dirs().root, dir)
}

pub(super) fn private_dir_in(root: &Path, dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let uid = rustix::process::geteuid().as_raw();
    for folder in dir
        .ancestors()
        .take_while(|folder| folder.starts_with(root))
    {
        if let Ok(meta) = fs::symlink_metadata(folder)
            && meta.is_dir()
            && meta.uid() == uid
            && meta.mode() & 0o077 != 0
        {
            fs::set_permissions(folder, fs::Permissions::from_mode(meta.mode() & 0o700))?;
        }
    }
    Ok(())
}

/// Write `bytes` to `path`, which must not exist yet, for this user alone.
pub(super) fn write_new(path: &Path, bytes: &[u8]) -> bool {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .is_ok()
}
