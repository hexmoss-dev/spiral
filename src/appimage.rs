//! Type 2 `AppImage` detection, thumbnail rendering, sandboxed metadata extraction,
//! desktop integration, and live `~/Applications` monitoring.

pub(crate) mod config;
pub(crate) mod desktop;
pub(crate) mod elf;
pub(crate) mod extract;
pub(crate) mod forge;
pub(crate) mod integrate;
pub(crate) mod scheduler;
pub(crate) mod update;
pub(crate) mod watch;

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub use config::AppImageConfig;
pub(crate) use integrate::{AppImagePaths, install_appimage, sync_all, uninstall_appimage};
pub use update::{AvailableUpdate, UpdateApplyOutcome, UpdateCheckOutcome, UpdateError};

pub const APPLICATIONS_DIR_NAME: &str = "Applications";

const ICON_BYTES: u64 = 16 << 20;
/// Caps raster icon source dimensions to prevent decompression bombs.
const MAX_ICON_IMAGE_DIM: u32 = 4096;
/// Caps decoded raster icon memory (4096x4096 RGBA8).
const MAX_ICON_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
const ELF_HEADER_BYTES: usize = 64;
const TYPE2_MAGIC: [u8; 3] = *b"AI\x02";
const UNSQUASHFS: [&str; 2] = ["/usr/bin/unsquashfs", "/usr/sbin/unsquashfs"];
const IGNORED_SUFFIXES: [&str; 3] = [".part", ".crdownload", ".tmp"];

