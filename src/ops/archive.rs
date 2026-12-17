//! Extract and create archives with whatever command line tools are installed: 7-Zip,
//! bsdtar, GNU tar, unzip/zip, unrar/unar. Nothing is linked; a missing tool only removes
//! the formats it would have handled. Tools run inside the bubblewrap sandbox, and not at
//! all without it: an archive is a file from anywhere and its tool is a parser. Passwords
//! are never written down or logged. 7-Zip is told them on its standard input; the other
//! tools only take one on the command line, where other processes can read it while they
//! run, so 7-Zip is used wherever it can be.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::tr;

use crate::file_utils::find_program_in_path;
use meridian_toolkit::Secret;

use crate::ops::job::name;
use crate::ops::question::Question;
use crate::ops::walk::{Fail, Run, describe};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tool {
    SevenZip,
    Bsdtar,
    Tar,
    Unzip,
    Zip,
    Unrar,
    Unar,
}

impl Tool {
    /// The executable, the first of its names found on the path.
    fn path(self) -> Option<PathBuf> {
        let names: &[&str] = match self {
            Self::SevenZip => &["7zz", "7z", "7za"],
            Self::Bsdtar => &["bsdtar"],
            Self::Tar => &["tar"],
            Self::Unzip => &["unzip"],
            Self::Zip => &["zip"],
            Self::Unrar => &["unrar"],
            Self::Unar => &["unar"],
        };
        names.iter().find_map(|n| find_program_in_path(n))
    }

    /// What to install, for when nothing can open a format.
    fn hint(self) -> &'static str {
        match self {
            Self::SevenZip => "7-Zip (7zz)",
            Self::Bsdtar => "bsdtar",
            Self::Tar => "tar",
            Self::Unzip => "unzip",
            Self::Zip => "zip",
            Self::Unrar => "unrar",
            Self::Unar => "unar",
        }
    }
}

/// How the folders an archive is unpacked into, and packed in, start their names: beside
/// where the result goes, so it gets there by a rename.
const EXTRACT_WORK: &str = ".spiral-extract-";
const COMPRESS_WORK: &str = ".spiral-compress-";

/// Whether `name` is one of those folders, which are not worth showing, hidden files or
/// not: they come and go with the operation.
pub fn is_work_folder_name(name: &str) -> bool {
    name.starts_with(EXTRACT_WORK) || name.starts_with(COMPRESS_WORK)
}

/// The extractors able to read `mime`, in order of preference.
fn extractors(mime: &str) -> &'static [Tool] {
    const TAR: &[Tool] = &[Tool::Tar, Tool::Bsdtar];
    let db = crate::file_utils::mime_db();
    let is = |t: &str| db.is_a(mime, t);
    if is("application/zip") {
        &[Tool::SevenZip, Tool::Bsdtar, Tool::Unzip]
    } else if is("application/x-7z-compressed") {
        &[Tool::SevenZip, Tool::Bsdtar]
    } else if is("application/vnd.rar") || is("application/x-rar") {
        &[Tool::SevenZip, Tool::Unrar, Tool::Unar, Tool::Bsdtar]
    } else if is("application/x-tar") {
        &[Tool::Tar, Tool::Bsdtar, Tool::SevenZip]
    } else if [
        "application/x-compressed-tar",
        "application/x-bzip-compressed-tar",
        "application/x-xz-compressed-tar",
        "application/x-zstd-compressed-tar",
        "application/x-lzma-compressed-tar",
        "application/x-lzip-compressed-tar",
        "application/x-lz4-compressed-tar",
    ]
    .iter()
    .any(|t| is(t))
    {
        TAR
    } else if [
        "application/gzip",
        "application/x-xz",
        "application/x-bzip2",
        "application/zstd",
        "application/x-lzma",
    ]
    .iter()
    .any(|t| is(t))
    {
        &[Tool::SevenZip]
    } else if [
        "application/x-iso9660-image",
        "application/x-cd-image",
        "application/vnd.debian.binary-package",
        "application/x-rpm",
        "application/vnd.ms-cab-compressed",
        "application/x-cpio",
        "application/x-lha",
        "application/x-arj",
        "application/x-xar",
    ]
    .iter()
    .any(|t| is(t))
    {
        &[Tool::SevenZip, Tool::Bsdtar]
    } else {
        &[]
    }
}

