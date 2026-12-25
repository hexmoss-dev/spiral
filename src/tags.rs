//! Colour tags: stored in the file's `user.xdg.tags` extended attribute and indexed
//! under `$XDG_DATA_HOME/spiral/tags` as `tag<TAB>uri` lines.

use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::tr;
use meridian_desktop::exec::{path_of_uri, uri_of_path};

#[cfg(not(test))]
use std::sync::{Mutex, OnceLock};

use crate::lines::Lines;

const XATTR_NAME: &str = "user.xdg.tags";
const XATTR_NAME_C: &CStr = c"user.xdg.tags";

pub const COLORS: [&str; 7] = ["red", "orange", "yellow", "green", "blue", "purple", "gray"];
pub const MAX: usize = 7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    pub color: String,
}

pub fn color_name(color: &str) -> String {
    if is_custom(color) {
        return tr!("custom");
    }
    match color {
        "red" => tr!("red"),
        "orange" => tr!("orange"),
        "yellow" => tr!("yellow"),
        "green" => tr!("green"),
        "blue" => tr!("blue"),
        "purple" => tr!("purple"),
        "gray" => tr!("grey"),
        _ => tr!("none"),
    }
}

pub fn enabled() -> bool {
    crate::prefs::use_tags()
}

pub fn is_custom(color: &str) -> bool {
    color.len() == 7 && color.starts_with('#')
}

/// Linear RGBA colour for drawing a tag dot or tint.
pub fn rgba(color: &str) -> [f32; 4] {
    let hex = match color {
        "red" => 0xe01b24,
        "orange" => 0xff7800,
        "yellow" => 0xf5c211,
        "green" => 0x2ec27e,
        "blue" => 0x3584e4,
        "purple" => 0x9141ac,
        "gray" => 0x77767b,
        c if is_custom(c) => u32::from_str_radix(&c[1..], 16).unwrap_or(0x77767b),
        _ => 0x77767b,
    };
    meridian_toolkit::color_of(hex)
}

pub fn all() -> Vec<Tag> {
    crate::prefs::with_views(|views| {
        if views.tags.is_empty() {
            return COLORS
                .iter()
                .map(|&c| Tag {
                    name: color_name(c),
                    color: c.to_owned(),
                })
                .collect();
        }
        views
            .tags
            .iter()
            .filter_map(|entry| {
                let (name, color) = entry.rsplit_once(':')?;
                let name = name.trim();
                let color = color.trim();
                (!name.is_empty() && !color.is_empty()).then(|| Tag {
                    name: name.to_owned(),
                    color: color.to_owned(),
                })
            })
            .take(MAX)
            .collect()
    })
}

pub fn color_of_tag(name: &str) -> Option<[f32; 4]> {
    color_of(name).map(|color| rgba(&color))
}

pub fn color_of(name: &str) -> Option<String> {
    all().into_iter().find(|t| t.name == name).map(|t| t.color)
}

pub fn exists(name: &str) -> bool {
    all().iter().any(|t| t.name == name)
}

/// Whether `name` can be a tag: something to read, and no comma, which is what separates
/// the tags in the attribute.
pub fn valid_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && !name.contains(',')
}

fn save_all(tags: &[Tag]) {
    crate::prefs::change_views(|views| {
        views.tags = tags
            .iter()
            .map(|t| format!("{}:{}", t.name, t.color))
            .collect();
    });
}

pub fn add(tag: Tag) {
    let mut tags = all();
    if tags.len() < MAX {
        tags.push(tag);
        save_all(&tags);
    }
}

/// Put the tag before or after `anchor`, or last without one; the order is the sidebar's
/// and the tag menu's.
pub fn move_to(name: &str, anchor: Option<(&str, bool)>) {
    if anchor.is_some_and(|(anchor, _)| anchor == name) {
        return;
    }
    let mut tags = all();
    let Some(from) = tags.iter().position(|t| t.name == name) else {
        return;
    };
    let tag = tags.remove(from);
    let to = anchor
        .and_then(|(anchor, after)| {
            tags.iter()
                .position(|t| t.name == anchor)
                .map(|at| at + usize::from(after))
        })
        .unwrap_or(tags.len());
    tags.insert(to, tag);
    save_all(&tags);
}

pub fn set_color(name: &str, color: &str) {
    let mut tags = all();
    if let Some(tag) = tags.iter_mut().find(|t| t.name == name) {
        color.clone_into(&mut tag.color);
        save_all(&tags);
    }
}

#[cfg(not(test))]
fn index_path() -> PathBuf {
    meridian_dirs::data_home().join("spiral").join("tags")
}

