//! Freedesktop thumbnails: reused from `~/.cache/thumbnails` while they carry the time
//! their file was last written, otherwise made by the bundled helper (pictures it decodes,
//! `AppImages`) or the system's `.thumbnailer` entries, a few at a time and the rows shown
//! last first. Every thumbnailer runs inside bubblewrap, which is required: a decoder
//! is fed files from anywhere and there is no unconfined path for it to take.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use md5::{Digest, Md5};
use meridian_desktop::exec::uri_of_path;
use meridian_desktop::keyfile::KeyFile;

use crate::entry::FileEntry;

/// How long one thumbnailer may take before it is killed.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(20);
const SIZE: u32 = 256;

/// The eight bytes every PNG starts with.
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Largest thumbnail taken from a thumbnailer. One at the size asked for is a few hundred
/// kilobytes; some draw larger than asked, none this large.
const OUTPUT_LIMIT: u64 = 32 << 20;

/// Files waiting for a thumbnail past this many are forgotten, those asked for longest ago
/// first: scrolling through a folder of thousands must not leave a queue of rows long gone.
const WAITING_LIMIT: usize = 512;

/// Answers kept, for rows built again (another window on the same folder, the folder read
/// again): enough for several screens of a large folder, oldest forgotten first.
const ANSWERS_KEPT: usize = 4096;

/// Maximum entries kept in the UI-side ready-thumbnail overlay map.
const OVERLAY_LIMIT: usize = 8192;

/// Coalescing window for newly generated thumbnails so UI grid/list rebuilds
/// batch smoothly instead of firing every frame.
const BATCH_COALESCE: Duration = Duration::from_millis(60);

/// UI-thread side store of arriving thumbnails keyed by file path and
/// `(mtime, thumb_path)`, decoupled from `Rc<Vec<FileEntry>>` so thumbnail
/// batches never trigger `Rc::make_mut` deep clones of entry vectors.
#[derive(Debug, Clone, Default)]
pub struct ThumbnailStore {
    entries: Rc<RefCell<HashMap<PathBuf, (u64, PathBuf)>>>,
    order: Rc<RefCell<VecDeque<PathBuf>>>,
    #[cfg(test)]
    lookups: Rc<Cell<usize>>,
}

impl ThumbnailStore {
    pub(crate) fn insert_batch(&self, batch: &[(PathBuf, u64, PathBuf)]) {
        let mut entries = self.entries.borrow_mut();
        let mut order = self.order.borrow_mut();
        for (path, modified, thumb) in batch {
            if !entries.contains_key(path) {
                order.push_back(path.clone());
            }
            entries.insert(path.clone(), (*modified, thumb.clone()));
        }
        while entries.len() > OVERLAY_LIMIT {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            entries.remove(&oldest);
        }
    }

    pub(crate) fn thumbnail_for(&self, entry: &FileEntry) -> Option<PathBuf> {
        #[cfg(test)]
        self.lookups.set(self.lookups.get() + 1);
        if entry.is_dir || entry.thumbnail.is_some() {
            return entry.thumbnail.clone();
        }
        let expected = mtime_of(entry);
        self.entries
            .borrow()
            .get(&entry.path)
            .filter(|(modified, _)| *modified == expected)
            .map(|(_, thumb)| thumb.clone())
    }

    pub(crate) fn attach_to(&self, entry: &mut FileEntry) {
        if !entry.is_dir
            && entry.thumbnail.is_none()
            && let Some(thumb) = self.thumbnail_for(entry)
        {
            entry.thumbnail = Some(thumb);
        }
    }

    #[cfg(test)]
    pub(crate) fn lookup_count(&self) -> usize {
        self.lookups.get()
    }

    #[cfg(test)]
    pub(crate) fn reset_lookup_count(&self) {
        self.lookups.set(0);
    }
}

/// Thumbnailers to run at once. Leaves headroom for the UI, compositor, and
/// picture loader while scrolling through uncached media folders.
fn max_parallel() -> usize {
    std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 4))
}

/// Concurrent on-disk freedesktop thumbnail cache probes (stat + 8 KiB PNG
/// header read only, no subprocesses), kept separate from `max_parallel()`
/// so cached thumbnails never stall behind bubblewrap thumbnailers.
const CACHE_PROBE_LIMIT: usize = 16;

/// Largest explicit custom-icon picture accepted for pre-scaling.
const CUSTOM_ICON_LIMIT: u64 = 64 << 20;

/// Path, modification time and size. The size belongs in the key because a file being
/// written is seen empty first, and a verdict of "no thumbnail" taken from that snapshot
/// would otherwise outlive the write whenever both land in the same second.
type Key = (PathBuf, u64, u64);

type PictureDone = Box<dyn FnOnce(Option<PathBuf>)>;

struct Job {
    key: Key,
    content_type: String,
    /// The row it is for, counted from the top of the folder.
    at: usize,
    /// The round of asking it was last asked in: rows built since the queue was last served
    /// are what is on screen now.
    round: u64,
    /// Explicit custom folder icons bypass the general folder thumbnail size limit
    /// (up to `CUSTOM_ICON_LIMIT`).
    custom_icon: bool,
}

type ReadyBatch = Vec<(PathBuf, u64, PathBuf)>;
type SharedTold = Rc<dyn Fn(ReadyBatch)>;