/// Whether `mime` is a format Spiral knows how to extract, tools permitting.
pub fn is_archive(mime: &str) -> bool {
    !extractors(mime).is_empty()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Format {
    pub extension: &'static str,
    pub description: String,
}

/// The formats an archive can be created in with the tools installed.
pub fn creatable_formats() -> Vec<Format> {
    let has = |t: Tool| t.path().is_some();
    let filter = |n: &str| find_program_in_path(n).is_some();
    let mut out = Vec::new();
    if has(Tool::Zip) || has(Tool::SevenZip) {
        out.push(Format {
            extension: ".zip",
            description: tr!("opens-on-any-system-without-extra"),
        });
    }
    if has(Tool::Tar) && filter("xz") {
        out.push(Format {
            extension: ".tar.xz",
            description: tr!("small-archives-slower-to-create"),
        });
    }
    if has(Tool::Tar) && filter("zstd") {
        out.push(Format {
            extension: ".tar.zst",
            description: tr!("fast-to-create-and-to-extract"),
        });
    }
    if has(Tool::SevenZip) {
        out.push(Format {
            extension: ".7z",
            description: tr!("small-archives-may-need-an-extra"),
        });
    }
    if has(Tool::Tar) && filter("gzip") {
        out.push(Format {
            extension: ".tar.gz",
            description: tr!("widely-supported-larger-archives"),
        });
    }
    out
}

/// The archive's name without its extension, a double one included.
pub fn stem(file_name: &str) -> &str {
    let mut stem = file_name;
    if let Some(i) = stem.rfind('.').filter(|&i| i > 0) {
        stem = &stem[..i];
    }
    if let Some(s) = stem.strip_suffix(".tar") {
        stem = s;
    }
    stem
}

/// A name in `dir` not taken yet: `name`, then `name (2)`, `name (3)`, …
fn unique_name(dir: &Path, name: &str, ext: &str) -> String {
    (1..)
        .map(|n| {
            if n == 1 {
                format!("{name}{ext}")
            } else {
                format!("{name} ({n}){ext}")
            }
        })
        .find(|candidate| fs::symlink_metadata(dir.join(candidate)).is_err())
        .unwrap_or_else(|| format!("{name}{ext}"))
}

/// A folder the tool works in, removed with whatever is left in it once it goes.
struct WorkDir(PathBuf);

impl WorkDir {
    fn create(dest: &Path, prefix: &str) -> std::io::Result<Self> {
        static WORK_SEQ: AtomicU64 = AtomicU64::new(0);
        for _ in 0..64 {
            let seq = WORK_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dest.join(format!("{prefix}{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate work directory",
        ))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One run of a tool: what it is run with, what it may see, and where.
struct Command {
    argv: Vec<String>,
    /// (host path, sandbox path, writable)
    binds: Vec<(PathBuf, PathBuf, bool)>,
    cwd: PathBuf,
    /// What the tool reads on its standard input: a password, for 7-Zip.
    stdin: Option<String>,
    /// A file for its standard input instead: the archive, for tar.
    input: Option<File>,
}

/// What one of tar's checkpoints stands for, a record.
const RECORD: u64 = 10240;

/// A 7-Zip style "NN%" progress line.
fn percent(line: &str) -> Option<f64> {
    line.split_once('%')?
        .0
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|p| p.is_finite() && (0.0..=100.0).contains(p))
}

/// The number of records in one of tar's checkpoint lines, "tar: #100".
fn checkpoint(line: &str) -> Option<u64> {
    line.rsplit_once(": #")?.1.parse().ok()
}

/// Runs `cmd`; each line it prints goes to `progress`, and those it does not claim are
/// kept as the error text. `read` is called about ten times a second with the bytes the
/// tool has read so far, zero where the kernel does not say, which is progress for a tool
/// that reports none of its own and a floor under one that reports it coarsely.
fn run_tool(
    job: &mut Run,
    cmd: Command,
    progress: &mut dyn FnMut(&mut Run, &str) -> bool,
    read: &mut dyn FnMut(&mut Run, u64),
) -> Result<(), Fail> {
    let Some(sandbox) = crate::sandbox::command(&cmd.argv[0]) else {
        return Err(Fail::Failed(tr!("bubblewrap-is-not-installed-so-archive")));
    };
    let failed = |e: std::io::Error| Fail::Failed(describe(&e));
    let mut command = std::process::Command::new(&sandbox.argv[0]);
    command.args(&sandbox.argv[1..]);
    for (host, inner, writable) in &cmd.binds {
        command
            .arg(if *writable { "--bind" } else { "--ro-bind" })
            .arg(host)
            .arg(inner);
    }
    command
        .arg("--chdir")
        .arg(&cmd.cwd)
        .arg("--")
        .args(&cmd.argv);
    let (output, writer) = std::io::pipe().map_err(failed)?;
    command
        .stdout(writer.try_clone().map_err(failed)?)
        .stderr(writer);
    match (&cmd.stdin, cmd.input) {
        (Some(_), _) => command.stdin(Stdio::piped()),
        (None, Some(input)) => command.stdin(input),
        (None, None) => command.stdin(Stdio::null()),
    };
    let mut child = command.spawn().map_err(failed)?;
    // The writing ends go with the command, so the output ends when the tool does.
    drop(command);
    drop(sandbox.seccomp);
    crate::sandbox::stand_aside(child.id());
    if let (Some(text), Some(mut stdin)) = (&cmd.stdin, child.stdin.take()) {
        let _ = stdin.write_all(text.as_bytes());
    }
    let lines = read_lines(output);
    let mut meter = crate::sandbox::ReadMeter::new(child.id());
    let mut tail: Vec<String> = Vec::new();
    let mut ticked = Instant::now();
    loop {
        match lines.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                if !progress(job, &line) {
                    tail.push(line);
                    if tail.len() > 20 {
                        tail.remove(0);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if ticked.elapsed() >= Duration::from_millis(100) {
            ticked = Instant::now();
            read(job, meter.bytes().unwrap_or(0));
            if job.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Fail::Cancelled);
            }
        }
    }
    let status = child.wait().map_err(failed)?;
    if status.success() {
        return Ok(());
    }
    if status.signal().is_some() && job.is_cancelled() {
        return Err(Fail::Cancelled);
    }
    let said = tail
        .iter()
        .rev()
        .find(|l| !l.starts_with("Scanning") && !l.chars().all(|c| c.is_ascii_digit()))
        .cloned()
        .unwrap_or_else(|| status.to_string());
    Err(Fail::Failed(said))
}

/// The lines of `output`, read on a thread of their own. 7-Zip redraws its percentage
/// with backspaces, which end a line here as returns do.
fn read_lines(mut output: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut pending = String::new();
        let mut buffer = [0u8; 4096];
        while let Ok(read) = output.read(&mut buffer) {
            if read == 0 {
                break;
            }
            pending.push_str(&String::from_utf8_lossy(&buffer[..read]));
            while let Some(cut) = pending.find(['\r', '\n', '\u{8}']) {
                let line = pending[..cut].trim().to_owned();
                pending.drain(..=cut);
                if !line.is_empty() && tx.send(line).is_err() {
                    return;
                }
            }
        }
        let rest = pending.trim();
        if !rest.is_empty() {
            let _ = tx.send(rest.to_owned());
        }
    });
    rx
}

fn no_tool(file: &Path, tools: &[Tool]) -> Fail {
    let hints: Vec<&str> = tools.iter().map(|t| t.hint()).collect();
    Fail::Failed(tr!(
        "cannot-extract-name-install-programs",
        name = name(file),
        programs = hints.join(", ")
    ))
}

/// What tells GNU tar how an archive of `mime` is compressed, which it does not find out
/// for itself when the archive is its standard input. None where that is not known.
fn tar_filter(mime: &str) -> Option<&'static [&'static str]> {
    const FILTERS: &[(&str, &[&str])] = &[
        ("application/x-compressed-tar", &["-z"]),
        ("application/x-bzip-compressed-tar", &["-j"]),
        ("application/x-xz-compressed-tar", &["-J"]),
        ("application/x-zstd-compressed-tar", &["--zstd"]),
        ("application/x-lzma-compressed-tar", &["--lzma"]),
        ("application/x-lzip-compressed-tar", &["--lzip"]),
        ("application/x-lz4-compressed-tar", &["-I", "lz4"]),
        ("application/x-tar", &[]),
    ];
    let db = crate::file_utils::mime_db();
    FILTERS
        .iter()
        .find(|(t, _)| db.is_a(mime, t))
        .map(|(_, filter)| *filter)
}

