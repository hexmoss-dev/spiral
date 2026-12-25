use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::Duration;

use meridian_desktop::exec::uri_of_path;
use meridian_desktop::keyfile::KeyFile;

use super::SEQ;
use super::cache::{PNG_SIGNATURE, private_dir, stamp, stamped_for, write_new};

/// How long one thumbnailer may take before it is killed.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: u32 = 256;

/// Largest thumbnail taken from a thumbnailer. One at the size asked for is a few hundred
/// kilobytes; some draw larger than asked, none this large.
const OUTPUT_LIMIT: u64 = 32 << 20;

/// Upper bound on cached MIME subclass verdicts in `ThumbnailerIndex`.
const MAX_MIME_VERDICTS: usize = 512;

static THUMBNAILERS: OnceLock<ThumbnailerIndex> = OnceLock::new();

/// Why a thumbnail was not made.
pub(super) enum Failure {
    /// The thumbnailer looked at the file and could not draw it. Worth a note, so the
    /// next start does not ask again.
    OfTheFile,
    /// The thumbnailer ran out of time or could not be started. A machine busy with
    /// other decoders, a long film decoded in software, or a helper that is not installed
    /// yet say nothing about the file, and a note would keep it from ever being asked
    /// about again once things are quieter or the helper is there.
    OfTheMoment,
}

fn is_bundled_video(content_type: &str) -> bool {
    matches!(
        content_type,
        "video/mp4" | "video/quicktime" | "video/x-m4v"
    )
}

pub(super) fn is_builtin_thumbnailable(content_type: &str) -> bool {
    is_bundled_video(content_type)
        || image::ImageFormat::from_mime_type(content_type).is_some_and(|f| f.reading_enabled())
        || crate::appimage::readable(content_type)
}

pub(super) fn may_thumbnail_now(content_type: &str) -> bool {
    if is_builtin_thumbnailable(content_type) {
        return true;
    }
    THUMBNAILERS
        .get()
        .is_none_or(|index| index.supports(content_type))
}

/// The command lines that may draw a file of `content_type`, in the order they are
/// tried: the bundled helper first for the pictures it decodes and for `AppImages`, as it
/// needs nothing installed beside it, then every system entry claiming the type. There is
/// no other way: decoding in this process would put an untrusted file in front of a
/// decoder with the whole session behind it.
pub(super) fn commands_for(content_type: &str) -> Vec<Vec<String>> {
    let helper = is_builtin_thumbnailable(content_type)
        .then(bundled_helper)
        .flatten()
        .map(|helper| {
            let mut argv = vec![helper.to_string_lossy().into_owned()];
            if crate::appimage::readable(content_type) {
                argv.push("--appimage".into());
            } else if is_bundled_video(content_type) {
                argv.push("--video".into());
            }
            argv.extend(["%i", "%o", "%s"].map(String::from));
            argv
        });
    helper
        .into_iter()
        .chain(
            thumbnailers_for(content_type)
                .into_iter()
                .map(|t| t.argv.clone()),
        )
        .collect()
}

/// Runs on a worker thread. Writes a spec-compliant PNG (`Thumb::URI` / `Thumb::MTime`) to
/// `out` atomically.
pub(super) fn generate(
    path: &Path,
    uri: &str,
    mtime: u64,
    out: &Path,
    commands: &[Vec<String>],
) -> Result<(), Failure> {
    let Some(dir) = out.parent() else {
        return Err(Failure::OfTheMoment);
    };
    let _ = private_dir(dir);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = out.with_extension(format!("{}-{seq}.tmp.png", std::process::id()));
    let mut worst = Failure::OfTheFile;
    // Where several entries claim a type they are tried in turn: one that lacks a codec
    // the next one has, or hangs on a file, does not decide for the others.
    for argv in commands {
        let run = run_thumbnailer(argv, path, &tmp);
        // A cached thumbnail that does not name the file it was made from counts as
        // invalid, so one that does not say so is written again with the words.
        if run.is_ok()
            && (stamped_for(&tmp, mtime) || stamp(&tmp, uri, mtime))
            && fs::rename(&tmp, out).is_ok()
        {
            return Ok(());
        }
        let _ = fs::remove_file(&tmp);
        if matches!(run, Ok(()) | Err(Failure::OfTheMoment)) {
            worst = Failure::OfTheMoment;
        }
    }
    tracing::debug!("thumbnail {uri}: generation failed");
    Err(worst)
}