#[cfg(test)]
fn index_path() -> PathBuf {
    std::env::temp_dir()
        .join(format!(
            "spiral-test-tags-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
        .join("tags")
}

fn load_index() -> Lines {
    let text = std::fs::read_to_string(index_path()).unwrap_or_default();
    Lines::new(
        text.lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
    )
}

#[cfg(not(test))]
fn with_index<R>(f: impl FnOnce(&Lines) -> R) -> R {
    static INDEX: OnceLock<Lines> = OnceLock::new();
    f(INDEX.get_or_init(load_index))
}

#[cfg(not(test))]
fn with_trashed<R>(f: impl FnOnce(&mut Vec<String>) -> R) -> R {
    static TRASHED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut guard = TRASHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

#[cfg(test)]
thread_local! {
    static TEST_INDEX: Lines = load_index();
    static TEST_TRASHED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
fn with_index<R>(f: impl FnOnce(&Lines) -> R) -> R {
    TEST_INDEX.with(f)
}

#[cfg(test)]
fn with_trashed<R>(f: impl FnOnce(&mut Vec<String>) -> R) -> R {
    TEST_TRASHED.with(|trashed| f(&mut trashed.borrow_mut()))
}

fn save_index(list: &Lines) {
    use std::fmt::Write;
    let mut text = String::new();
    for line in list.to_vec() {
        let _ = writeln!(text, "{line}");
    }
    let p = index_path();
    let _ = p.parent().map(std::fs::create_dir_all);
    if let Err(e) = std::fs::write(&p, text) {
        tracing::warn!("cannot save tag index: {e}");
    }
}

/// Read `user.xdg.tags` from a file via `libc::getxattr`, skipping mounts without xattrs.
pub fn read_xattr(path: &Path) -> Vec<String> {
    if !crate::disks::supports_xattrs(path) {
        return Vec::new();
    }
    read_xattr_unchecked(path)
}

pub(crate) fn read_xattr_unchecked(path: &Path) -> Vec<String> {
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return Vec::new();
    };
    #[expect(unsafe_code, reason = "getxattr is only reached through libc")]
    // SAFETY: cpath and XATTR_NAME_C are valid NUL-terminated C strings.
    let len = unsafe {
        libc::getxattr(
            cpath.as_ptr(),
            XATTR_NAME_C.as_ptr(),
            std::ptr::null_mut(),
            0,
        )
    };
    if len <= 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; len as usize];
    #[expect(unsafe_code, reason = "getxattr is only reached through libc")]
    // SAFETY: buf has capacity `len` bytes.
    let read = unsafe {
        libc::getxattr(
            cpath.as_ptr(),
            XATTR_NAME_C.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if read <= 0 {
        return Vec::new();
    }
    buf.truncate(read as usize);
    // Whoever wrote the file wrote its tags: control characters are none of a tag's, and
    // a tab or a line break would make lines of its own in the index.
    String::from_utf8_lossy(&buf)
        .split(',')
        .map(|tag| tag.chars().filter(|c| !c.is_control()).collect::<String>())
        .map(|tag| tag.trim().to_owned())
        .filter(|tag| !tag.is_empty())
        .collect()
}

/// Write `user.xdg.tags` on a file via `libc::setxattr` / `libc::removexattr`.
pub fn write_xattr(path: &Path, tags: &[String]) -> std::io::Result<()> {
    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path"))?;
    let cname = CString::new(XATTR_NAME).expect("static xattr name");
    if tags.is_empty() {
        #[expect(unsafe_code, reason = "removexattr is only reached through libc")]
        // SAFETY: valid C strings.
        let rc = unsafe { libc::removexattr(cpath.as_ptr(), cname.as_ptr()) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::ENODATA) {
                return Err(err);
            }
        }
        return Ok(());
    }
    let value = tags.join(",");
    #[expect(unsafe_code, reason = "setxattr is only reached through libc")]
    // SAFETY: valid C strings and value slice.
    let rc = unsafe {
        libc::setxattr(
            cpath.as_ptr(),
            cname.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn line(tag: &str, uri: &str) -> String {
    format!("{tag}\t{uri}")
}

/// What putting a tag on files or taking it off did: each file done with the tags it
/// carried and carries now, and the file that would not take the change, if one did not.
#[derive(Debug, Clone, Default)]
pub struct Tagging {
    pub done: Vec<(PathBuf, Vec<String>, Vec<String>)>,
    pub failed: Option<PathBuf>,
}

/// `names` with `name` put on or taken off. A file carries one tag at a time, so the
/// others `offered` make way for it; a name only another program knows is left alone.
fn applied(mut names: Vec<String>, name: &str, on: bool, offered: &[String]) -> Vec<String> {
    if on {
        names.retain(|n| n == name || !offered.contains(n));
        if !names.iter().any(|n| n == name) {
            names.push(name.to_owned());
        }
    } else {
        names.retain(|n| n != name);
    }
    names
}

/// Put `name` on `paths` or take it off, in order, until a file will not take the
/// change; a file already standing as asked is left alone. Blocking: a file may be on a
/// share.
pub fn write_tag(paths: &[PathBuf], name: &str, on: bool, offered: &[String]) -> Tagging {
    let mut tagging = Tagging::default();
    for path in paths {
        let old = read_xattr(path);
        let names = applied(old.clone(), name, on, offered);
        if names != old
            && let Err(e) = write_xattr(path, &names)
        {
            tracing::debug!("cannot tag {}: {e}", path.display());
            tagging.failed = Some(path.clone());
            break;
        }
        tagging.done.push((path.clone(), old, names));
    }
    tagging
}

/// The index follows what [`write_tag`] did.
pub fn note_tagging(tagging: &Tagging) {
    with_index(|list| {
        let mut changed = false;
        for (path, old, names) in &tagging.done {
            let uri = uri_of_path(path);
            for gone in old.iter().filter(|n| !names.contains(n)) {
                if let Some(at) = list.position(&line(gone, &uri)) {
                    list.remove(at);
                    changed = true;
                }
            }
            for added in names.iter().filter(|n| !old.contains(n)) {
                let added = line(added, &uri);
                if list.position(&added).is_none() {
                    list.push(added);
                    changed = true;
                }
            }
        }
        if changed {
            save_index(list);
        }
    });
}

/// The files known to carry `name`, and where those trashed with it were.
pub fn carriers(name: &str) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let prefix = format!("{name}\t");
    let of = |lines: &[String]| -> Vec<PathBuf> {
        lines
            .iter()
            .filter_map(|l| l.strip_prefix(&prefix))
            .filter_map(path_of_uri)
            .collect()
    };
    let trashed = with_trashed(|lines| of(lines));
    (with_index(|list| of(&list.to_vec())), trashed)
}

/// Give the files carrying `old` the tag `new` in its place, or take it off them: those
/// in `files`, and those now in the trash that were at `trashed_from`. Blocking: there
/// may be many, and some on a share.
pub fn rewrite_files(files: &[PathBuf], trashed_from: &[PathBuf], old: &str, new: Option<&str>) {
    let mut in_trash = Vec::new();
    if !trashed_from.is_empty() {
        for item in crate::trash::list() {
            let Some(original) = &item.trash_original else {
                continue;
            };
            in_trash.extend(trashed_from.iter().filter_map(|from| {
                let below = from.strip_prefix(original).ok()?;
                Some(if below.as_os_str().is_empty() {
                    item.path.clone()
                } else {
                    item.path.join(below)
                })
            }));
        }
    }
    for path in files.iter().chain(&in_trash) {
        let mut names = read_xattr(path);
        let Some(at) = names.iter().position(|n| n == old) else {
            continue;
        };
        match new {
            Some(new) => new.clone_into(&mut names[at]),
            None => {
                names.remove(at);
            }
        }
        if let Err(e) = write_xattr(path, &names) {
            tracing::warn!("cannot rewrite the tags of {}: {e}", path.display());
        }
    }
}

/// `old` renamed to `new`, or removed, once its files are rewritten: the setting, the
/// index, what the trash's files carried, and the view and hidden place kept for its list.
pub fn retagged(old: &str, new: Option<&str>) {
    let mut tags = all();
    match new {
        Some(new) => {
            if let Some(tag) = tags.iter_mut().find(|t| t.name == old) {
                new.clone_into(&mut tag.name);
            }
        }
        None => tags.retain(|t| t.name != old),
    }
    save_all(&tags);
    let rewrite = |lines: Vec<String>| -> Vec<String> {
        lines
            .into_iter()
            .filter_map(|l| match l.split_once('\t') {
                Some((tag, uri)) if tag == old => new.map(|new| line(new, uri)),
                _ => Some(l),
            })
            .collect()
    };
    with_index(|list| {
        let lines = list.to_vec();
        let next = rewrite(lines.clone());
        if next != lines {
            list.replace(next);
            save_index(list);
        }
    });
    with_trashed(|trashed| {
        let next = rewrite(std::mem::take(trashed));
        *trashed = next;
    });
    let from = crate::location::Location::Tag(old.to_owned()).to_uri();
    let to = new.map(|new| crate::location::Location::Tag(new.to_owned()).to_uri());
    crate::prefs::move_list_view(&from, to.as_deref());
    crate::prefs::move_hidden_place(&from, to.as_deref());
}

pub fn files_with_tag(tag: &str) -> Vec<PathBuf> {
    let prefix = format!("{tag}\t");
    let mut kept_paths = Vec::new();
    let mut stale = Vec::new();
    let lines = with_index(Lines::to_vec);
    for line in &lines {
        if let Some(uri) = line.strip_prefix(&prefix) {
            if let Some(p) = path_of_uri(uri)
                && p.exists()
                && read_xattr(&p).iter().any(|t| t == tag)
            {
                kept_paths.push(p);
            } else {
                stale.push(line.clone());
            }
        }
    }
    if !stale.is_empty() {
        with_index(|list| {
            let next: Vec<String> = list
                .to_vec()
                .into_iter()
                .filter(|l| !stale.contains(l))
                .collect();
            list.replace(next);
            save_index(list);
        });
    }
    kept_paths
}

pub fn relocate(from: &Path, to: &Path) {
    let (from_uri, to_uri) = (uri_of_path(from), uri_of_path(to));
    let below = format!("{from_uri}/");
    with_index(|list| {
        let lines = list.to_vec();
        let mut changed = false;
        let next: Vec<String> = lines
            .into_iter()
            .map(|line| {
                if let Some((tag, uri)) = line.split_once('\t') {
                    if uri == from_uri {
                        changed = true;
                        return format!("{tag}\t{to_uri}");
                    }
                    if let Some(rest) = uri.strip_prefix(&below) {
                        changed = true;
                        return format!("{tag}\t{to_uri}/{rest}");
                    }
                }
                line
            })
            .collect();
        if changed {
            list.replace(next);
            save_index(list);
        }
    });
}

/// `file` went to the trash: the index lets it go, and keeps what it held of it aside.
pub fn trashed(file: &Path) {
    let uri = uri_of_path(file);
    let below = format!("{uri}/");
    let gone: Vec<String> = with_index(Lines::to_vec)
        .into_iter()
        .filter(|line| {
            line.split_once('\t')
                .is_some_and(|(_, u)| u == uri || u.starts_with(&below))
        })
        .collect();
    forget_all(file);
    with_trashed(|trashed| trashed.extend(gone));
}

/// `original`, trashed before, is back at `at`: what the index held of it comes back,
/// and what it carries itself is noted, for an item trashed before Spiral last started.
pub fn restored(original: &Path, at: &Path) {
    let (from, to) = (uri_of_path(original), uri_of_path(at));
    let below = format!("{from}/");
    let back: Vec<String> = with_trashed(|trashed| {
        let (back, kept): (Vec<String>, Vec<String>) =
            std::mem::take(trashed).into_iter().partition(|line| {
                line.split_once('\t')
                    .is_some_and(|(_, u)| u == from || u.starts_with(&below))
            });
        *trashed = kept;
        back
    });
    let mut lines: Vec<String> = back
        .into_iter()
        .filter_map(|line| {
            let (tag, uri) = line.split_once('\t')?;
            Some(format!("{tag}\t{to}{}", &uri[from.len()..]))
        })
        .collect();
    lines.extend(read_xattr(at).into_iter().map(|tag| format!("{tag}\t{to}")));
    lines.sort();
    lines.dedup();
    with_index(|list| {
        let new: Vec<String> = lines.into_iter().filter(|l| !list.contains(l)).collect();
        if !new.is_empty() {
            list.extend(new);
            save_index(list);
        }
    });
}

pub fn forget_all(file: &Path) {
    let uri = uri_of_path(file);
    let below = format!("{uri}/");
    with_index(|list| {
        let lines = list.to_vec();
        let len = lines.len();
        let next: Vec<String> = lines
            .into_iter()
            .filter(|line| {
                line.split_once('\t')
                    .is_none_or(|(_, u)| u != uri && !u.starts_with(&below))
            })
            .collect();
        if next.len() != len {
            list.replace(next);
            save_index(list);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tag_another_program_wrote_is_read_without_control_characters() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note");
        std::fs::write(&file, b"").unwrap();
        rustix::fs::setxattr(
            &file,
            XATTR_NAME,
            b"Red\tfile:///etc\nBlue, Green",
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        assert_eq!(read_xattr(&file), ["Redfile:///etcBlue", "Green"]);
    }

    #[test]
    fn a_file_carries_one_offered_tag_at_a_time_beside_another_program_s() {
        let offered = ["Red".to_owned(), "Blue".to_owned()];
        let names = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            applied(names(&["Red", "draft"]), "Blue", true, &offered),
            names(&["draft", "Blue"])
        );
        assert_eq!(
            applied(names(&["Blue"]), "Blue", true, &offered),
            names(&["Blue"])
        );
        assert_eq!(
            applied(names(&["Blue", "draft"]), "Blue", false, &offered),
            names(&["draft"])
        );
    }
}
