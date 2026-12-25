use std::fs;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ThumbnailError {
    #[error(transparent)]
    Image(#[from] image::ImageError),
    #[error("{0}")]
    Video(String),
    #[error("invalid video poster frame dimensions")]
    InvalidPosterDimensions,
}

/// Helper-side image thumbnailing with EXIF orientation applied (no GLib/gdk-pixbuf).
pub fn render_image_thumbnail(
    input: &Path,
    output: &Path,
    size: u32,
) -> Result<(), ThumbnailError> {
    let size = size.clamp(16, 1024);
    let orientation = read_exif_orientation(input);
    let img = image::open(input)?;
    let oriented = apply_orientation(img, orientation);
    let scaled = oriented.thumbnail(size, size);
    scaled.save_with_format(output, image::ImageFormat::Png)?;
    Ok(())
}

/// Helper-side MP4 video poster thumbnailing with `tkhd` rotation applied.
pub fn render_video_thumbnail(
    input: &Path,
    output: &Path,
    size: u32,
) -> Result<(), ThumbnailError> {
    use meridian_toolkit::Transform;
    let size = size.clamp(16, 1024);
    let poster = meridian_toolkit::video::extract_poster(input)
        .map_err(|e| ThumbnailError::Video(e.to_string()))?;
    let rgba = image::RgbaImage::from_raw(poster.width, poster.height, poster.rgba)
        .ok_or(ThumbnailError::InvalidPosterDimensions)?;
    let img = image::DynamicImage::ImageRgba8(rgba);
    let oriented = match poster.transform {
        Transform::Normal => img,
        Transform::_90 => img.rotate90(),
        Transform::_180 => img.rotate180(),
        Transform::_270 => img.rotate270(),
        Transform::Flipped => img.fliph(),
        Transform::Flipped90 => img.fliph().rotate90(),
        Transform::Flipped180 => img.flipv(),
        Transform::Flipped270 => img.fliph().rotate270(),
    };
    oriented
        .thumbnail(size, size)
        .save_with_format(output, image::ImageFormat::Png)?;
    Ok(())
}

/// Helper-side full image decode to PNG (for Space preview fallback).
pub fn decode_image_to_png(
    input: &Path,
    output: &Path,
    orientation: u32,
) -> Result<(), ThumbnailError> {
    let img = image::open(input)?;
    let oriented = apply_orientation(img, orientation);
    oriented.save_with_format(output, image::ImageFormat::Png)?;
    Ok(())
}

pub(crate) fn read_exif_orientation(path: &Path) -> u32 {
    let Ok(file) = fs::File::open(path) else {
        return 1;
    };
    let Ok(exif) = exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file))
    else {
        return 1;
    };
    exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|f| f.value.get_uint(0))
        .unwrap_or(1)
}

fn apply_orientation(img: image::DynamicImage, orientation: u32) -> image::DynamicImage {
    match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    }
}