/// Whether a tool's output line says the archive wanted a password it did not get.
fn wants_password(line: &str) -> bool {
    let trimmed = line.trim_start().to_lowercase();
    const PROGRESS_PREFIXES: &[&str] = &[
        "inflating:",
        "extracting:",
        "creating:",
        "linking:",
        "storing:",
        "updating:",
        "adding:",
        "testing:",
    ];
    if PROGRESS_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
    {
        return false;
    }
    const PASSWORD_PHRASES: &[&str] = &[
        "incorrect password",
        "wrong password",
        "enter password",
        "password is incorrect",
        "requires a password",
        "password:",
        "passphrase",
        "encrypted archive",
        "encrypted file",
        "can not open encrypted",
        "cannot open encrypted",
        "data error in encrypted",
    ];
    PASSWORD_PHRASES.iter().any(|p| trimmed.contains(p))
}

/// The arguments `tool` extracts `input` into `out` with, told `password` up front, an
/// empty one on the first try, so an encrypted archive fails at once instead of waiting on
/// a terminal that is not there. What it says on the way out is what asks for the password.
fn extract_argv(
    tool: Tool,
    exe: &str,
    (input, out): (&str, &str),
    filter: Option<&[&str]>,
    password: Option<&str>,
) -> Vec<String> {
    let pass = password.unwrap_or("");
    let strings = |args: &[&str]| args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    match tool {
        // No -p: the password comes on standard input.
        Tool::SevenZip => strings(&[exe, "x", "-y", "-bso0", "-bsp1", &format!("-o{out}"), input]),
        Tool::Tar if filter.is_some() => {
            let mut argv = strings(&[exe, "-x"]);
            argv.extend(filter.into_iter().flatten().map(|f| (*f).to_owned()));
            argv.extend(strings(&["-f", "-", "-C", out]));
            argv
        }
        Tool::Bsdtar | Tool::Tar => {
            let mut argv = strings(&[exe, "-xf", input, "-C", out]);
            if let (Tool::Bsdtar, Some(pass)) = (tool, password) {
                argv.extend(strings(&["--passphrase", pass]));
            }
            argv
        }
        // Not -q: the "incorrect password" line is the one thing worth reading.
        Tool::Unzip => strings(&[exe, "-o", "-P", pass, input, "-d", out]),
        Tool::Unrar => {
            let pass = password.map_or_else(|| "-p-".to_owned(), |p| format!("-p{p}"));
            strings(&[exe, "x", "-o+", "-idq", &pass, input, &format!("{out}/")])
        }
        Tool::Unar => strings(&[exe, "-q", "-D", "-p", pass, "-o", out, input]),
        Tool::Zip => Vec::new(),
    }
}

