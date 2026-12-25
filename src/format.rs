//! Human-readable formatting for file sizes, dates, MIME types, paths, permissions, and owners.

use std::collections::HashMap;
use std::ffi::CStr;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use jiff::{Timestamp, tz::TimeZone};

use crate::enums::SizeUnits;
use crate::tr;

/// Columns the list can show beside the name, in the order they show:
/// key and title.
pub fn optional_columns() -> [(&'static str, String); 8] {
    [
        ("size", tr!("size")),
        ("type", tr!("type")),
        ("modified", tr!("modified")),
        ("accessed", tr!("accessed")),
        ("created", tr!("created")),
        ("owner", tr!("owner")),
        ("group", tr!("group")),
        ("permissions", tr!("permissions")),
    ]
}

/// What the grid can show under a name: key and title.
pub fn caption_kinds() -> [(&'static str, String); 8] {
    [
        ("none", tr!("none")),
        ("size", tr!("size")),
        ("date_modified", tr!("date-modified")),
        ("type", tr!("type")),
        ("mime_type", tr!("mime-type")),
        ("permissions", tr!("permissions")),
        ("owner", tr!("owner")),
        ("group", tr!("group")),
    ]
}

/// The extension of `name`, if it looks like one: after a dot that is not
/// the first character, short, alphanumeric and not a bare number, so
/// `libfoo.so.6` and `page.1` keep their description. Compound archive
/// suffixes keep their `tar`.
pub(crate) fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty()
        || ext.len() > 8
        || !ext.chars().all(char::is_alphanumeric)
        || !ext.chars().any(char::is_alphabetic)
    {
        return None;
    }
    let ext = ext.to_lowercase();
    match stem.rsplit_once('.') {
        Some((_, "tar")) => Some(format!("tar.{ext}")),
        _ => Some(ext),
    }
}

/// `folder` as a list says where an item is: from `~` within the home
/// folder.
pub fn folder_shown(folder: &Path) -> String {
    let home = meridian_dirs::home();
    match folder.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => folder.display().to_string(),
    }
}

pub fn mime_description(mime: &str) -> String {
    if let Some(sub) = mime.strip_prefix("image/") {
        return format!("{} {}", sub.to_uppercase(), tr!("image"));
    }
    if let Some(sub) = mime.strip_prefix("video/") {
        return format!("{} {}", sub.to_uppercase(), tr!("video"));
    }
    if let Some(sub) = mime.strip_prefix("audio/") {
        return format!("{} {}", sub.to_uppercase(), tr!("audio"));
    }
    match mime {
        "inode/directory" => tr!("folder"),
        "text/plain" => tr!("plain-text"),
        "text/markdown" => tr!("markdown-document"),
        "text/html" => tr!("html-document"),
        "text/x-rust" => tr!("rust-source"),
        "text/x-python" => tr!("python-script"),
        "application/pdf" => tr!("pdf-document"),
        "application/zip" => tr!("zip-archive"),
        "application/x-tar" => tr!("tar-archive"),
        "application/x-compressed-tar" => tr!("gzip-tar-archive"),
        "application/x-xz-compressed-tar" => tr!("xz-tar-archive"),
        "application/x-zstd-compressed-tar" => tr!("zstandard-tar-archive"),
        "application/x-7z-compressed" => tr!("n-7-zip-archive"),
        "application/vnd.appimage" => tr!("appimage"),
        "application/x-executable" | "application/x-pie-executable" => tr!("program"),
        "application/x-desktop" => tr!("desktop-entry"),
        "application/json" => tr!("json-document"),
        "application/toml" => tr!("toml-document"),
        "application/octet-stream" => tr!("binary-file"),
        other => other.to_owned(),
    }
}

fn decimal_unit(step: usize) -> String {
    match step {
        0 => tr!("unit-bytes"),
        1 => tr!("unit-kb"),
        2 => tr!("unit-mb"),
        3 => tr!("unit-gb"),
        4 => tr!("unit-tb"),
        _ => tr!("unit-pb"),
    }
}

fn binary_unit(step: usize) -> String {
    match step {
        0 => tr!("unit-bytes"),
        1 => tr!("unit-kib"),
        2 => tr!("unit-mib"),
        3 => tr!("unit-gib"),
        4 => tr!("unit-tib"),
        _ => tr!("unit-pib"),
    }
}