/// Tells the program a batch of thumbnails found or made for files, each as
/// `(path, modified_seconds, thumbnail_path)`.
pub(crate) type Told = Box<dyn Fn(ReadyBatch)>;

#[derive(Default)]
struct Queue {
    told: Option<SharedTold>,
    /// What is waiting or being made, so that a row built again asks nothing more.
    asked: HashSet<Key>,
    /// What was found or made, or that nothing could be, for each file asked about.
    answers: HashMap<Key, Option<PathBuf>>,
    answered: VecDeque<Key>,
    cache_waiting: Vec<Job>,
    cache_probing: usize,
    cache_served_soon: bool,
    waiting: Vec<Job>,
    running: usize,
    round: u64,
    served_soon: bool,
    ready: Vec<(PathBuf, u64, PathBuf)>,
    flush_scheduled: bool,
    flush_immediate: bool,
    /// Callbacks waiting on explicit picture pre-scale jobs (for custom folder icons).
    picture_done: HashMap<Key, Vec<PictureDone>>,
}

thread_local! {
    static QUEUE: RefCell<Queue> = RefCell::new(Queue::default());
    static LIMIT: Cell<usize> = Cell::new(max_parallel());
}

/// Upper bound on cached MIME subclass verdicts in `ThumbnailerIndex`.
const MAX_MIME_VERDICTS: usize = 512;

static SEQ: AtomicU64 = AtomicU64::new(0);
static THUMBNAILERS: OnceLock<ThumbnailerIndex> = OnceLock::new();

/// Has thumbnails found or made from here on told through `told`.
pub(crate) fn serve(told: Told) {
    QUEUE.with(|q| q.borrow_mut().told = Some(Rc::from(told)));
}

/// Whether the active thread has a thumbnail observer wired on its event loop.
pub(crate) fn has_observer() -> bool {
    QUEUE.with(|q| q.borrow().told.is_some())
}

/// Inspects `path`'s current `(mtime, size)` and any valid cached freedesktop
/// thumbnail PNG already on disk, without spawning a thumbnailer.
pub(crate) fn cached_for_file(path: &Path) -> Option<(u64, u64, Option<PathBuf>)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(path).ok()?;
    let mtime = u64::try_from(meta.mtime()).unwrap_or(0);
    let size = meta.len();
    let uri = uri_of_path(path);
    let cached = match cached_thumbnail(&uri, mtime) {
        Cached::Png(png) => Some(png),
        Cached::Failed | Cached::Missing => None,
    };
    Some((mtime, size, cached))
}

/// Returns any valid cached freedesktop thumbnail PNG already on disk for `entry`
/// without spawning a thumbnailer.
pub(crate) fn cached_png_for_entry(entry: &FileEntry) -> Option<PathBuf> {
    if entry.is_dir
        || entry.is_broken_symlink
        || entry.thumbnail.is_some()
        || !can_thumbnail(&entry.mime_type)
    {
        return None;
    }
    let uri = uri_of_path(&entry.path);
    match cached_thumbnail(&uri, mtime_of(entry)) {
        Cached::Png(png) => Some(png),
        Cached::Failed | Cached::Missing => None,
    }
}

/// Warms the thumbnailer MIME index on a worker thread so main-thread checks
/// never touch the disk.
pub(crate) fn warm_index() {
    let _ = thumbnailer_index();
}

/// Whether `content_type` has a built-in or installed thumbnailer.
pub(crate) fn can_thumbnail(content_type: &str) -> bool {
    is_builtin_thumbnailable(content_type) || thumbnailer_index().supports(content_type)
}

fn is_bundled_video(content_type: &str) -> bool {
    matches!(
        content_type,
        "video/mp4" | "video/quicktime" | "video/x-m4v"
    )
}

fn is_builtin_thumbnailable(content_type: &str) -> bool {
    is_bundled_video(content_type)
        || image::ImageFormat::from_mime_type(content_type).is_some_and(|f| f.reading_enabled())
        || crate::appimage::readable(content_type)
}

fn may_thumbnail_now(content_type: &str) -> bool {
    if is_builtin_thumbnailable(content_type) {
        return true;
    }
    THUMBNAILERS
        .get()
        .is_none_or(|index| index.supports(content_type))
}

fn bump_queued_job(q: &mut Queue, key: &Key, at: usize, round: u64, custom_icon: bool) {
    if let Some(job) = q
        .cache_waiting
        .iter_mut()
        .chain(q.waiting.iter_mut())
        .find(|job| job.key == *key)
    {
        job.round = round;
        job.at = at;
        job.custom_icon |= custom_icon;
    }
}

fn enqueue_cache_probe(q: &mut Queue, job: Job) {
    q.cache_waiting.push(job);
    if !q.cache_served_soon {
        q.cache_served_soon = true;
        meridian_loop::Task::start(async { serve_cache_probes() }).detach();
    }
}

/// Queues sandboxed 256 px thumbnail generation for a custom folder icon image
/// and invokes `done` on the UI thread with the resulting cached PNG (or `None`
/// if it could not be generated).
pub(crate) fn want_picture(
    path: PathBuf,
    mtime: u64,
    size: u64,
    content_type: String,
    done: PictureDone,
) {
    let key = (path, mtime, size);
    let immediate = QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        if let Some(answer) = q.answers.get(&key).cloned() {
            return Some((done, answer));
        }
        q.picture_done.entry(key.clone()).or_default().push(done);
        let round = q.round;
        if !q.asked.insert(key.clone()) {
            bump_queued_job(&mut q, &key, 0, round, true);
            return None;
        }
        enqueue_cache_probe(
            &mut q,
            Job {
                key,
                content_type,
                at: 0,
                round,
                custom_icon: true,
            },
        );
        None
    });
    if let Some((done, answer)) = immediate {
        done(answer);
    }
}