/// Whether `tool` is given a password among its arguments, which any program can read
/// while it runs, rather than on its standard input.
fn takes_password_in_arguments(tool: Tool) -> bool {
    const MARK: &str = "\u{1}password\u{1}";
    extract_argv(tool, "tool", ("in", "out"), None, Some(MARK))
        .iter()
        .any(|argument| argument.contains(MARK))
}

/// Extracts each archive into `dest`. A single top-level entry lands as itself, anything
/// else inside a folder named after the archive; names already taken are never
/// overwritten. An encrypted archive asks for its password and is tried again until it
/// opens or the asking is given up.
pub(super) fn extract(job: &mut Run, archives: &[PathBuf], dest: &Path) -> Result<(), Fail> {
    // Progress is by the bytes of the archives themselves, as far as the tool has read.
    let sizes: Vec<u64> = archives
        .iter()
        .map(|a| fs::metadata(a).map_or(0, |m| m.len()))
        .collect();
    job.bytes_total = sizes.iter().sum();
    job.note_dest_dir(dest);
    job.start_clock();
    let mut before = 0u64;
    for (at, (archive, &size)) in archives.iter().zip(&sizes).enumerate() {
        job.check()?;
        let mime = crate::file_utils::mime_db().guess_file(archive);
        let tools = extractors(&mime);
        let Some((tool, exe)) = tools.iter().find_map(|t| t.path().map(|p| (*t, p))) else {
            return Err(no_tool(archive, tools));
        };
        job.set_detail(Some(tr!("extracting-name", name = name(archive))));
        // tar reads the archive on its standard input, a file of ours, and where that file
        // stands is how far tar is.
        let filter = (tool == Tool::Tar).then(|| tar_filter(&mime)).flatten();
        let work = WorkDir::create(dest, EXTRACT_WORK).map_err(|e| Fail::Failed(describe(&e)))?;
        let file_name = name(archive);
        let input = PathBuf::from("/tmp/in").join(&file_name);
        let out = PathBuf::from("/tmp/out");
        let exe = exe.to_string_lossy().into_owned();
        let (input_s, out_s) = (
            input.to_string_lossy().into_owned(),
            out.to_string_lossy().into_owned(),
        );
        let mut password: Option<Secret> = None;
        loop {
            let reading = match filter {
                Some(_) => Some(File::open(archive).map_err(|e| Fail::Failed(describe(&e)))?),
                None => None,
            };
            let handed = match &reading {
                Some(file) => Some(file.try_clone().map_err(|e| Fail::Failed(describe(&e)))?),
                None => None,
            };
            let pass = password.as_ref().map(Secret::as_str);
            let cmd = Command {
                argv: extract_argv(tool, &exe, (&input_s, &out_s), filter, pass),
                binds: vec![
                    (archive.clone(), input.clone(), false),
                    (work.0.clone(), out.clone(), true),
                ],
                cwd: out.clone(),
                // 7-Zip asks for the password when it finds the archive wants one, and
                // reads it here; an empty one fails at once, as on the command line.
                stdin: (tool == Tool::SevenZip).then(|| format!("{}\n", pass.unwrap_or(""))),
                input: handed,
            };
            let mut encrypted = false;
            // What the tool says of itself and how much of the archive it has read, the
            // further of the two, never backwards and never past the archive.
            let advance = |job: &mut Run, at: u64| {
                let at = at.min(before + size);
                if at > job.bytes_done {
                    job.bytes_done = at;
                    job.report(false);
                }
            };
            let result = {
                let mut progress = |job: &mut Run, line: &str| {
                    encrypted |= wants_password(line);
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        clippy::cast_precision_loss,
                        reason = "a share of the archive's size"
                    )]
                    let at =
                        percent(line).map(|p| before + (size as f64 * p.min(100.0) / 100.0) as u64);
                    at.inspect(|&at| advance(job, at)).is_some()
                };
                // What a tool has read is only asked of those that say nothing
                // themselves: 7-Zip reads a block ahead of what it has unpacked, and the
                // bar would be there before the files are.
                let mut read = |job: &mut Run, n: u64| {
                    let read = match reading.as_ref() {
                        Some(mut file) => file.stream_position().unwrap_or(0),
                        None if tool == Tool::SevenZip => 0,
                        None => n,
                    };
                    advance(job, before + read);
                };
                run_tool(job, cmd, &mut progress, &mut read)
            };
            match result {
                Ok(()) => break,
                Err(Fail::Failed(_)) if encrypted => {}
                Err(e) => return Err(e),
            }
            // A wrong password can leave empty or garbled files behind.
            fs::remove_dir_all(&work.0)
                .and_then(|()| fs::create_dir(&work.0))
                .map_err(|e| Fail::Failed(describe(&e)))?;
            // The next attempt starts this archive over, and so does the bar.
            job.bytes_done = before;
            let asked = archive.clone();
            let exposed_to = takes_password_in_arguments(tool).then(|| tool.hint());
            let answer = job.ask(|reply| Question::Password {
                archive: asked,
                exposed_to,
                reply,
            });
            job.set_detail(Some(tr!("extracting-name", name = name(archive))));
            password = Some(answer.flatten().ok_or(Fail::Cancelled)?);
        }
        let created = place(&work.0, dest, &file_name).map_err(|e| Fail::Failed(describe(&e)))?;
        job.outcome.created.push(created);
        job.files_done = at as u64 + 1;
        before += size;
        job.bytes_done = before;
        job.report(true);
    }
    job.set_detail(None);
    Ok(())
}