/// Locate our bundled `spiral-thumbnailer` executable beside the running binary,
/// in `<prefix>/libexec` relative to the binary, or in `LIBEXECDIR` / standard paths.
pub fn bundled_helper() -> Option<PathBuf> {
    static HELPER: OnceLock<Option<PathBuf>> = OnceLock::new();
    HELPER
        .get_or_init(|| {
            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                let sibling = dir.join("spiral-thumbnailer");
                if sibling.is_file() {
                    return Some(sibling);
                }
                if let Some(prefix) = dir.parent() {
                    let libexec = prefix.join("libexec").join("spiral-thumbnailer");
                    if libexec.is_file() {
                        return Some(libexec);
                    }
                }
            }
            for dir in [
                crate::config::LIBEXECDIR,
                "/usr/libexec",
                "/usr/lib/spiral",
                "/usr/local/libexec",
            ] {
                let candidate = Path::new(dir).join("spiral-thumbnailer");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
            crate::launch::find_program_in_path("spiral-thumbnailer")
        })
        .clone()
}

fn run_thumbnailer(argv: &[String], input: &Path, output: &Path) -> Result<(), Failure> {
    // Inside the sandbox the input is /tmp/in.<ext> and the output lands in a private
    // directory bound at /tmp/out, so the thumbnailer sees nothing else of the home.
    let work = output.with_extension("d");
    let ext = input
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let in_path = PathBuf::from(format!("/tmp/in{ext}"));
    let out_path = PathBuf::from("/tmp/out/thumb.png");
    let in_uri = uri_of_path(&in_path);
    let (in_s, out_s, size_s) = (
        in_path.to_string_lossy(),
        out_path.to_string_lossy(),
        SIZE.to_string(),
    );
    let argv: Vec<String> = argv
        .iter()
        .map(|a| {
            expand(
                a,
                &[('i', &in_s), ('u', &in_uri), ('o', &out_s), ('s', &size_s)],
            )
        })
        .collect();
    let Some(program) = argv.first() else {
        return Err(Failure::OfTheMoment);
    };
    let Some(sandbox) = crate::sandbox::command(program) else {
        return Err(Failure::OfTheMoment);
    };
    if private_dir(&work).is_err() {
        return Err(Failure::OfTheMoment);
    }
    let mut cmd = std::process::Command::new(&sandbox.argv[0]);
    cmd.args(&sandbox.argv[1..]);
    let font_cache = meridian_dirs::cache_home().join("fontconfig");
    cmd.args(["--ro-bind-try", "/etc/fonts", "/etc/fonts"]);
    cmd.args([
        "--ro-bind-try",
        "/var/cache/fontconfig",
        "/var/cache/fontconfig",
    ]);
    cmd.arg("--ro-bind-try").arg(&font_cache).arg(&font_cache);
    // Icons installed for the user alone, for the thumbnailers of launchers that name
    // them; bound where an icon lookup looks with `HOME=/tmp`.
    cmd.arg("--ro-bind-try")
        .arg(meridian_dirs::data_home().join("icons"))
        .arg("/tmp/.local/share/icons");
    cmd.arg("--ro-bind").arg(input).arg(&in_path);
    cmd.arg("--bind").arg(&work).arg("/tmp/out");
    cmd.arg("--");
    cmd.args(&argv);
    let run = crate::sandbox::run_bounded(&mut cmd, sandbox.seccomp, TIMEOUT);
    // What the thumbnailer left is copied out, not moved: see `read_output`.
    if run.as_ref().is_ok_and(|ran| ran.ok)
        && let Some(png) = crate::sandbox::read_output(&work.join("thumb.png"), OUTPUT_LIMIT)
            .filter(|png| png.starts_with(PNG_SIGNATURE))
        && !write_new(output, &png)
    {
        let _ = fs::remove_file(output);
    }
    let _ = fs::remove_dir_all(&work);
    match run {
        Ok(ran) if ran.ok && output.exists() => Ok(()),
        Ok(ran) => {
            tracing::debug!("thumbnailer {argv:?} failed: {}", ran.trouble);
            Err(if ran.timed_out {
                Failure::OfTheMoment
            } else {
                Failure::OfTheFile
            })
        }
        Err(e) => {
            tracing::debug!("thumbnailer {argv:?} could not start: {e}");
            Err(Failure::OfTheMoment)
        }
    }
}