fn queue_ready(q: &mut Queue, item: (PathBuf, u64, PathBuf), immediate: bool) {
    if q.told.is_none() {
        return;
    }
    q.ready.push(item);
    if immediate {
        if !q.flush_immediate {
            q.flush_immediate = true;
            q.flush_scheduled = true;
            meridian_loop::Task::start(async { flush_ready() }).detach();
        }
    } else if !q.flush_scheduled {
        q.flush_scheduled = true;
        meridian_loop::Task::start(async {
            meridian_loop::sleep(BATCH_COALESCE).await;
            flush_ready();
        })
        .detach();
    }
}

fn flush_ready() {
    let pending = QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        q.flush_scheduled = false;
        q.flush_immediate = false;
        if q.ready.is_empty() {
            return None;
        }
        let batch = std::mem::take(&mut q.ready);
        let told = q.told.as_ref().map(Rc::clone)?;
        Some((told, batch))
    });
    if let Some((told, batch)) = pending {
        told(batch);
    }
}

/// Asks for the thumbnail of `entry`, shown in row `at`, as its row is built. What is
/// already in the cache comes as soon as it is found; what has to be made waits for a
/// thumbnailer, the rows built last first and, among them, the one nearest the top.
pub(crate) fn want(entry: &FileEntry, at: usize) {
    if entry.is_dir
        || entry.is_broken_symlink
        || entry.thumbnail.is_some()
        || !may_thumbnail_now(&entry.mime_type)
    {
        return;
    }
    let key = (entry.path.clone(), mtime_of(entry), entry.size);
    QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        if let Some(answer) = q.answers.get(&key).cloned() {
            if let Some(thumb) = answer {
                queue_ready(&mut q, (key.0, key.1, thumb), true);
            }
            return;
        }
        let round = q.round;
        if !q.asked.insert(key.clone()) {
            bump_queued_job(&mut q, &key, at, round, false);
            return;
        }
        enqueue_cache_probe(
            &mut q,
            Job {
                key,
                content_type: entry.mime_type.clone(),
                at,
                round,
                custom_icon: false,
            },
        );
    });
}

fn evict_waiting_overflow(
    jobs: &mut Vec<Job>,
    asked: &mut HashSet<Key>,
    picture_done: &mut HashMap<Key, Vec<PictureDone>>,
) -> Vec<PictureDone> {
    let mut evicted = Vec::new();
    if jobs.len() > WAITING_LIMIT {
        jobs.sort_by_key(|job| std::cmp::Reverse(job.round));
        for gone in jobs.split_off(WAITING_LIMIT) {
            asked.remove(&gone.key);
            if let Some(callbacks) = picture_done.remove(&gone.key) {
                evicted.extend(callbacks);
            }
        }
    }
    evicted
}

fn pop_next_job(jobs: &mut Vec<Job>) -> Option<Job> {
    let next = (jobs.iter().enumerate())
        .max_by_key(|(_, job)| (job.round, std::cmp::Reverse(job.at)))
        .map(|(i, _)| i)?;
    Some(jobs.swap_remove(next))
}

fn record_answer(q: &mut Queue, key: Key, made: Option<PathBuf>) -> Vec<PictureDone> {
    q.asked.remove(&key);
    let callbacks = q.picture_done.remove(&key).unwrap_or_default();
    q.answered.push_back(key.clone());
    q.answers.insert(key, made);
    while q.answered.len() > ANSWERS_KEPT {
        if let Some(gone) = q.answered.pop_front() {
            q.answers.remove(&gone);
        }
    }
    callbacks
}

fn take_cache_probe_batch() -> (Vec<PictureDone>, Vec<Job>) {
    QUEUE.with(|q| {
        let mut guard = q.borrow_mut();
        let q = &mut *guard;
        q.cache_served_soon = false;
        q.round += 1;
        let evicted =
            evict_waiting_overflow(&mut q.cache_waiting, &mut q.asked, &mut q.picture_done);
        let mut started = Vec::new();
        while q.cache_probing < CACHE_PROBE_LIMIT {
            let Some(job) = pop_next_job(&mut q.cache_waiting) else {
                break;
            };
            q.cache_probing += 1;
            started.push(job);
        }
        (evicted, started)
    })
}

fn spawn_cache_probe_job(job: Job) {
    meridian_loop::Task::start(async move {
        let key = job.key.clone();
        let probed = blocking::unblock(move || {
            if !job.custom_icon && !can_thumbnail(&job.content_type) {
                return (job, Cached::Failed);
            }
            let uri = uri_of_path(&job.key.0);
            let cached = cached_thumbnail(&uri, job.key.1);
            (job, cached)
        })
        .await;
        let (job, cached) = probed;
        let (callbacks, made, enqueue_generate) = QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            q.cache_probing -= 1;
            match cached {
                Cached::Png(png) => {
                    queue_ready(&mut q, (key.0.clone(), key.1, png.clone()), true);
                    let callbacks = record_answer(&mut q, key, Some(png.clone()));
                    (callbacks, Some(png), false)
                }
                Cached::Failed => {
                    let callbacks = record_answer(&mut q, key, None);
                    (callbacks, None, false)
                }
                Cached::Missing => {
                    q.waiting.push(job);
                    let trigger = !q.served_soon;
                    if trigger {
                        q.served_soon = true;
                    }
                    (Vec::new(), None, trigger)
                }
            }
        });
        for done in callbacks {
            done(made.clone());
        }
        if enqueue_generate {
            meridian_loop::Task::start(async { serve_waiting() }).detach();
        }
        serve_cache_probes();
    })
    .detach();
}

