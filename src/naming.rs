//! File name validation, conflict-free naming, and batch rename transformations.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::tr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    Warning(String),
    Error(String),
}

pub fn validate(
    name: &str,
    original: Option<&str>,
    is_folder: bool,
    max: Option<usize>,
) -> Verdict {
    if name.is_empty() {
        return Verdict::Error(String::new());
    }
    if name.contains('/') || name.contains('\0') {
        return Verdict::Error(if is_folder {
            tr!("folder-names-cannot-contain")
        } else {
            tr!("file-names-cannot-contain")
        });
    }
    if name == "." || name == ".." {
        return Verdict::Error(if is_folder {
            tr!("a-folder-cannot-be-called-name", name = name)
        } else {
            tr!("a-file-cannot-be-called-name", name = name)
        });
    }
    if max.is_some_and(|max| name.len() > max) {
        return Verdict::Error(if is_folder {
            tr!("folder-name-is-too-long")
        } else {
            tr!("file-name-is-too-long")
        });
    }
    if name.starts_with('.') && original.is_none_or(|o| !o.starts_with('.')) {
        return Verdict::Warning(if is_folder {
            tr!("folders-with-at-the-beginning-of")
        } else {
            tr!("files-with-at-the-beginning-of")
        });
    }
    Verdict::Ok
}

pub fn name_max(dir: &Path) -> Option<usize> {
    let path = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` is a valid NUL-terminated string that outlives the call.
    let max = unsafe { libc::pathconf(path.as_ptr(), libc::_PC_NAME_MAX) };
    usize::try_from(max).ok()
}

/// Produce a path beside `target` that does not exist yet (`foo (copy).txt`, `foo (copy 2).txt`).
pub fn unique_path(target: &Path) -> PathBuf {
    if std::fs::symlink_metadata(target).is_err() {
        return target.to_path_buf();
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("/"));
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let is_dir = target.is_dir();
    let (stem, ext) = split_stem_ext(&name, is_dir);
    for n in 1u32.. {
        let candidate = if n == 1 {
            format!("{stem} ({}){ext}", tr!("copy"))
        } else {
            format!("{stem} ({} {n}){ext}", tr!("copy"))
        };
        let path = parent.join(candidate);
        if std::fs::symlink_metadata(&path).is_err() {
            return path;
        }
    }
    target.to_path_buf()
}

pub fn split_stem_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.').filter(|&i| i > 0) {
        Some(dot) => (&name[..dot], &name[dot..]),
        None => (name, ""),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchMode {
    Replace {
        find: String,
        replace: String,
    },
    Add {
        text: String,
        at_end: bool,
    },
    Number {
        prefix: String,
        start: u32,
        pad: usize,
    },
}

/// Compute proposed new names for a batch rename operation.
pub fn batch_preview(names: &[String], mode: &BatchMode) -> Vec<String> {
    names
        .iter()
        .enumerate()
        .map(|(i, orig)| match mode {
            BatchMode::Replace { find, replace } => {
                if find.is_empty() {
                    orig.clone()
                } else {
                    orig.replace(find, replace)
                }
            }
            BatchMode::Add { text, at_end } => {
                if *at_end {
                    let (stem, ext) = split_stem_ext(orig, false);
                    format!("{stem}{text}{ext}")
                } else {
                    format!("{text}{orig}")
                }
            }
            BatchMode::Number { prefix, start, pad } => {
                let (_, ext) = split_stem_ext(orig, false);
                let num = start.saturating_add(i as u32);
                format!("{prefix}{num:0pad$}{ext}")
            }
        })
        .collect()
}

/// What `names` start with in common, as the name for a folder to hold them: their
/// extensions left out, a word or number the names only share the start of dropped, and
/// what trails it -- spaces, dashes, dots, an opening bracket -- trimmed off; nothing when
/// they share less than three characters.
pub fn common_name(names: &[String]) -> String {
    let stems: Vec<Vec<char>> = names
        .iter()
        .map(|n| match n.rfind('.').filter(|&i| i > 0) {
            Some(dot) => n[..dot].chars().collect(),
            None => n.chars().collect(),
        })
        .collect();
    let Some(first) = stems.first() else {
        return String::new();
    };
    let len = stems.iter().fold(first.len(), |len, s| {
        first[..len]
            .iter()
            .zip(s)
            .take_while(|(a, b)| a == b)
            .count()
    });
    let mut len = len;
    let cut_short = |len: usize| {
        stems
            .iter()
            .any(|s| s.get(len).is_some_and(|c| c.is_alphanumeric()))
    };
    if len > 0 && first[len - 1].is_alphanumeric() && cut_short(len) {
        len = first[..len]
            .iter()
            .rposition(|c| !c.is_alphanumeric())
            .unwrap_or(0);
    }
    let common: String = first[..len].iter().collect();
    let common = common.trim_end_matches(|c: char| c.is_whitespace() || "-_.([{".contains(c));
    if common.chars().count() < 3 {
        return String::new();
    }
    common.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_for_several_files_is_named_after_what_they_share() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            common_name(&names(&["Trip 2024 - 01.jpg", "Trip 2024 - 02.jpg"])),
            "Trip 2024"
        );
        assert_eq!(common_name(&names(&["report.pdf", "report.odt"])), "report");
        assert_eq!(
            common_name(&names(&["IMG_1234.jpg", "IMG_1256.jpg"])),
            "IMG"
        );
        assert_eq!(common_name(&names(&["ab1.txt", "ab2.txt"])), "");
        assert_eq!(common_name(&names(&["one", "two"])), "");
    }

    #[test]
    fn validates_slashes_dots_and_hidden_warning() {
        assert!(matches!(
            validate("a/b", None, false, None),
            Verdict::Error(_)
        ));
        assert!(matches!(
            validate("a\0b", None, false, None),
            Verdict::Error(_)
        ));
        assert!(matches!(
            validate("..", None, true, None),
            Verdict::Error(_)
        ));
        assert!(matches!(
            validate(".secret", None, false, None),
            Verdict::Warning(_)
        ));
        assert_eq!(validate(".secret", Some(".old"), false, None), Verdict::Ok);
        assert_eq!(validate("notes.txt", None, false, Some(255)), Verdict::Ok);
    }

    #[test]
    fn batch_rename_modes_preserve_extensions() {
        let input = vec!["photo1.jpg".into(), "photo2.jpg".into()];
        assert_eq!(
            batch_preview(
                &input,
                &BatchMode::Number {
                    prefix: "Trip_".into(),
                    start: 1,
                    pad: 3
                }
            ),
            ["Trip_001.jpg", "Trip_002.jpg"]
        );
        assert_eq!(
            batch_preview(
                &input,
                &BatchMode::Add {
                    text: "_edit".into(),
                    at_end: true
                }
            ),
            ["photo1_edit.jpg", "photo2_edit.jpg"]
        );
    }
}