/// Cloneable error wrapper for asynchronous `AppImage` UI actions.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AppImageActionError {
    #[error("{0}")]
    AppImage(#[from] std::sync::Arc<AppImageError>),
    #[error("{0}")]
    Launch(#[from] std::sync::Arc<crate::launch::LaunchError>),
}

impl From<AppImageError> for AppImageActionError {
    fn from(err: AppImageError) -> Self {
        Self::AppImage(std::sync::Arc::new(err))
    }
}

impl From<crate::launch::LaunchError> for AppImageActionError {
    fn from(err: crate::launch::LaunchError) -> Self {
        Self::Launch(std::sync::Arc::new(err))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AppImageError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("not a local Type 2 AppImage")]
    NotType2AppImage,
    #[error("AppImage is not installed in Applications")]
    NotInstalled,
    #[error("no ELF header")]
    MissingElfHeader,
    #[error("unsquashfs: {0}")]
    UnsquashfsSpawn(#[source] std::io::Error),
    #[error("unsquashfs: no output")]
    UnsquashfsNoOutput,
    #[error("the icon is over {0} bytes")]
    IconTooLarge(u64),
    #[error("unsquashfs: {0}")]
    UnsquashfsStatus(std::process::ExitStatus),
    #[error("failed to move AppImage to Trash: {0}")]
    Trash(String),
    #[error("AppImage settings error: {0}")]
    Config(String),
    #[error(transparent)]
    Svg(#[from] resvg::usvg::Error),
    #[error("pixmap allocation failed")]
    PixmapAllocation,
    #[error("{0}")]
    PngEncode(String),
    #[error(transparent)]
    Image(#[from] image::ImageError),
}

pub(crate) fn unsquashfs_installed() -> bool {
    static INSTALLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *INSTALLED.get_or_init(|| {
        UNSQUASHFS.iter().any(|p| Path::new(p).exists())
            || crate::launch::find_program_in_path("unsquashfs").is_some()
    })
}

pub(crate) fn readable(content_type: &str) -> bool {
    content_type == "application/vnd.appimage" && unsquashfs_installed()
}

/// Standard `~/Applications` folder path (or the test override when isolated).
pub fn applications_dir() -> PathBuf {
    AppImagePaths::current().applications_dir
}

/// Whether `path` is the `~/Applications` folder.
pub fn is_applications_dir(path: &Path) -> bool {
    path == applications_dir()
}

/// Whether `path` is a direct top-level entry inside `~/Applications`.
pub fn is_in_applications_dir(path: &Path) -> bool {
    path.parent() == Some(applications_dir().as_path())
}

/// Whether `name` is hidden or carries a partial-download suffix.
pub fn is_ignored_filename(name: &str) -> bool {
    if name.is_empty() || name.starts_with('.') {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    IGNORED_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

/// Stable 16-hex-character identifier derived from an `AppImage` filename in `~/Applications`.
pub fn appimage_id(file_name: &OsStr) -> String {
    let digest = Sha256::digest(file_name.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Compute the byte offset where an ELF runtime ends and an embedded `SquashFS` image begins.
pub(crate) fn image_offset(head: &[u8]) -> Option<u64> {
    if head.get(..4)? != b"\x7fELF" {
        return None;
    }
    let little = match head.get(5)? {
        1 => true,
        2 => false,
        _ => return None,
    };
    let number = |at: usize, len: usize| -> Option<u64> {
        let bytes = head.get(at..at + len)?;
        Some(bytes.iter().enumerate().fold(0, |n, (i, &b)| {
            let byte = if little { i } else { len - 1 - i };
            n | u64::from(b) << (8 * byte)
        }))
    };
    let (table, entry, entries) = match head.get(4)? {
        1 => (number(0x20, 4)?, number(0x2e, 2)?, number(0x30, 2)?),
        2 => (number(0x28, 8)?, number(0x3a, 2)?, number(0x3c, 2)?),
        _ => return None,
    };
    let section_table_bytes = entry.checked_mul(entries)?;
    table.checked_add(section_table_bytes)
}

/// Whether `head` carries a valid ELF header with Type 2 `AppImage` (`AI\x02`) magic.
pub fn is_type2_header(head: &[u8]) -> bool {
    head.get(8..11) == Some(&TYPE2_MAGIC) && image_offset(head).is_some()
}

/// Inspect `path` without following symlinks or blocking on FIFOs to check whether it is
/// a top-level regular Type 2 `AppImage` file.
pub fn is_type2_appimage(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if is_ignored_filename(name) {
        return false;
    }
    let Ok(mut file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    let mut head = [0u8; ELF_HEADER_BYTES];
    let mut read = 0;
    while read < head.len() {
        match file.read(&mut head[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    let head = &head[..read];
    is_type2_header(head) && image_offset(head).is_some_and(|offset| meta.len() >= offset)
}

/// Whether `path` is a local regular Type 2 `AppImage` eligible for management.
pub fn is_local_type2_appimage(path: &Path) -> bool {
    crate::disks::is_local_path(path) && is_type2_appimage(path)
}

/// Render the icon of the `AppImage` at `input` into a PNG at `output`, fitting within `size`.
pub fn thumbnail(input: &Path, output: &Path, size: u32) -> Result<(), AppImageError> {
    let mut head = [0; ELF_HEADER_BYTES];
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(input)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "AppImage path is not a regular file",
        )
        .into());
    }
    file.read_exact(&mut head)?;
    let offset = image_offset(&head).ok_or(AppImageError::MissingElfHeader)?;
    let icon = extract::unsquashfs_cat(input, offset, ".DirIcon", ICON_BYTES)?;
    render_icon_to_png(&icon, output, size)
}

pub fn render_icon_to_png(bytes: &[u8], output: &Path, size: u32) -> Result<(), AppImageError> {
    let size = size.clamp(16, 1024);
    let trimmed = bytes
        .iter()
        .position(|&b| !b.is_ascii_whitespace())
        .map_or(bytes, |i| &bytes[i..]);
    if trimmed.starts_with(b"<") {
        let mut opt = resvg::usvg::Options::default();
        opt.image_href_resolver.resolve_string = Box::new(|_, _| None);
        let tree = resvg::usvg::Tree::from_data(bytes, &opt)?;
        let svg_size = tree.size();
        let max_dim = svg_size.width().max(svg_size.height()).max(1.0);
        let scale = size as f32 / max_dim;
        let w = ((svg_size.width() * scale).round() as u32).clamp(1, size);
        let h = ((svg_size.height() * scale).round() as u32).clamp(1, size);
        let mut pixmap =
            resvg::tiny_skia::Pixmap::new(w, h).ok_or(AppImageError::PixmapAllocation)?;
        let transform = resvg::tiny_skia::Transform::from_scale(
            w as f32 / svg_size.width().max(1.0),
            h as f32 / svg_size.height().max(1.0),
        );
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        pixmap
            .save_png(output)
            .map_err(|e| AppImageError::PngEncode(e.to_string()))
    } else {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_ICON_IMAGE_DIM);
        limits.max_image_height = Some(MAX_ICON_IMAGE_DIM);
        limits.max_alloc = Some(MAX_ICON_DECODE_ALLOC);
        let mut reader =
            image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
        reader.limits(limits);
        let img = reader.decode()?;
        let scaled = img.thumbnail(size, size);
        scaled.save_with_format(output, image::ImageFormat::Png)?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
