//! The icon an `AppImage` carries, read without running it via `unsquashfs`, rendered
//! to PNG using `image` (raster) or `resvg` (SVG).

use std::io::Read;
use std::path::Path;

const ICON_BYTES: u64 = 16 << 20;
const UNSQUASHFS: [&str; 2] = ["/usr/bin/unsquashfs", "/usr/sbin/unsquashfs"];

pub(crate) fn readable(content_type: &str) -> bool {
    static INSTALLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    content_type == "application/vnd.appimage"
        && *INSTALLED.get_or_init(|| UNSQUASHFS.iter().any(|p| Path::new(p).exists()))
}

fn image_offset(head: &[u8]) -> Option<u64> {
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
    table.checked_add(entry * entries)
}

#[derive(Debug, thiserror::Error)]
pub enum AppImageError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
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
    #[error(transparent)]
    Svg(#[from] resvg::usvg::Error),
    #[error("pixmap allocation failed")]
    PixmapAllocation,
    #[error("{0}")]
    PngEncode(String),
    #[error(transparent)]
    Image(#[from] image::ImageError),
}

/// Render the icon of the `AppImage` at `input` into a PNG at `output`, fitting within `size`.
pub fn thumbnail(input: &Path, output: &Path, size: u32) -> Result<(), AppImageError> {
    let mut head = [0; 64];
    std::fs::File::open(input).and_then(|mut file| file.read_exact(&mut head))?;
    let offset = image_offset(&head).ok_or(AppImageError::MissingElfHeader)?;
    let mut unsquashfs = std::process::Command::new("unsquashfs")
        .arg("-offset")
        .arg(offset.to_string())
        .arg("-cat")
        .arg(input)
        .arg(".DirIcon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(AppImageError::UnsquashfsSpawn)?;
    let mut icon = Vec::new();
    let read = unsquashfs
        .stdout
        .take()
        .ok_or(AppImageError::UnsquashfsNoOutput)?
        .take(ICON_BYTES + 1)
        .read_to_end(&mut icon);
    if read.is_err() || icon.len() as u64 > ICON_BYTES {
        let _ = unsquashfs.kill();
        let _ = unsquashfs.wait();
        read?;
        return Err(AppImageError::IconTooLarge(ICON_BYTES));
    }
    let status = unsquashfs.wait()?;
    if !status.success() {
        return Err(AppImageError::UnsquashfsStatus(status));
    }
    render_icon_to_png(&icon, output, size)
}

pub fn render_icon_to_png(bytes: &[u8], output: &Path, size: u32) -> Result<(), AppImageError> {
    let size = size.clamp(16, 1024);
    let trimmed = bytes
        .iter()
        .position(|&b| !b.is_ascii_whitespace())
        .map_or(bytes, |i| &bytes[i..]);
    if trimmed.starts_with(b"<") {
        let opt = resvg::usvg::Options::default();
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
        let img = image::load_from_memory(bytes)?;
        let scaled = img.thumbnail(size, size);
        scaled.save_with_format(output, image::ImageFormat::Png)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