pub fn format_size(bytes: u64, units: SizeUnits) -> String {
    const MAX_STEP: usize = 5;
    let base = match units {
        SizeUnits::Decimal => 1000.0,
        SizeUnits::Binary => 1024.0,
    };
    if bytes < base as u64 {
        return format!("{bytes} {}", tr!("unit-bytes"));
    }
    let mut val = bytes as f64;
    let mut step = 0usize;
    while val >= base && step < MAX_STEP {
        val /= base;
        step += 1;
    }
    let unit = match units {
        SizeUnits::Decimal => decimal_unit(step),
        SizeUnits::Binary => binary_unit(step),
    };
    if val >= 100.0 {
        format!("{val:.0} {unit}")
    } else if val >= 10.0 {
        format!("{val:.1} {unit}")
    } else {
        format!("{val:.2} {unit}")
    }
}

pub fn format_item_count(count: usize) -> String {
    tr!("count-item", count = count)
}

pub fn full_date(ts: &Timestamp, clock_24h: bool) -> String {
    let zoned = ts.to_zoned_datetime(TimeZone::system());
    let fmt = if clock_24h {
        "%Y-%m-%d, %H:%M"
    } else {
        "%Y-%m-%d, %-I:%M %p"
    };
    zoned.strftime(fmt).to_string()
}

pub fn relative_date(ts: &Timestamp, clock_24h: bool) -> String {
    use std::cell::RefCell;

    struct TodayCache {
        at: Instant,
        tz: TimeZone,
        today: jiff::civil::Date,
        yesterday: Option<jiff::civil::Date>,
    }

    thread_local! {
        static TODAY: RefCell<Option<TodayCache>> = const { RefCell::new(None) };
    }

    let (tz, today, yesterday) = TODAY.with(|cell| {
        let now_inst = Instant::now();
        let mut slot = cell.borrow_mut();
        let fresh = slot
            .as_ref()
            .is_some_and(|c| now_inst.saturating_duration_since(c.at) < Duration::from_secs(1));
        if !fresh {
            let tz = TimeZone::system();
            let today = Timestamp::now().to_zoned_datetime(tz.clone()).date();
            let yesterday = today.yesterday().ok();
            *slot = Some(TodayCache {
                at: now_inst,
                tz,
                today,
                yesterday,
            });
        }
        let c = slot.as_ref().expect("today populated");
        (c.tz.clone(), c.today, c.yesterday)
    });

    let then = ts.to_zoned_datetime(tz);
    let date = then.date();
    if date == today {
        let fmt = if clock_24h { "%H:%M" } else { "%-I:%M %p" };
        return then.strftime(fmt).to_string();
    }
    if yesterday == Some(date) {
        return tr!("yesterday");
    }
    if date.year() == today.year() {
        return then.strftime("%b %-d").to_string();
    }
    then.strftime("%b %-d, %Y").to_string()
}

pub fn format_permissions(mode: u32, is_dir: bool, is_symlink: bool) -> String {
    let lead = if is_symlink {
        'l'
    } else if is_dir {
        'd'
    } else {
        '-'
    };
    let bit = |mask: u32, ch: char| if mode & mask != 0 { ch } else { '-' };
    format!(
        "{lead}{}{}{}{}{}{}{}{}{}",
        bit(0o400, 'r'),
        bit(0o200, 'w'),
        bit(0o100, 'x'),
        bit(0o040, 'r'),
        bit(0o020, 'w'),
        bit(0o010, 'x'),
        bit(0o004, 'r'),
        bit(0o002, 'w'),
        bit(0o001, 'x'),
    )
}

/// The bits of one class (owner, group, others) each access level of a file
/// gives: none, read only, read and write.
pub const FILE_LEVELS: [u32; 3] = [0, 4, 6];

/// The same for a folder: none, list files only, access files, create and
/// delete files.
pub const DIR_LEVELS: [u32; 4] = [0, 4, 5, 7];

