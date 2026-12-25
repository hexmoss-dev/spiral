use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::entry::{self, FileEntry};
use crate::launch;

use super::{Shown, TEXT_LIMIT, TextPreview};

/// Images past this size on disk, or past this many pixels, are shown by their thumbnail
/// rather than decoded whole: a panorama decodes to four bytes a pixel.
pub(super) const IMAGE_LIMIT: u64 = 128 * 1024 * 1024;
const IMAGE_PIXELS: u64 = 80_000_000;
/// Resolution PDF pages are drawn at.
const PDF_DPI: u32 = 150;
/// How long the PDF tool may take over one page before it is killed.
const TOOL_TIMEOUT: Duration = Duration::from_secs(20);

/// A rendered PDF page PNG and its private temporary directory, removed when dropped.
#[derive(Debug, Clone)]
pub struct RenderedPage {
    pub path: PathBuf,
    pub(super) _dir: Arc<TempDirGuard>,
}

impl PartialEq for RenderedPage {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

#[derive(Debug)]
pub(super) struct TempDirGuard(pub(super) PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn thumbnail_or_nothing(entry: &FileEntry) -> Shown {
    match &entry.thumbnail {
        Some(thumb) => Shown::Picture(thumb.clone(), size_of(thumb)),
        None => Shown::Nothing,
    }
}

/// Runs on a worker thread: what the preview of `entry` shows.
pub(crate) fn load(entry: &FileEntry) -> Shown {
    let mime = entry.mime_type.as_str();
    if mime.starts_with("image/") {
        if entry.size > IMAGE_LIMIT {
            return thumbnail_or_nothing(entry);
        }
        return match image::image_dimensions(&entry.path) {
            Ok((width, height)) if u64::from(width) * u64::from(height) > IMAGE_PIXELS => {
                thumbnail_or_nothing(entry)
            }
            Ok((width, height)) => Shown::Picture(
                entry.path.clone(),
                Some(upright(&entry.path, (width as f32, height as f32))),
            ),
            Err(_) => Shown::Picture(entry.path.clone(), None),
        };
    }
    if mime == "application/pdf" {
        return match draw_page(&entry.path, 0) {
            Some(first) => {
                let pages = crate::metadata::pdf_pages(&entry.path).unwrap_or(1).max(1);
                let size = size_of(&first.path);
                let mut drawn = vec![None; pages as usize];
                drawn[0] = Some(first);
                Shown::Pages { pages: drawn, size }
            }
            None => Shown::Nothing,
        };
    }
    let db = entry::mime_db();
    if db.is_a(mime, "text/plain")
        && let Ok(file) = fs::File::open(&entry.path)
    {
        let cap = (TEXT_LIMIT + 1).min(entry.size.saturating_add(1) as usize);
        let mut bytes = Vec::with_capacity(cap);
        if std::io::Read::read_to_end(
            &mut std::io::Read::take(file, (TEXT_LIMIT + 1) as u64),
            &mut bytes,
        )
        .is_ok()
        {
            crate::ui::syntax::prime();
            return Shown::Text(TextPreview::from_limited_bytes(bytes));
        }
    }
    match &entry.thumbnail {
        Some(thumb) => Shown::Picture(thumb.clone(), size_of(thumb)),
        None => Shown::Nothing,
    }
}

/// `size` as the picture at `path` is shown, turned upright as its EXIF tag says.
fn upright(path: &Path, (width, height): (f32, f32)) -> (f32, f32) {
    if (5..=8).contains(&crate::thumbnails::read_exif_orientation(path)) {
        (height, width)
    } else {
        (width, height)
    }
}

/// The size of the PNG at `path`, from its header.
fn size_of(path: &Path) -> Option<(f32, f32)> {
    image::image_dimensions(path)
        .ok()
        .map(|(width, height)| (width as f32, height as f32))
}

/// Runs on a worker thread: page `page` (from 0) of the PDF at `pdf`, drawn in the
/// sandbox by `pdftoppm` or `mutool`.
pub(crate) fn draw_page(pdf: &Path, page: usize) -> Option<RenderedPage> {
    let tool = launch::find_program_in_path("pdftoppm")
        .or_else(|| launch::find_program_in_path("mutool"))?;
    let work = crate::sandbox::private_dir("spiral-pdf")?;
    let guard = Arc::new(TempDirGuard(work.clone()));
    let sandbox = crate::sandbox::command(&tool.to_string_lossy())?;
    let number = (page + 1).to_string();
    let dpi = PDF_DPI.to_string();
    let mut cmd = std::process::Command::new(&sandbox.argv[0]);
    cmd.args(&sandbox.argv[1..]);
    cmd.arg("--ro-bind").arg(pdf).arg("/tmp/in.pdf");
    cmd.arg("--bind").arg(&work).arg("/tmp/out");
    cmd.arg("--").arg(&tool);
    if tool
        .file_name()
        .is_some_and(|n| n.to_string_lossy().contains("mutool"))
    {
        cmd.args([
            "draw",
            "-r",
            &dpi,
            "-o",
            "/tmp/out/page.png",
            "/tmp/in.pdf",
            &number,
        ]);
    } else {
        cmd.args([
            "-png",
            "-r",
            &dpi,
            "-f",
            &number,
            "-l",
            &number,
            "-singlefile",
            "/tmp/in.pdf",
            "/tmp/out/page",
        ]);
    }
    let ran = crate::sandbox::run_bounded(&mut cmd, sandbox.seccomp, TOOL_TIMEOUT);
    let drawn = work.join("page.png");
    let kept = ran.is_ok_and(|ran| ran.ok) && drawn.is_file();
    kept.then_some(RenderedPage {
        path: drawn,
        _dir: guard,
    })
}