/// `arg` with each `%` field code in `codes` replaced, in one pass: what a code is replaced
/// with is not looked at again, so a file whose name holds `%o` stays the file it is.
pub(super) fn expand(arg: &str, codes: &[(char, &str)]) -> String {
    let mut out = String::with_capacity(arg.len());
    let mut chars = arg.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let next = chars.clone().next();
        match codes.iter().find(|(code, _)| Some(*code) == next) {
            Some((_, value)) => {
                out.push_str(value);
                chars.next();
            }
            None => out.push(c),
        }
    }
    out
}

pub(super) struct Thumbnailer {
    pub(super) argv: Vec<String>,
    pub(super) mime_types: Vec<String>,
}

pub(super) struct ThumbnailerIndex {
    entries: Vec<Thumbnailer>,
    exact_mimes: HashSet<String>,
    unique_mimes: Vec<String>,
    verdicts: std::sync::Mutex<HashMap<String, bool>>,
}

impl ThumbnailerIndex {
    pub(super) fn from_entries(entries: Vec<Thumbnailer>) -> Self {
        let mut exact_mimes = HashSet::new();
        let mut unique_mimes = Vec::new();
        for entry in &entries {
            for mime in &entry.mime_types {
                if exact_mimes.insert(mime.clone()) {
                    unique_mimes.push(mime.clone());
                }
            }
        }
        Self {
            entries,
            exact_mimes,
            unique_mimes,
            verdicts: std::sync::Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn supports(&self, content_type: &str) -> bool {
        if self.exact_mimes.is_empty() {
            return false;
        }
        if self.exact_mimes.contains(content_type) {
            return true;
        }
        if let Ok(guard) = self.verdicts.lock()
            && let Some(&matched) = guard.get(content_type)
        {
            return matched;
        }
        let db = crate::entry::mime_db();
        let matched = self
            .unique_mimes
            .iter()
            .any(|declared| db.is_a(content_type, declared));
        if let Ok(mut guard) = self.verdicts.lock() {
            if guard.len() >= MAX_MIME_VERDICTS && !guard.contains_key(content_type) {
                guard.clear();
            }
            guard.insert(content_type.to_owned(), matched);
        }
        matched
    }
}

pub(super) fn thumbnailer_index() -> &'static ThumbnailerIndex {
    THUMBNAILERS
        .get_or_init(|| ThumbnailerIndex::from_entries(load_thumbnailers(&thumbnailer_dirs())))
}

/// Every system entry claiming the type, in the order they are tried. Runs on a worker
/// thread: the entries are read from disk the first time.
fn thumbnailers_for(content_type: &str) -> Vec<&'static Thumbnailer> {
    let db = crate::entry::mime_db();
    thumbnailer_index()
        .entries
        .iter()
        .filter(|t| t.mime_types.iter().any(|m| db.is_a(content_type, m)))
        .collect()
}

/// The user's thumbnailer entries, then those of `XDG_DATA_DIRS`.
fn thumbnailer_dirs() -> Vec<PathBuf> {
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::iter::once(meridian_dirs::data_home())
        .chain(std::env::split_paths(&system))
        .map(|dir| dir.join("thumbnailers"))
        .collect()
}

pub(super) fn load_thumbnailers(dirs: &[PathBuf]) -> Vec<Thumbnailer> {
    const GROUP: &str = "Thumbnailer Entry";
    let mut out = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        // The order of a directory listing is whatever the filesystem makes it, and it
        // decides which of two entries claiming a type is tried first; by name it is the
        // same on every machine, and a user's own entries come before the system's.
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Ok(file) = KeyFile::load(&path) else {
                continue;
            };
            let Some(argv) = file
                .string(GROUP, "Exec")
                .and_then(|exec| meridian_desktop::exec::split(&exec))
                .filter(|argv| !argv.is_empty())
            else {
                continue;
            };
            if let Some(try_exec) = file.string(GROUP, "TryExec")
                && crate::launch::find_program_in_path(&try_exec).is_none()
            {
                continue;
            }
            let Some(mime_types) = file.strings(GROUP, "MimeType") else {
                continue;
            };
            out.push(Thumbnailer { argv, mime_types });
        }
    }
    tracing::debug!("loaded {} thumbnailers", out.len());
    out
}
