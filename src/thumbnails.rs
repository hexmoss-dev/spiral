//! Freedesktop thumbnails: reused from `~/.cache/thumbnails` while they carry the time
//! their file was last written, otherwise made by the bundled helper (pictures it decodes,
//! `AppImages`) or the system's `.thumbnailer` entries, a few at a time and the rows shown
//! last first. Every thumbnailer runs inside bubblewrap, which is required: a decoder
//! is fed files from anywhere and there is no unconfined path for it to take.

mod cache;
mod render;
mod runner;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use meridian_desktop::exec::uri_of_path;

use crate::entry::FileEntry;
use cache::{Cached, cached_thumbnail, recent, remember_failure, still};
#[cfg(test)]
use cache::{
    PNG_SIGNATURE, private_dir, private_dir_in, stamp, stamped_for, thumb_mtime, with_text,
    write_new,
};
use runner::{
    Failure, commands_for, generate, is_builtin_thumbnailable, may_thumbnail_now, thumbnailer_index,
};
#[cfg(test)]
use runner::{Thumbnailer, ThumbnailerIndex, expand, load_thumbnailers};

pub use cache::cache_path;
pub(crate) use render::read_exif_orientation;
pub use render::{
    ThumbnailError, decode_image_to_png, render_image_thumbnail, render_video_thumbnail,
};
pub(crate) use runner::TIMEOUT;
pub use runner::bundled_helper;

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

/// Concurrent on-disk freedesktop thumbnail cache probes (stat + 8 KiB PNG
/// header read only, no subprocesses), kept separate from `max_parallel()`
/// so cached thumbnails never stall behind bubblewrap thumbnailers.
const CACHE_PROBE_LIMIT: usize = 16;

/// Largest explicit custom-icon picture accepted for pre-scaling.
const CUSTOM_ICON_LIMIT: u64 = 64 << 20;

static SEQ: AtomicU64 = AtomicU64::new(0);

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

#[cfg(test)]
pub(crate) fn stamp_for_test(png: &Path, uri: &str, mtime: u64) -> bool {
    stamp(png, uri, mtime)
}

#[cfg(test)]
mod tests;
