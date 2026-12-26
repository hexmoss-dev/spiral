//! Sanitized freedesktop `.desktop` entry generation and `Exec=` quoting for managed `AppImage`s.

use std::collections::HashSet;
use std::path::Path;

use meridian_desktop::keyfile::KeyFile;

use super::integrate::{
    EXEC_HASH_KEY, FileFingerprint, LaunchExec, MANAGED_KEY, MTIME_KEY, SIZE_KEY, SOURCE_KEY,
};

pub(crate) const DESKTOP_GROUP: &str = "Desktop Entry";
const FALLBACK_ICON: &str = "application-x-executable";
const MAX_LOCALIZED_VALUES: usize = 64;

/// Build a sanitized, freedesktop-valid `[Desktop Entry]` document for an installed `AppImage`.
pub(crate) fn build_desktop_entry(
    appimage_path: &Path,
    bundled: Option<&[u8]>,
    icon_path: Option<&Path>,
    fingerprint: FileFingerprint,
    launch: &LaunchExec,
    exec_hash: &str,
) -> String {
    let text = bundled.and_then(|bytes| std::str::from_utf8(bytes).ok());
    let keyfile = text.map(KeyFile::parse);
    let fallback_name = fallback_app_name(appimage_path);

    let name = keyfile
        .as_ref()
        .and_then(|kf| kf.string(DESKTOP_GROUP, "Name"))
        .and_then(|val| sanitize_single_line(&val))
        .unwrap_or(fallback_name);
    let field_code = keyfile
        .as_ref()
        .and_then(|kf| kf.string(DESKTOP_GROUP, "Exec"))
        .and_then(|exec| extract_safe_field_code(&exec));
    let exec_line = build_exec_line(appimage_path, launch, field_code);
    let source_str = appimage_path.to_string_lossy();
    let icon_str = icon_path.map_or_else(
        || FALLBACK_ICON.to_owned(),
        |path| path.to_string_lossy().into_owned(),
    );

    let mut lines = vec![
        "[Desktop Entry]".to_owned(),
        "Type=Application".to_owned(),
        format!("Name={}", keyfile_escape(&name)),
    ];
    if let Some(raw_text) = text {
        append_localized_keys(&mut lines, raw_text, "Name");
    }
    append_optional_string(&mut lines, keyfile.as_ref(), text, "GenericName");
    append_optional_string(&mut lines, keyfile.as_ref(), text, "Comment");
    lines.push(format!("Exec={}", keyfile_escape(&exec_line)));
    lines.push(format!("TryExec={}", keyfile_escape(&source_str)));
    lines.push(format!("Icon={}", keyfile_escape(&icon_str)));

    if let Some(kf) = &keyfile {
        append_sanitized_metadata(&mut lines, kf, text);
    }
    lines.push(format!("{MANAGED_KEY}=true"));
    lines.push(format!("{SOURCE_KEY}={}", keyfile_escape(&source_str)));
    lines.push(format!("{MTIME_KEY}={}", fingerprint.format_mtime()));
    lines.push(format!("{SIZE_KEY}={}", fingerprint.size));
    lines.push(format!("{EXEC_HASH_KEY}={exec_hash}"));
    lines.push(String::new());
    lines.join("\n")
}

/// Format an `Exec` command string targeting `appimage_path`, optionally prefixed with `env`
/// and followed by user arguments and a single safe freedesktop field code.
pub(crate) fn build_exec_line(
    appimage_path: &Path,
    launch: &LaunchExec,
    field_code: Option<&str>,
) -> String {
    let mut parts = Vec::new();
    if !launch.env.is_empty() {
        parts.push("env".to_owned());
        for (key, value) in &launch.env {
            parts.push(quote_exec_arg(&format!("{key}={value}")));
        }
    }
    parts.push(quote_exec_arg(&appimage_path.to_string_lossy()));
    for arg in &launch.args {
        parts.push(quote_exec_arg(arg));
    }
    if let Some(code) = field_code {
        parts.push(code.to_owned());
    }
    parts.join(" ")
}

fn append_optional_string(
    lines: &mut Vec<String>,
    keyfile: Option<&KeyFile>,
    raw_text: Option<&str>,
    key: &str,
) {
    if let Some(val) = keyfile
        .and_then(|kf| kf.string(DESKTOP_GROUP, key))
        .and_then(|v| sanitize_single_line(&v))
    {
        lines.push(format!("{key}={}", keyfile_escape(&val)));
    }
    if let Some(raw_text) = raw_text {
        append_localized_keys(lines, raw_text, key);
    }
}