fn move_unique(from: &Path, dest: &Path, base: &str, ext: &str) -> std::io::Result<PathBuf> {
    for _ in 0..64 {
        let target = dest.join(unique_name(dest, base, ext));
        match crate::ops::walk::rename_noreplace(from, &target) {
            Ok(()) => return Ok(target),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not find a free target name",
    ))
}

/// Moves what an archive left in `work` to its final name in `dest`: a single entry
/// keeps its own name, anything else is a folder named after the archive.
fn place(work: &Path, dest: &Path, file_name: &str) -> std::io::Result<PathBuf> {
    let entries: Vec<PathBuf> = fs::read_dir(work)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    match entries.as_slice() {
        [single] => {
            let entry_name = name(single);
            let (base, ext) = match entry_name.rfind('.').filter(|&i| i > 0 && single.is_file()) {
                Some(i) => (&entry_name[..i], &entry_name[i..]),
                None => (entry_name.as_str(), ""),
            };
            move_unique(single, dest, base, ext)
        }
        _ => move_unique(work, dest, stem(file_name), ""),
    }
}

/// The size of every file under `path` by its path in the archive, folders as nothing.
fn sizes(path: &Path, rel: String, out: &mut HashMap<String, u64>) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.is_dir() {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            let rel = format!("{rel}/{}", entry.file_name().to_string_lossy());
            sizes(&entry.path(), rel, out);
        }
        out.insert(rel, 0);
    } else {
        out.insert(rel, meta.len());
    }
}

/// What tar writes for an entry that holds `size` bytes: a header, and the file filled
/// up to whole blocks. Its checkpoints count what it writes.
fn in_tar(size: u64) -> u64 {
    512 + size.div_ceil(512) * 512
}

/// Computes unique relative archive paths for `files`. Keeps flat basenames when
/// all names are distinct; otherwise preserves relative paths from the common
/// ancestor directory so files with identical basenames in different folders never
/// collide inside the archive or sandbox.
fn archive_entry_paths(files: &[PathBuf]) -> Vec<(PathBuf, PathBuf)> {
    let mut unique: Vec<PathBuf> = Vec::with_capacity(files.len());
    let mut seen = std::collections::HashSet::new();
    for file in files {
        if seen.insert(file.clone()) {
            unique.push(file.clone());
        }
    }
    let dir_roots: Vec<PathBuf> = unique
        .iter()
        .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        .cloned()
        .collect();
    unique.retain(|p| !dir_roots.iter().any(|dir| p != dir && p.starts_with(dir)));

    let mut flat_names = std::collections::HashSet::new();
    let all_flat_unique = unique.iter().all(|p| {
        let base = name(p);
        !base.is_empty() && flat_names.insert(base)
    });
    if all_flat_unique {
        return unique
            .into_iter()
            .map(|p| {
                let rel = PathBuf::from(name(&p));
                (p, rel)
            })
            .collect();
    }

    let ancestor = common_ancestor_dir(&unique);
    let mut used = std::collections::HashSet::new();
    unique
        .into_iter()
        .map(|src| {
            let raw_rel = ancestor
                .as_ref()
                .and_then(|root| src.strip_prefix(root).ok())
                .filter(|rel| !rel.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from(name(&src)), Path::to_path_buf);
            let rel = unique_rel_path(raw_rel, &mut used);
            (src, rel)
        })
        .collect()
}

