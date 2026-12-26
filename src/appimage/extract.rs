//! Sandboxed extraction of bundled `.desktop` and icon files from Type 2 `AppImage`s
//! using `unsquashfs` inside `spiral-thumbnailer` under bubblewrap and seccomp.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use meridian_desktop::keyfile::KeyFile;

use super::{AppImageError, ELF_HEADER_BYTES, ICON_BYTES, image_offset, is_type2_header};

/// Upper bound on an extracted `.desktop` file from a `SquashFS` bundle.
pub(crate) const MAX_DESKTOP_BYTES: u64 = 256 * 1024;
/// Upper bound on top-level `SquashFS` listing output from `unsquashfs -ls`.
const MAX_LISTING_BYTES: u64 = 256 * 1024;
/// Rendered PNG icon dimension for managed desktop entries.
const ICON_RENDER_SIZE: u32 = 256;
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ExtractedMetadata {
    pub desktop_bytes: Option<Vec<u8>>,
    pub icon_png: Option<Vec<u8>>,
}

/// Extract the top-level `.desktop` file and rendered PNG icon from `input` into `out_dir`.
/// Executed inside the bubblewrap + seccomp sandbox by `spiral-thumbnailer --appimage-meta`.
pub fn extract_in_sandbox(input: &Path, out_dir: &Path) -> Result<(), AppImageError> {
    let mut head = [0u8; ELF_HEADER_BYTES];
    fs::File::open(input).and_then(|mut file| file.read_exact(&mut head))?;
    if !is_type2_header(&head) {
        return Err(AppImageError::NotType2AppImage);
    }
    let offset = image_offset(&head).ok_or(AppImageError::MissingElfHeader)?;
    let root_entries = list_root_entries(input, offset);

    let desktop_bytes = root_entries
        .iter()
        .find(|name| name.ends_with(".desktop"))
        .and_then(|name| unsquashfs_cat(input, offset, name, MAX_DESKTOP_BYTES).ok())
        .filter(|bytes| !bytes.is_empty());

    let icon_stem = desktop_bytes
        .as_deref()
        .and_then(|raw| std::str::from_utf8(raw).ok())
        .and_then(|text| KeyFile::parse(text).string("Desktop Entry", "Icon"))
        .map(|icon| icon.trim().to_owned())
        .filter(|icon| !icon.is_empty());

    if let Some(bytes) = &desktop_bytes {
        fs::write(out_dir.join("entry.desktop"), bytes)?;
    }

    if let Some(icon_bytes) = extract_icon_bytes(input, offset, &root_entries, icon_stem.as_deref())
    {
        let out_icon = out_dir.join("icon.png");
        if let Err(err) = super::render_icon_to_png(&icon_bytes, &out_icon, ICON_RENDER_SIZE) {
            tracing::debug!("appimage icon render failed for {}: {err}", input.display());
            let _ = fs::remove_file(&out_icon);
        }
    }
    Ok(())
}

/// Run `spiral-thumbnailer --appimage-meta` inside bubblewrap + seccomp to read untrusted
/// `.desktop` and icon payloads without ever executing the `AppImage`.
pub(crate) fn extract_metadata_sandboxed(input: &Path) -> ExtractedMetadata {
    if !super::unsquashfs_installed() {
        return ExtractedMetadata::default();
    }
    let Some(helper) = crate::thumbnails::bundled_helper() else {
        return ExtractedMetadata::default();
    };
    let helper_str = helper.to_string_lossy().into_owned();
    let Some(sandbox) = crate::sandbox::command(&helper_str) else {
        return ExtractedMetadata::default();
    };
    let Some(work) = crate::sandbox::private_dir("spiral-appimage-meta") else {
        return ExtractedMetadata::default();
    };

    let in_path = PathBuf::from("/tmp/in.AppImage");
    let mut cmd = Command::new(&sandbox.argv[0]);
    cmd.args(&sandbox.argv[1..]);
    cmd.arg("--ro-bind").arg(input).arg(&in_path);
    cmd.arg("--bind").arg(&work).arg("/tmp/out");
    cmd.arg("--");
    cmd.arg(&helper_str);
    cmd.arg("--appimage-meta");
    cmd.arg(&in_path);
    cmd.arg("/tmp/out");

    let run = crate::sandbox::run_bounded(&mut cmd, sandbox.seccomp, crate::thumbnails::TIMEOUT);
    let extracted = match run {
        Ok(ran) if ran.ok => ExtractedMetadata {
            desktop_bytes: crate::sandbox::read_output(
                &work.join("entry.desktop"),
                MAX_DESKTOP_BYTES,
            ),
            icon_png: crate::sandbox::read_output(&work.join("icon.png"), ICON_BYTES)
                .filter(|png| png.starts_with(PNG_SIGNATURE)),
        },
        Ok(ran) => {
            tracing::debug!(
                "sandboxed AppImage extraction failed for {}: {}",
                input.display(),
                ran.trouble
            );
            ExtractedMetadata::default()
        }
        Err(err) => {
            tracing::debug!(
                "sandboxed AppImage extraction could not start for {}: {err}",
                input.display()
            );
            ExtractedMetadata::default()
        }
    };
    let _ = fs::remove_dir_all(&work);
    extracted
}