fn serve_cache_probes() {
    let (evicted, started) = take_cache_probe_batch();
    for done in evicted {
        done(None);
    }
    for job in started {
        spawn_cache_probe_job(job);
    }
}

fn take_waiting_batch() -> (Vec<PictureDone>, Vec<Job>) {
    QUEUE.with(|q| {
        let mut guard = q.borrow_mut();
        let q = &mut *guard;
        q.served_soon = false;
        q.round += 1;
        let evicted = evict_waiting_overflow(&mut q.waiting, &mut q.asked, &mut q.picture_done);
        let mut started = Vec::new();
        while q.running < LIMIT.get() {
            let Some(job) = pop_next_job(&mut q.waiting) else {
                break;
            };
            q.running += 1;
            started.push(job);
        }
        (evicted, started)
    })
}

fn spawn_thumbnail_job(job: Job) {
    meridian_loop::Task::start(async move {
        let key = job.key.clone();
        let made = blocking::unblock(move || generate_thumbnail(&job)).await;
        let callbacks = QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            q.running -= 1;
            if let Some(thumb) = &made {
                queue_ready(&mut q, (key.0.clone(), key.1, thumb.clone()), false);
            }
            record_answer(&mut q, key, made.clone())
        });
        for done in callbacks {
            done(made.clone());
        }
        serve_waiting();
    })
    .detach();
}

fn serve_waiting() {
    let (evicted, started) = take_waiting_batch();
    for done in evicted {
        done(None);
    }
    for job in started {
        spawn_thumbnail_job(job);
    }
}

/// When the file of `entry` was last written, in whole seconds as thumbnails name it.
pub(crate) fn mtime_of(entry: &FileEntry) -> u64 {
    entry
        .modified
        .map_or(0, |m| u64::try_from(m.as_second()).unwrap_or(0))
}

/// Runs on a worker thread after an on-disk cache miss: generates a thumbnail
/// inside bubblewrap for the file of `job`.
fn generate_thumbnail(job: &Job) -> Option<PathBuf> {
    let (path, mtime, size) = (&job.key.0, job.key.1, job.key.2);
    let uri = uri_of_path(path);
    // Only pictures are weighed: a video thumbnailer reads a frame, not the file, so the
    // size of the file says nothing about what it will cost.
    let limit = if job.custom_icon {
        CUSTOM_ICON_LIMIT
    } else {
        crate::prefs::thumbnail_limit()
    };
    if job.content_type.starts_with("image/") && size > limit {
        return None;
    }
    let commands = commands_for(&job.content_type);
    if commands.is_empty() {
        return None;
    }
    let out = cache_path(&uri);
    let made = generate(path, &uri, mtime, &out, &commands);
    // A file written this second or the one before may still be being written, pausing
    // between writes: what was drawn of it, or the note that it could not be, would name
    // the second the finished file most likely keeps, and stand for it from then on. What
    // was drawn is shown, from outside the cache, if the file is as its row was read; the
    // row asks again once the file is read again.
    let settled = still(path, mtime, size);
    if !settled || recent(mtime) {
        if made.is_err() {
            return None;
        }
        let shown = settled.then(|| drawn_aside(&out)).flatten();
        let _ = fs::remove_file(&out);
        return shown;
    }
    match made {
        Ok(()) => Some(out),
        Err(Failure::OfTheFile) => {
            remember_failure(&uri, mtime);
            None
        }
        Err(Failure::OfTheMoment) => None,
    }
}

/// A copy of the thumbnail `png` in a folder of this process's own, for a file too
/// newly written for its thumbnail to be kept in the cache.
fn drawn_aside(png: &Path) -> Option<PathBuf> {
    static ASIDE: OnceLock<Option<PathBuf>> = OnceLock::new();
    let dir = ASIDE
        .get_or_init(|| crate::sandbox::private_dir("spiral-thumbnails"))
        .as_ref()?;
    let copy = dir.join(format!("{}.png", SEQ.fetch_add(1, Ordering::Relaxed)));
    fs::copy(png, &copy).ok()?;
    Some(copy)
}

struct CacheDirs {
    root: PathBuf,
    fail: PathBuf,
    large: PathBuf,
    xx_large: PathBuf,
    x_large: PathBuf,
    normal: PathBuf,
}

fn cache_dirs() -> &'static CacheDirs {
    static DIRS: OnceLock<CacheDirs> = OnceLock::new();
    DIRS.get_or_init(|| {
        let root = meridian_dirs::cache_home().join("thumbnails");
        CacheDirs {
            fail: root.join("fail").join("spiral"),
            large: root.join("large"),
            xx_large: root.join("xx-large"),
            x_large: root.join("x-large"),
            normal: root.join("normal"),
            root,
        }
    })
}

/// Path in `$XDG_CACHE_HOME/thumbnails/large` where a thumbnail for `uri` lives.
pub fn cache_path(uri: &str) -> PathBuf {
    cache_dirs().large.join(cache_name(uri))
}