fn common_ancestor_dir(files: &[PathBuf]) -> Option<PathBuf> {
    let mut iter = files.iter().filter_map(|p| p.parent());
    let mut prefix = iter.next()?.to_path_buf();
    for parent in iter {
        let mut shared = PathBuf::new();
        for (a, b) in prefix.components().zip(parent.components()) {
            if a == b {
                shared.push(a.as_os_str());
            } else {
                break;
            }
        }
        prefix = shared;
    }
    (!prefix.as_os_str().is_empty()).then_some(prefix)
}

fn unique_rel_path(candidate: PathBuf, used: &mut std::collections::HashSet<PathBuf>) -> PathBuf {
    if used.insert(candidate.clone()) {
        return candidate;
    }
    let file_name = name(&candidate);
    let parent = candidate.parent().map(Path::to_path_buf);
    let mut n = 2usize;
    loop {
        let renamed = format!("{n}-{file_name}");
        let next = match &parent {
            Some(p) if !p.as_os_str().is_empty() => p.join(&renamed),
            _ => PathBuf::from(&renamed),
        };
        if used.insert(next.clone()) {
            return next;
        }
        n += 1;
    }
}

/// Packs `files` into `dest/file_name`, encrypted with `password` where there is one.
pub(super) fn compress(
    job: &mut Run,
    files: &[PathBuf],
    dest: &Path,
    file_name: &str,
    password: Option<&Secret>,
) -> Result<(), Fail> {
    if files.is_empty() {
        return Ok(());
    }
    let ext = &file_name[stem(file_name).len()..];
    let seven = Tool::SevenZip.path();
    let (tool, exe) = match ext {
        // With a password 7-Zip comes first: it encrypts zips with AES, zip itself only
        // knows the old PKWARE scheme.
        ".zip" => match (Tool::Zip.path(), &seven) {
            (Some(p), _) if password.is_none() => (Tool::Zip, p),
            (_, Some(p)) => (Tool::SevenZip, p.clone()),
            (Some(p), None) => (Tool::Zip, p),
            (None, None) => {
                return Err(Fail::Failed(tr!("creating-zip-archives-needs-zip-or")));
            }
        },
        ".7z" => match seven {
            Some(p) => (Tool::SevenZip, p),
            None => {
                return Err(Fail::Failed(tr!("n-7-zip-is-required-to-create-7z")));
            }
        },
        _ => match Tool::Tar.path() {
            Some(p) => (Tool::Tar, p),
            None => {
                return Err(Fail::Failed(tr!("tar-is-required-to-create-tar")));
            }
        },
    };
    job.set_detail(Some(tr!("compressing")));
    let entries = archive_entry_paths(files);
    if entries.is_empty() {
        return Ok(());
    }
    let mut sizes_of = HashMap::new();
    for (file, rel) in &entries {
        sizes(file, rel.to_string_lossy().into_owned(), &mut sizes_of);
    }
    let total: u64 = match tool {
        Tool::Tar => sizes_of.values().map(|size| in_tar(*size)).sum(),
        _ => sizes_of.values().sum(),
    };
    job.bytes_total = total;
    job.note_dest_dir(dest);
    job.set_detail(None);
    job.start_clock();

    let work = WorkDir::create(dest, COMPRESS_WORK).map_err(|e| Fail::Failed(describe(&e)))?;
    let archive_stem = stem(file_name);
    let archive_ext = &file_name[archive_stem.len()..];
    let final_name = unique_name(dest, archive_stem, archive_ext);
    let (src_root, out_dir) = (PathBuf::from("/tmp/src"), PathBuf::from("/tmp/out"));
    let out = out_dir.join(&final_name).to_string_lossy().into_owned();
    let exe = exe.to_string_lossy().into_owned();
    let mut argv: Vec<String> = match (tool, ext) {
        (Tool::Zip, _) => vec![exe, "-r".into(), "-y".into()],
        (Tool::SevenZip, ".zip") => vec![
            exe,
            "a".into(),
            "-tzip".into(),
            "-bso0".into(),
            "-bsp1".into(),
        ],
        (Tool::SevenZip, _) => vec![exe, "a".into(), "-bso0".into(), "-bsp1".into()],
        // A line for every hundred records written, which no name in the archive can be
        // taken for.
        _ => vec![
            exe,
            "--checkpoint=100".into(),
            "--checkpoint-action=echo=#%u".into(),
            "-caf".into(),
        ],
    };
    match (password, tool, ext) {
        (Some(pass), Tool::Zip, _) => argv.extend(["-P".into(), pass.as_str().to_owned()]),
        // A bare -p makes 7-Zip read the password from standard input.
        (Some(_), Tool::SevenZip, ".zip") => argv.extend(["-p".into(), "-mem=AES256".into()]),
        (Some(_), Tool::SevenZip, _) => argv.push("-p".into()),
        _ => {}
    }
    argv.push(out);
    // Names are relative paths under the sandbox source root; `--` prevents leading dashes
    // from being parsed as options.
    argv.push("--".into());
    argv.extend(
        entries
            .iter()
            .map(|(_, rel)| rel.to_string_lossy().into_owned()),
    );
    let mut binds: Vec<(PathBuf, PathBuf, bool)> = entries
        .iter()
        .map(|(src, rel)| (src.clone(), src_root.join(rel), false))
        .collect();
    binds.push((work.0.clone(), out_dir, true));
    let cmd = Command {
        argv,
        binds,
        cwd: src_root,
        stdin: password
            .filter(|_| tool == Tool::SevenZip)
            .map(|pass| format!("{}\n", pass.as_str())),
        input: None,
    };
    // What a tool says of itself and what it has read of the sources, the further of the
    // two, never backwards and never past what there is to pack.
    let advance = |job: &mut Run, at: u64| {
        let at = at.min(total);
        if at > job.bytes_done {
            job.bytes_done = at;
            job.report(false);
        }
    };
    // 7-Zip reports a percentage and tar the number of records written ("tar: #100"). zip
    // says nothing while it packs and names each entry once it is done with it ("adding:
    // a/b (deflated 3%)"), which the size table turns into bytes.
    let mut packed = 0u64;
    let mut progress = |job: &mut Run, line: &str| {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "a share of the total"
        )]
        let at = match tool {
            Tool::SevenZip => percent(line).map(|p| (total as f64 * p / 100.0) as u64),
            Tool::Tar => checkpoint(line).map(|records| records.saturating_mul(RECORD)),
            _ => line
                .strip_prefix("adding: ")
                .and_then(|r| r.rsplit_once(" ("))
                .map(|(n, _)| n.trim_end_matches('/'))
                .and_then(|n| sizes_of.remove(n))
                .map(|size| {
                    packed += size;
                    packed
                }),
        };
        at.inspect(|&at| advance(job, at)).is_some()
    };
    // Only zip, which says nothing until an entry is packed; 7-Zip and tar report their
    // own progress, and both read further ahead than they have written.
    let mut read = |job: &mut Run, n: u64| {
        if tool == Tool::Zip {
            advance(job, n);
        }
    };
    run_tool(job, cmd, &mut progress, &mut read)?;
    let target = move_unique(&work.0.join(&final_name), dest, archive_stem, archive_ext)
        .map_err(|e| Fail::Failed(describe(&e)))?;
    job.outcome.created.push(target);
    job.bytes_done = total;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_7_zip_is_told_a_password_away_from_its_arguments() {
        use super::{Tool, takes_password_in_arguments};
        assert!(!takes_password_in_arguments(Tool::SevenZip));
        for tool in [Tool::Bsdtar, Tool::Unzip, Tool::Unrar, Tool::Unar] {
            assert!(takes_password_in_arguments(tool), "{tool:?}");
        }
    }

    use super::*;

    #[test]
    fn archives_are_told_by_their_types() {
        assert!(is_archive("application/zip"));
        assert!(is_archive("application/x-compressed-tar"));
        assert!(!is_archive("text/plain"));
        assert!(!is_archive("inode/directory"));
        assert_eq!(stem("a.tar.gz"), "a");
        assert_eq!(stem("b.zip"), "b");
    }

    #[test]
    fn what_tar_says_and_is_told() {
        assert_eq!(checkpoint("/usr/bin/tar: #300"), Some(300));
        assert_eq!(checkpoint("tar: a #1: Cannot open"), None);
        assert_eq!(in_tar(0), 512);
        assert_eq!(in_tar(513), 512 + 1024);
        assert_eq!(
            tar_filter("application/x-xz-compressed-tar"),
            Some(&["-J"][..])
        );
        assert_eq!(tar_filter("application/x-tar"), Some(&[][..]));
        assert_eq!(tar_filter("application/zip"), None);
    }

    #[test]
    fn a_tools_lines_end_at_returns_and_backspaces() {
        let lines = read_lines(std::io::Cursor::new(
            b"10%\x08\x08\x0820%\rdone\nlast".to_vec(),
        ));
        let got: Vec<String> = lines.iter().collect();
        assert_eq!(got, ["10%", "20%", "done", "last"]);
    }

    #[test]
    fn work_dirs_are_distinct_and_percent_rejects_out_of_range_values() {
        let dir = tempfile::tempdir().unwrap();
        let a = WorkDir::create(dir.path(), COMPRESS_WORK).unwrap();
        let b = WorkDir::create(dir.path(), COMPRESS_WORK).unwrap();
        assert_ne!(a.0, b.0);
        assert!(a.0.is_dir() && b.0.is_dir());
        assert_eq!(percent("42%"), Some(42.0));
        assert_eq!(percent("-5%"), None);
        assert_eq!(percent("150%"), None);
        assert_eq!(percent("NaN%"), None);
    }

    #[test]
    fn wants_password_ignores_filenames_and_catches_real_prompts() {
        for benign in [
            "  inflating: /tmp/out/passwords.txt",
            " extracting: encrypted_notes.md",
            "   creating: passphrase_backup/",
            "    storing: my_password_list.csv",
            "    testing: encrypted.dat  OK",
        ] {
            assert!(
                !wants_password(benign),
                "progress line must not trigger password prompt: {benign:?}"
            );
        }
        for prompt in [
            "skipping: secret.txt  incorrect password",
            "ERROR: Wrong password : secret.txt",
            "Enter password (will not be echoed):",
            "bsdtar: Passphrase required for this entry",
            "The specified password is incorrect.",
            "This archive requires a password to unpack.",
            "Can not open encrypted archive. Wrong password?",
        ] {
            assert!(
                wants_password(prompt),
                "password error must trigger prompt: {prompt:?}"
            );
        }
    }

    #[test]
    fn compress_preserves_duplicate_basenames_from_different_folders() {
        use crate::ops::job::{JobKind, JobStatus};
        use crate::ops::manager::JobManager;
        use crate::ops::walk::JobEvent;

        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        let out = dir.path().join("out");
        let extracted = dir.path().join("extracted");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::create_dir_all(&extracted).unwrap();
        let file_a = a.join("report.txt");
        let file_b = b.join("report.txt");
        fs::write(&file_a, "from-a").unwrap();
        fs::write(&file_b, "from-b").unwrap();

        assert_eq!(
            archive_entry_paths(&[file_a.clone(), file_b.clone()]),
            vec![
                (file_a.clone(), PathBuf::from("a/report.txt")),
                (file_b.clone(), PathBuf::from("b/report.txt")),
            ]
        );
        if !crate::sandbox::available() {
            return;
        }

        let mut mgr = JobManager::new();
        let rx = mgr.receiver();
        let id = mgr.start(JobKind::Compress {
            files: vec![file_a, file_b],
            dest: out,
            file_name: "dups.tar.gz".into(),
            password: None,
        });
        let archive = loop {
            match rx.recv_blocking().unwrap() {
                JobEvent::Progress(s) => mgr.on_progress(s),
                JobEvent::Asked(q) => panic!("unexpected prompt: {q:?}"),
                JobEvent::Finished {
                    snapshot,
                    failure,
                    outcome,
                } if snapshot.id == id => {
                    let ended = mgr.on_finished(snapshot, failure, outcome).unwrap();
                    assert_eq!(ended.status, JobStatus::Done, "{:?}", ended.failure);
                    break ended.outcome.created[0].clone();
                }
                JobEvent::Finished { .. } => {}
            }
        };

        let id2 = mgr.start(JobKind::Extract {
            archives: vec![archive],
            dest: extracted,
        });
        let landed = loop {
            match rx.recv_blocking().unwrap() {
                JobEvent::Progress(s) => mgr.on_progress(s),
                JobEvent::Asked(q) => panic!("unexpected prompt: {q:?}"),
                JobEvent::Finished {
                    snapshot,
                    failure,
                    outcome,
                } if snapshot.id == id2 => {
                    let ended = mgr.on_finished(snapshot, failure, outcome).unwrap();
                    assert_eq!(ended.status, JobStatus::Done, "{:?}", ended.failure);
                    break ended.outcome.created[0].clone();
                }
                JobEvent::Finished { .. } => {}
            }
        };
        assert_eq!(
            fs::read_to_string(landed.join("a/report.txt")).unwrap(),
            "from-a"
        );
        assert_eq!(
            fs::read_to_string(landed.join("b/report.txt")).unwrap(),
            "from-b"
        );
    }
}