fn append_sanitized_metadata(lines: &mut Vec<String>, kf: &KeyFile, raw_text: Option<&str>) {
    if let Some(cats) = kf.strings(DESKTOP_GROUP, "Categories") {
        let clean: Vec<String> = cats
            .into_iter()
            .filter_map(|c| sanitize_category(&c))
            .collect();
        if !clean.is_empty() {
            lines.push(format!("Categories={};", clean.join(";")));
        }
    }
    if let Some(mimes) = kf.strings(DESKTOP_GROUP, "MimeType") {
        let clean: Vec<String> = mimes
            .into_iter()
            .filter_map(|m| sanitize_mime(&m))
            .collect();
        if !clean.is_empty() {
            lines.push(format!("MimeType={};", clean.join(";")));
        }
    }
    if let Some(keywords) = kf.strings(DESKTOP_GROUP, "Keywords") {
        let clean: Vec<String> = keywords
            .into_iter()
            .filter_map(|k| sanitize_list_item(&k))
            .collect();
        if !clean.is_empty() {
            lines.push(format!("Keywords={};", clean.join(";")));
        }
    }
    if let Some(raw_text) = raw_text {
        append_localized_list_keys(lines, raw_text, "Keywords");
    }
    if let Some(wm_class) = kf
        .string(DESKTOP_GROUP, "StartupWMClass")
        .and_then(|v| sanitize_single_line(&v))
    {
        lines.push(format!("StartupWMClass={}", keyfile_escape(&wm_class)));
    }
    if let Some(notify) = kf.boolean(DESKTOP_GROUP, "StartupNotify") {
        lines.push(format!("StartupNotify={notify}"));
    }
    if let Some(terminal) = kf.boolean(DESKTOP_GROUP, "Terminal") {
        lines.push(format!("Terminal={terminal}"));
    }
}

pub(crate) fn fallback_app_name(path: &Path) -> String {
    let raw = path.file_name().map_or_else(
        || "AppImage".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let stripped = if raw.len() > ".appimage".len()
        && raw[raw.len() - ".appimage".len()..].eq_ignore_ascii_case(".appimage")
    {
        &raw[..raw.len() - ".appimage".len()]
    } else {
        raw.as_str()
    };
    sanitize_single_line(stripped).unwrap_or_else(|| "AppImage".to_owned())
}

fn extract_safe_field_code(exec: &str) -> Option<&'static str> {
    let words = meridian_desktop::exec::split(exec)?;
    for word in words.into_iter().skip(1) {
        match word.as_str() {
            "%U" => return Some("%U"),
            "%F" => return Some("%F"),
            "%u" => return Some("%u"),
            "%f" => return Some("%f"),
            _ => {}
        }
    }
    None
}

fn quote_exec_arg(arg: &str) -> String {
    let escaped_percent = arg.replace('%', "%%");
    let needs_quote = escaped_percent.is_empty()
        || escaped_percent.chars().any(|c| {
            matches!(
                c,
                ' ' | '\t'
                    | '\n'
                    | '"'
                    | '\''
                    | '\\'
                    | '>'
                    | '<'
                    | '~'
                    | '|'
                    | '&'
                    | ';'
                    | '$'
                    | '*'
                    | '?'
                    | '#'
                    | '('
                    | ')'
                    | '`'
            )
        });
    if !needs_quote {
        return escaped_percent;
    }
    let mut out = String::with_capacity(escaped_percent.len() + 2);
    out.push('"');
    for ch in escaped_percent.chars() {
        if matches!(ch, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn keyfile_escape(value: &str) -> String {
    let mut written = String::with_capacity(value.len());
    for (at, ch) in value.chars().enumerate() {
        match ch {
            '\\' => written.push_str("\\\\"),
            '\n' => written.push_str("\\n"),
            '\t' => written.push_str("\\t"),
            '\r' => written.push_str("\\r"),
            ' ' if at == 0 => written.push_str("\\s"),
            ch => written.push(ch),
        }
    }
    written
}

fn sanitize_single_line(value: &str) -> Option<String> {
    let clean: String = value.chars().filter(|c| !c.is_control()).collect();
    let trimmed = clean.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn sanitize_list_item(value: &str) -> Option<String> {
    let clean = sanitize_single_line(value)?;
    Some(clean.replace(';', "\\;"))
}

fn sanitize_category(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn sanitize_mime(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let (major, minor) = trimmed.split_once('/')?;
    if major.is_empty() || minor.is_empty() || trimmed.len() > 128 {
        return None;
    }
    let valid_part = |part: &str| {
        part.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-' | '_'))
    };
    (valid_part(major) && valid_part(minor)).then(|| trimmed.to_owned())
}

fn is_valid_locale(locale: &str) -> bool {
    !locale.is_empty()
        && locale.len() <= 32
        && locale
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '@'))
}

fn localized_entries_in_desktop_group<'a>(
    text: &'a str,
    target_key: &str,
) -> Vec<(&'a str, &'a str)> {
    let mut in_group = false;
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(group) = trimmed
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            in_group = group == DESKTOP_GROUP;
            continue;
        }
        if !in_group || trimmed.starts_with('#') {
            continue;
        }
        let Some((lhs, rhs)) = trimmed.split_once('=') else {
            continue;
        };
        let Some(rest) = lhs.trim().strip_prefix(target_key) else {
            continue;
        };
        let Some(locale) = rest.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            continue;
        };
        if is_valid_locale(locale) && seen.insert(locale) {
            found.push((locale, rhs.trim_start()));
            if found.len() >= MAX_LOCALIZED_VALUES {
                break;
            }
        }
    }
    found
}

fn append_localized_keys(lines: &mut Vec<String>, raw_text: &str, key: &str) {
    for (locale, value) in localized_entries_in_desktop_group(raw_text, key) {
        if let Some(clean) = sanitize_single_line(value) {
            lines.push(format!("{key}[{locale}]={}", keyfile_escape(&clean)));
        }
    }
}

fn append_localized_list_keys(lines: &mut Vec<String>, raw_text: &str, key: &str) {
    for (locale, value) in localized_entries_in_desktop_group(raw_text, key) {
        let items: Vec<String> = value.split(';').filter_map(sanitize_list_item).collect();
        if !items.is_empty() {
            lines.push(format!("{key}[{locale}]={};", items.join(";")));
        }
    }
}