fn cache_name(uri: &str) -> String {
    use std::fmt::Write;
    let mut name = String::with_capacity(36);
    for byte in Md5::digest(uri.as_bytes()) {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".png");
    name
}

/// What the freedesktop cache holds for a file: a thumbnail made for this version of it,
/// a note that making one failed, or nothing.
enum Cached {
    Png(PathBuf),
    Failed,
    Missing,
}

fn cached_thumbnail(uri: &str, mtime: u64) -> Cached {
    let dirs = cache_dirs();
    let name = cache_name(uri);
    let large = dirs.large.join(&name);
    if stamped_for(&large, mtime) {
        return Cached::Png(large);
    }
    // A file that has already defeated a thumbnailer is not handed to one again on every
    // start. Only Spiral's own notes count: the spec keeps them per program because
    // programs draw with different tools, and a file another program gave up on before a
    // codec was installed is not one this one cannot draw.
    if stamped_for(&dirs.fail.join(&name), mtime) {
        return Cached::Failed;
    }
    for dir in [&dirs.xx_large, &dirs.x_large, &dirs.normal] {
        let png = dir.join(&name);
        if stamped_for(&png, mtime) {
            return Cached::Png(png);
        }
    }
    Cached::Missing
}

/// Whether `mtime` is this second or the one before, as the clock has it now.
fn recent(mtime: u64) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    now <= mtime.saturating_add(1)
}

/// Whether the file at `path` is still as it was when its row was read: written in the
/// same second, and as long.
fn still(path: &Path, mtime: u64, size: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).is_ok_and(|meta| meta.mtime().max(0) as u64 == mtime && meta.len() == size)
}

fn fail_path(name: &str) -> PathBuf {
    cache_dirs().fail.join(name)
}