/// Which of its levels the class of `mode` at `shift` (6 owner, 3 group, 0
/// others) has; for bits no level gives, the nearest one under them.
pub fn access_level(mode: u32, shift: u32, is_dir: bool) -> usize {
    let bits = (mode >> shift) & 7;
    if is_dir {
        match (bits & 4 != 0, bits & 2 != 0, bits & 1 != 0) {
            (false, _, _) => 0,
            (true, false, false) => 1,
            (true, false, true) => 2,
            (true, true, _) => 3,
        }
    } else {
        match bits & 6 {
            0 => 0,
            4 => 1,
            _ => 2,
        }
    }
}

/// `mode` with the class at `shift` given `level`. A file keeps that
/// class's execute bit, which the levels say nothing of.
pub fn with_access_level(mode: u32, shift: u32, level: usize, is_dir: bool) -> u32 {
    let class = (mode >> shift) & 7;
    let bits = if is_dir {
        DIR_LEVELS[level.min(DIR_LEVELS.len() - 1)]
    } else {
        FILE_LEVELS[level.min(FILE_LEVELS.len() - 1)] | (class & 1)
    };
    (mode & !(7 << shift)) | (bits << shift)
}

static USER_NAMES: LazyLock<Mutex<HashMap<u32, Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static GROUP_NAMES: LazyLock<Mutex<HashMap<u32, Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

const ID_LOOKUP_MAX_BUF: usize = 64 * 1024;

pub fn username(uid: u32) -> Option<String> {
    if let Some(cached) = USER_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&uid)
    {
        return cached.clone();
    }
    let mut size = 1024usize;
    let found = loop {
        let mut pwd = std::mem::MaybeUninit::<libc::passwd>::zeroed();
        let mut buf = vec![0u8; size];
        let mut result = std::ptr::null_mut();
        #[expect(unsafe_code, reason = "getpwuid_r is only reached through libc")]
        // SAFETY: libc::getpwuid_r writes into our stack-allocated passwd and buffer.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                pwd.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &raw mut result,
            )
        };
        if rc == libc::ERANGE && size < ID_LOOKUP_MAX_BUF {
            size *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            break None;
        }
        #[expect(unsafe_code, reason = "reading passwd initialized by getpwuid_r")]
        // SAFETY: rc == 0 and result is non-null, so pwd is initialized and pw_name lives in buf.
        let pwd = unsafe { pwd.assume_init() };
        if pwd.pw_name.is_null() {
            break None;
        }
        #[expect(unsafe_code, reason = "reading pw_name C string from getpwuid_r")]
        // SAFETY: pw_name is a valid NUL-terminated C string inside buf.
        break Some(
            unsafe { CStr::from_ptr(pwd.pw_name) }
                .to_string_lossy()
                .into_owned(),
        );
    };
    USER_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(uid, found.clone());
    found
}

pub fn groupname(gid: u32) -> Option<String> {
    if let Some(cached) = GROUP_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&gid)
    {
        return cached.clone();
    }
    let mut size = 1024usize;
    let found = loop {
        let mut grp = std::mem::MaybeUninit::<libc::group>::zeroed();
        let mut buf = vec![0u8; size];
        let mut result = std::ptr::null_mut();
        #[expect(unsafe_code, reason = "getgrgid_r is only reached through libc")]
        // SAFETY: libc::getgrgid_r writes into our stack-allocated group and buffer.
        let rc = unsafe {
            libc::getgrgid_r(
                gid,
                grp.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &raw mut result,
            )
        };
        if rc == libc::ERANGE && size < ID_LOOKUP_MAX_BUF {
            size *= 2;
            continue;
        }
        if rc != 0 || result.is_null() {
            break None;
        }
        #[expect(unsafe_code, reason = "reading group initialized by getgrgid_r")]
        // SAFETY: rc == 0 and result is non-null, so grp is initialized and gr_name lives in buf.
        let grp = unsafe { grp.assume_init() };
        if grp.gr_name.is_null() {
            break None;
        }
        #[expect(unsafe_code, reason = "reading gr_name C string from getgrgid_r")]
        // SAFETY: gr_name is a valid NUL-terminated C string inside buf.
        break Some(
            unsafe { CStr::from_ptr(grp.gr_name) }
                .to_string_lossy()
                .into_owned(),
        );
    };
    GROUP_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(gid, found.clone());
    found
}

#[cfg(test)]
mod tests;