pub(crate) fn unsquashfs_cat(
    input: &Path,
    offset: u64,
    member: &str,
    limit: u64,
) -> Result<Vec<u8>, AppImageError> {
    if member.is_empty() || member.starts_with('-') || member.contains('\0') {
        return Err(AppImageError::UnsquashfsNoOutput);
    }
    let mut child = Command::new("unsquashfs")
        .arg("-offset")
        .arg(offset.to_string())
        .arg("-cat")
        .arg(input)
        .arg(member)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(AppImageError::UnsquashfsSpawn)?;
    let mut out = Vec::new();
    let read = child
        .stdout
        .take()
        .ok_or(AppImageError::UnsquashfsNoOutput)?
        .take(limit.saturating_add(1))
        .read_to_end(&mut out);
    if read.is_err() || out.len() as u64 > limit {
        let _ = child.kill();
        let _ = child.wait();
        read?;
        return Err(AppImageError::IconTooLarge(limit));
    }
    let status = child.wait()?;
    if !status.success() {
        return Err(AppImageError::UnsquashfsStatus(status));
    }
    Ok(out)
}

fn list_root_entries(input: &Path, offset: u64) -> Vec<String> {
    let raw = run_unsquashfs_list(input, offset, true)
        .or_else(|| run_unsquashfs_list(input, offset, false));
    let Some(raw) = raw else {
        return Vec::new();
    };
    parse_root_listing(&String::from_utf8_lossy(&raw))
}

fn run_unsquashfs_list(input: &Path, offset: u64, with_max_depth: bool) -> Option<Vec<u8>> {
    let mut cmd = Command::new("unsquashfs");
    cmd.arg("-offset")
        .arg(offset.to_string())
        .arg("-ls")
        .arg("-d")
        .arg("");
    if with_max_depth {
        cmd.arg("-max-depth").arg("1");
    }
    let mut child = cmd
        .arg(input)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut buf = Vec::new();
    let read = child
        .stdout
        .take()?
        .take(MAX_LISTING_BYTES.saturating_add(1))
        .read_to_end(&mut buf);
    if read.is_err() || buf.len() as u64 > MAX_LISTING_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    child.wait().ok()?.success().then_some(buf)
}

pub(crate) fn parse_root_listing(listing: &str) -> Vec<String> {
    let mut names: Vec<String> = listing
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim().trim_start_matches('/');
            if trimmed.is_empty()
                || trimmed.contains('/')
                || trimmed == "."
                || trimmed == ".."
                || trimmed.starts_with('-')
            {
                return None;
            }
            Some(trimmed.to_owned())
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn extract_icon_bytes(
    input: &Path,
    offset: u64,
    root_entries: &[String],
    icon_stem: Option<&str>,
) -> Option<Vec<u8>> {
    if let Ok(bytes) = unsquashfs_cat(input, offset, ".DirIcon", ICON_BYTES)
        && !bytes.is_empty()
    {
        return Some(bytes);
    }
    if let Some(stem) = icon_stem {
        for ext in [".svg", ".png", ".webp", ".ico", ".jpg", ".jpeg", ""] {
            let candidate = format!("{stem}{ext}");
            if root_entries.iter().any(|entry| entry == &candidate)
                && let Ok(bytes) = unsquashfs_cat(input, offset, &candidate, ICON_BYTES)
                && !bytes.is_empty()
            {
                return Some(bytes);
            }
        }
    }
    for ext in [".svg", ".png"] {
        if let Some(candidate) = root_entries.iter().find(|entry| entry.ends_with(ext))
            && let Ok(bytes) = unsquashfs_cat(input, offset, candidate, ICON_BYTES)
            && !bytes.is_empty()
        {
            return Some(bytes);
        }
    }
    None
}