/// Leave a note that this file cannot be drawn, so the next run does not try again. The
/// note is a one-pixel PNG carrying the name and time of the file, which is what makes it
/// stale when the file is written again.
fn remember_failure(uri: &str, mtime: u64) {
    let png = fail_path(&cache_name(uri));
    let Some(dir) = png.parent() else { return };
    if private_dir(dir).is_err() {
        return;
    }
    let mut blank = Vec::new();
    let encoded = image::RgbaImage::new(1, 1).write_to(
        &mut std::io::Cursor::new(&mut blank),
        image::ImageFormat::Png,
    );
    if encoded.is_ok()
        && let Some(note) = with_text(&blank, uri, mtime)
    {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = png.with_extension(format!("{}-{seq}.fail.png", std::process::id()));
        if write_new(&tmp, &note) {
            if fs::rename(&tmp, &png).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }
}

/// Whether `png` is a thumbnail carrying the `Thumb::MTime` of a file last changed at
/// `mtime`, which is what the spec calls valid. The text chunks sit at the head of the
/// file, so this reads a few kilobytes and decodes nothing.
fn stamped_for(png: &Path, mtime: u64) -> bool {
    thumb_mtime(png) == Some(mtime)
}

fn thumb_mtime(png: &Path) -> Option<u64> {
    let mut head = [0u8; 8192];
    let mut file = fs::File::open(png).ok()?;
    let read = std::io::Read::read(&mut file, &mut head).ok()?;
    let head = &head[..read];
    if !head.starts_with(PNG_SIGNATURE) {
        return None;
    }
    let mut at = 8;
    while at + 8 <= head.len() {
        let len = u32::from_be_bytes(head[at..at + 4].try_into().ok()?) as usize;
        let kind = &head[at + 4..at + 8];
        // Everything a thumbnail says about itself comes before the pixels.
        if kind == b"IDAT" || kind == b"IEND" {
            return None;
        }
        let start = at + 8;
        let end = start.checked_add(len)?;
        if end > head.len() {
            return None;
        }
        if kind == b"tEXt"
            && let Some(stamp) = head[start..end].strip_prefix(b"Thumb::MTime\0")
        {
            return std::str::from_utf8(stamp).ok()?.trim().parse().ok();
        }
        at = end + 4;
    }
    None
}

/// Why a thumbnail was not made.
enum Failure {
    /// The thumbnailer looked at the file and could not draw it. Worth a note, so the
    /// next start does not ask again.
    OfTheFile,
    /// The thumbnailer ran out of time or could not be started. A machine busy with
    /// other decoders, a long film decoded in software, or a helper that is not installed
    /// yet say nothing about the file, and a note would keep it from ever being asked
    /// about again once things are quieter or the helper is there.
    OfTheMoment,
}

/// The command lines that may draw a file of `content_type`, in the order they are
/// tried: the bundled helper first for the pictures it decodes and for `AppImages`, as it
/// needs nothing installed beside it, then every system entry claiming the type. There is
/// no other way: decoding in this process would put an untrusted file in front of a
/// decoder with the whole session behind it.
fn commands_for(content_type: &str) -> Vec<Vec<String>> {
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
fn generate(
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

/// Write the `Thumb::URI` and `Thumb::MTime` a thumbnailer's PNG was made for, straight into
/// the file as PNG text chunks: a read and a write of a few tens of kilobytes, where
/// decoding and encoding it again would be most of the work of making it. A file that is
/// not a PNG they can go into is no thumbnail.
fn stamp(png: &Path, uri: &str, mtime: u64) -> bool {
    fs::read(png)
        .ok()
        .and_then(|bytes| with_text(&bytes, uri, mtime))
        .is_some_and(|stamped| fs::write(png, stamped).is_ok())
}

/// `bytes` with the two text chunks put in after the header, or None if it does not begin
/// like a PNG whose header is where the format says it is.
fn with_text(bytes: &[u8], uri: &str, mtime: u64) -> Option<Vec<u8>> {
    // Signature, then IHDR: length (13), type, thirteen bytes of it, and the checksum.
    const AFTER_HEADER: usize = 8 + 4 + 4 + 13 + 4;
    if bytes.len() < AFTER_HEADER
        || !bytes.starts_with(PNG_SIGNATURE)
        || &bytes[8..16] != b"\x00\x00\x00\x0dIHDR"
    {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() + 128);
    out.extend_from_slice(&bytes[..AFTER_HEADER]);
    for (key, value) in [("Thumb::URI", uri), ("Thumb::MTime", &mtime.to_string())] {
        let mut data = Vec::with_capacity(key.len() + 1 + value.len());
        data.extend_from_slice(key.as_bytes());
        data.push(0);
        data.extend_from_slice(value.as_bytes());
        out.extend_from_slice(&u32::try_from(data.len()).ok()?.to_be_bytes());
        out.extend_from_slice(b"tEXt");
        out.extend_from_slice(&data);
        let mut crc = b"tEXt".to_vec();
        crc.extend_from_slice(&data);
        out.extend_from_slice(&crc32(&crc).to_be_bytes());
    }
    out.extend_from_slice(&bytes[AFTER_HEADER..]);
    Some(out)
}

/// The checksum PNG puts after every chunk.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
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
fn expand(arg: &str, codes: &[(char, &str)]) -> String {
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

/// Makes `dir` and what is missing above it for this user alone, and takes the others'
/// way into the thumbnail folders made before: a thumbnail shows what the file it was
/// made from holds, and the spec has the cache 0700 and its files 0600.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    private_dir_in(&cache_dirs().root, dir)
}

fn private_dir_in(root: &Path, dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let uid = rustix::process::geteuid().as_raw();
    for folder in dir
        .ancestors()
        .take_while(|folder| folder.starts_with(root))
    {
        if let Ok(meta) = fs::symlink_metadata(folder)
            && meta.is_dir()
            && meta.uid() == uid
            && meta.mode() & 0o077 != 0
        {
            fs::set_permissions(folder, fs::Permissions::from_mode(meta.mode() & 0o700))?;
        }
    }
    Ok(())
}

/// Write `bytes` to `path`, which must not exist yet, for this user alone.
fn write_new(path: &Path, bytes: &[u8]) -> bool {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .is_ok()
}

struct Thumbnailer {
    argv: Vec<String>,
    mime_types: Vec<String>,
}

struct ThumbnailerIndex {
    entries: Vec<Thumbnailer>,
    exact_mimes: HashSet<String>,
    unique_mimes: Vec<String>,
    verdicts: std::sync::Mutex<HashMap<String, bool>>,
}

impl ThumbnailerIndex {
    fn from_entries(entries: Vec<Thumbnailer>) -> Self {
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

    fn supports(&self, content_type: &str) -> bool {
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

fn thumbnailer_index() -> &'static ThumbnailerIndex {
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

fn load_thumbnailers(dirs: &[PathBuf]) -> Vec<Thumbnailer> {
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

#[cfg(test)]
pub(crate) fn stamp_for_test(png: &Path, uri: &str, mtime: u64) -> bool {
    stamp(png, uri, mtime)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("spiral-thumbnails-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// What a thumbnail shows is for its user alone, the cache made before included.
    #[test]
    fn the_cache_is_the_user_s_alone() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let home = tempfile::tempdir().unwrap();
        let above = mode(home.path());
        let root = home.path().join("thumbnails");
        let large_dir = root.join("large");
        private_dir_in(&root, &large_dir).unwrap();
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&large_dir), 0o700);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        private_dir_in(&root, &large_dir).unwrap();
        assert_eq!(mode(&root), 0o700, "one made before taken back");
        assert_eq!(
            mode(home.path()),
            above,
            "what is above the cache left alone"
        );
        let png = large_dir.join("a.png");
        assert!(write_new(&png, b"png"));
        assert_eq!(mode(&png), 0o600);
    }

    /// The words written into a PNG have to be the words read back out of it, or every
    /// thumbnail is made again on the next start.
    #[test]
    fn a_stamped_png_says_when_its_file_was_written() {
        let png = scratch("stamp").join("thumb.png");
        image::RgbaImage::from_pixel(4, 4, image::Rgba([0x33, 0x66, 0x99, 0xff]))
            .save(&png)
            .unwrap();

        assert_eq!(thumb_mtime(&png), None, "no words in it yet");
        assert!(stamp(&png, "file:///x/y.png", 1_700_000_000));
        assert_eq!(thumb_mtime(&png), Some(1_700_000_000));
        assert!(stamped_for(&png, 1_700_000_000));
        assert!(!stamped_for(&png, 1_700_000_001), "written again since");
        let still_a_picture = image::open(&png).unwrap();
        assert_eq!((still_a_picture.width(), still_a_picture.height()), (4, 4));
    }

    #[test]
    fn what_is_not_a_png_is_not_stamped() {
        let file = scratch("not-png").join("thumb.png");
        fs::write(
            &file,
            b"GIF89a not a png at all, but long enough to have a header",
        )
        .unwrap();
        assert!(!stamp(&file, "file:///x", 1));
        assert_eq!(thumb_mtime(&file), None);
    }

    /// A name is what the thumbnailer is told, whatever field codes it spells.
    #[test]
    fn field_codes_are_expanded_once() {
        let codes = [
            ('i', "/tmp/in.%o"),
            ('o', "/tmp/out/thumb.png"),
            ('s', "256"),
        ];
        assert_eq!(expand("%i", &codes), "/tmp/in.%o");
        assert_eq!(
            expand("-s %s %i %o", &codes),
            "-s 256 /tmp/in.%o /tmp/out/thumb.png"
        );
        assert_eq!(expand("100%", &codes), "100%");
        assert_eq!(expand("%x%", &codes), "%x%");
    }

    #[test]
    fn thumbnailer_entries_are_read_by_name_with_those_whose_program_is_missing_left_out() {
        let dir = scratch("entries");
        let entry = |name: &str, exec: &str, try_exec: Option<&str>, types: &str| {
            let try_exec = try_exec
                .map(|t| format!("TryExec={t}\n"))
                .unwrap_or_default();
            fs::write(
                dir.join(name),
                format!("[Thumbnailer Entry]\n{try_exec}Exec={exec}\nMimeType={types}\n"),
            )
            .unwrap();
        };
        // Made in an order neither by name nor against it.
        entry("b.thumbnailer", "second -s %s %u %o", None, "video/mp4;");
        entry("c.thumbnailer", "third %i %o", None, "video/mp4;");
        entry(
            "a.thumbnailer",
            "\"first one\" %i %o",
            Some("sh"),
            "video/mp4;video/webm;",
        );
        entry(
            "d.thumbnailer",
            "gone %i %o",
            Some("no-such-program-anywhere"),
            "video/mp4;",
        );
        fs::write(
            dir.join("e.thumbnailer"),
            "[Thumbnailer Entry]\nMimeType=video/mp4;\n",
        )
        .unwrap();

        let found = load_thumbnailers(&[dir]);
        let programs: Vec<&str> = found.iter().map(|t| t.argv[0].as_str()).collect();
        assert_eq!(programs, ["first one", "second", "third"]);
        assert_eq!(found[0].argv, ["first one", "%i", "%o"]);
        assert_eq!(found[0].mime_types, ["video/mp4", "video/webm"]);
    }

    #[test]
    fn a_failure_note_stands_for_the_version_of_the_file_it_was_made_for() {
        let png = scratch("note").join("note.png");
        let mut blank = Vec::new();
        image::RgbaImage::new(1, 1)
            .write_to(
                &mut std::io::Cursor::new(&mut blank),
                image::ImageFormat::Png,
            )
            .unwrap();
        fs::write(&png, with_text(&blank, "file:///x/broken.mp4", 42).unwrap()).unwrap();
        assert!(stamped_for(&png, 42));
        assert!(!stamped_for(&png, 43));
    }

    #[test]
    fn a_file_is_still_as_read_only_while_its_time_and_length_are() {
        let file = scratch("still").join("file");
        fs::write(&file, b"four").unwrap();
        let meta = fs::metadata(&file).unwrap();
        let mtime = std::os::unix::fs::MetadataExt::mtime(&meta) as u64;
        assert!(still(&file, mtime, 4));
        assert!(!still(&file, mtime, 5), "longer since");
        assert!(!still(&file, mtime + 10, 4), "written again since");
        assert!(recent(mtime));
        assert!(!recent(mtime.saturating_sub(10)));
    }

    #[test]
    fn flush_ready_releases_queue_borrow_for_reentrant_observer() {
        let observed = Rc::new(Cell::new(false));
        let flag = Rc::clone(&observed);
        serve(Box::new(move |batch| {
            assert_eq!(batch.len(), 1);
            assert!(has_observer());
            flag.set(true);
        }));
        QUEUE.with(|q| {
            q.borrow_mut().ready.push((
                PathBuf::from("/tmp/a.png"),
                1,
                PathBuf::from("/tmp/t.png"),
            ));
        });
        flush_ready();
        assert!(observed.get());
        QUEUE.with(|q| *q.borrow_mut() = Queue::default());
    }

    #[test]
    fn serve_waiting_eviction_notifies_picture_callbacks_with_none() {
        let received = Rc::new(Cell::new(None::<Option<PathBuf>>));
        let slot = Rc::clone(&received);
        QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            *q = Queue::default();
            q.running = LIMIT.get();
            let old_key = (PathBuf::from("/tmp/evicted.png"), 1, 1024);
            q.asked.insert(old_key.clone());
            q.picture_done.insert(
                old_key.clone(),
                vec![Box::new(move |made| slot.set(Some(made)))],
            );
            q.waiting.push(Job {
                key: old_key,
                content_type: "image/png".into(),
                at: 0,
                round: 0,
                custom_icon: true,
            });
            for i in 0..WAITING_LIMIT {
                let key = (PathBuf::from(format!("/tmp/keep-{i}.png")), 1, 1024);
                q.asked.insert(key.clone());
                q.waiting.push(Job {
                    key,
                    content_type: "image/png".into(),
                    at: i,
                    round: 10,
                    custom_icon: false,
                });
            }
        });
        serve_waiting();
        assert_eq!(received.take(), Some(None));
        QUEUE.with(|q| *q.borrow_mut() = Queue::default());
    }

    #[test]
    fn render_video_thumbnail_fails_on_missing_input() {
        let dir = scratch("missing-video");
        let err = render_video_thumbnail(&dir.join("absent.mp4"), &dir.join("out.png"), 256);
        assert!(err.is_err());
    }

    #[test]
    fn with_text_rejects_png_with_unexpected_ihdr_length() {
        let mut bad = Vec::from(PNG_SIGNATURE);
        bad.extend_from_slice(&99u32.to_be_bytes());
        bad.extend_from_slice(b"IHDR");
        bad.extend_from_slice(&[0u8; 32]);
        assert!(with_text(&bad, "file:///x.png", 10).is_none());
    }

    #[test]
    fn cached_thumbnail_probes_bypass_generation_limit_and_flush_immediately() {
        struct RemoveOnDrop(PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cached_photo.png");
        fs::write(&file, b"img").unwrap();
        let entry = crate::entry::inspect_path(&file, false).unwrap();
        let mtime = mtime_of(&entry);
        let uri = uri_of_path(&file);
        let cached_png = cache_path(&uri);
        private_dir(cached_png.parent().unwrap()).unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([0x22, 0x44, 0x66, 0xff]))
            .save(&cached_png)
            .unwrap();
        assert!(stamp(&cached_png, &uri, mtime));
        let _cleanup = RemoveOnDrop(cached_png.clone());

        let mut looping = meridian_loop::Loop::new().unwrap();
        let received = Rc::new(RefCell::new(Vec::new()));
        let slot = Rc::clone(&received);
        QUEUE.with(|q| {
            let mut q = q.borrow_mut();
            *q = Queue::default();
            q.running = LIMIT.get();
        });
        serve(Box::new(move |batch| {
            slot.borrow_mut().extend(batch);
        }));

        want(&entry, 0);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while received.borrow().is_empty() && std::time::Instant::now() < deadline {
            looping.turn(Some(Duration::from_millis(5))).unwrap();
        }
        assert_eq!(
            received.borrow().as_slice(),
            &[(file, mtime, cached_png)],
            "cached thumbnail must be delivered even while bubblewrap generation slots are saturated"
        );
        QUEUE.with(|q| *q.borrow_mut() = Queue::default());
    }

    #[test]
    fn thumbnailer_index_filters_non_thumbnailable_mimes_and_matches_configured_entries() {
        let index = ThumbnailerIndex::from_entries(vec![Thumbnailer {
            argv: vec!["pdf-thumb".into(), "%i".into(), "%o".into()],
            mime_types: vec!["application/pdf".into(), "application/postscript".into()],
        }]);
        assert!(index.supports("application/pdf"));
        assert!(index.supports("application/postscript"));
        assert!(!index.supports("text/plain"));
        assert!(!index.supports("text/x-rust"));
        assert!(!index.supports("application/json"));
        assert!(!index.supports("inode/directory"));

        assert!(is_builtin_thumbnailable("image/png"));
        assert!(is_builtin_thumbnailable("image/jpeg"));
        assert!(is_builtin_thumbnailable("video/mp4"));
        assert!(!is_builtin_thumbnailable("text/plain"));
        assert!(!is_builtin_thumbnailable("application/toml"));
    }

    #[test]
    fn want_skips_non_thumbnailable_files_without_queueing_probes() {
        warm_index();
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join("notes.txt");
        fs::write(&note, b"plain text").unwrap();
        let entry = crate::entry::inspect_path(&note, false).unwrap();
        assert!(!can_thumbnail(&entry.mime_type));

        QUEUE.with(|q| *q.borrow_mut() = Queue::default());
        want(&entry, 0);
        QUEUE.with(|q| {
            let q = q.borrow();
            assert!(
                q.asked.is_empty(),
                "non-thumbnailable file must not enter asked set"
            );
            assert!(
                q.cache_waiting.is_empty(),
                "non-thumbnailable file must not enqueue cache probe"
            );
        });
    }

    #[test]
    fn thumbnail_store_validates_mtime_and_preserves_directory_custom_icons() {
        let store = ThumbnailStore::default();
        let file_path = PathBuf::from("/tmp/photo.png");
        let thumb_path = PathBuf::from("/tmp/cache/photo.png");
        let ts = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        let mut file = FileEntry {
            path: file_path.clone(),
            modified: Some(ts),
            ..FileEntry::default()
        };
        store.insert_batch(&[(file_path.clone(), 1_700_000_000, thumb_path.clone())]);
        assert_eq!(store.thumbnail_for(&file), Some(thumb_path.clone()));

        // Stale mtime must not match.
        file.modified = Some(jiff::Timestamp::from_second(1_700_000_001).unwrap());
        assert_eq!(store.thumbnail_for(&file), None);

        // attach_to fills entry.thumbnail when mtime matches.
        file.modified = Some(ts);
        store.attach_to(&mut file);
        assert_eq!(file.thumbnail, Some(thumb_path));

        // Directory entries always keep their own custom icon and ignore file overlay entries.
        let custom = PathBuf::from("/tmp/custom.png");
        let dir = FileEntry {
            path: file_path,
            is_dir: true,
            modified: Some(ts),
            thumbnail: Some(custom.clone()),
            ..FileEntry::default()
        };
        assert_eq!(store.thumbnail_for(&dir), Some(custom));
    }
}
