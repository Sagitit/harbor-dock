//! Snapshots of windows, so a minimized window still has a picture in the previews.
//!
//! Windows has no live image of a minimized window, so we keep a small copy of each window's
//! last look: taken shortly after it comes to the front, and again just as it is minimized.
//! Foreground captures keep the in-memory image fresh. Disk holds one recovery image per
//! window, refreshed when it is minimized.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::*;

// Older recovery files and the temporary animation backdrop may still be this large.
const LEGACY_EDGE: u32 = 3840;
const CACHE_VERSION: [u8; 4] = *b"HDS2";
const ANIMATION_EDGE: u32 = 1920;
const PREVIEW_EDGE: u32 = 960;
const CACHE_PIXEL_BUDGET: usize = 24 * 1024 * 1024;
const WRITER_PIXEL_BUDGET: usize = 24 * 1024 * 1024;

pub struct Snap {
    /// Premultiplied BGRA (fully opaque).
    pub pixels: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// When it was taken.
    pub taken: std::time::Instant,
    /// How far the window's visible edges sit inside its window rectangle (left, top, right,
    /// bottom; screen pixels): Windows counts invisible resize borders as part of the window.
    pub inset: (i32, i32, i32, i32),
    /// A dark-mode window: Windows gives it a darker drop shadow.
    pub dark: bool,
    /// Its outermost pixels are a copy of the ones just inside: Windows' thin border line along
    /// the window's edge isn't in the picture (see `grab`).
    pub no_border: bool,
}

/// Does the window ask Windows for a dark title bar and frame (dark mode)?
fn is_dark(hwnd: HWND) -> bool {
    let mut on = BOOL(0);
    unsafe { DwmGetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &mut on as *mut _ as *mut _, std::mem::size_of::<BOOL>() as u32) }.is_ok() && on.as_bool()
}

struct Cached {
    pid: u32,
    frame: Arc<Snap>,
    /// The capture as taken: neither shrunk to a thumbnail since nor read back from disk. Only
    /// such a picture may replace the sharp recovery image on disk.
    full: bool,
}

#[derive(Default)]
struct FrameCache {
    frames: HashMap<isize, Cached>,
}

impl FrameCache {
    fn get(&self, key: isize, pid: u32) -> Option<Arc<Snap>> {
        self.frames.get(&key).filter(|c| c.pid == pid).map(|c| c.frame.clone())
    }

    /// The picture, and whether it is still the full capture (see `Cached::full`).
    fn get_full(&self, key: isize, pid: u32) -> Option<(Arc<Snap>, bool)> {
        self.frames.get(&key).filter(|c| c.pid == pid).map(|c| (c.frame.clone(), c.full))
    }

    /// A thumbnail for the preview of a minimized window. A full-size capture still in memory (the
    /// writer was too busy to save it on minimize, see `minimized`) stays as it is for the
    /// restore: the preview gets a shrunk copy instead.
    fn preview(&mut self, key: isize, pid: u32) -> Option<Arc<Snap>> {
        let c = self.frames.get(&key).filter(|c| c.pid == pid)?;
        if c.full && edge(&c.frame) > PREVIEW_EDGE {
            return resized(&c.frame, PREVIEW_EDGE).map(Arc::new);
        }
        self.demote(key, pid)
    }

    fn demote(&mut self, key: isize, pid: u32) -> Option<Arc<Snap>> {
        let c = self.frames.get_mut(&key).filter(|c| c.pid == pid)?;
        c.shrink();
        Some(c.frame.clone())
    }

    fn pixel_bytes(&self) -> usize {
        self.frames.values().map(|c| c.frame.pixels.len()).sum()
    }

    /// `capture`: a picture just taken (kept at animation size); otherwise one read back from
    /// disk (kept at preview size).
    fn insert(&mut self, key: isize, pid: u32, frame: Arc<Snap>, capture: bool) -> Arc<Snap> {
        let limit = if capture { ANIMATION_EDGE } else { PREVIEW_EDGE };
        let frame = resized(&frame, limit).map(Arc::new).unwrap_or(frame);
        if edge(&frame) > PREVIEW_EDGE {
            for (&previous, current) in &mut self.frames {
                if previous != key {
                    current.shrink();
                }
            }
        }
        self.frames.insert(key, Cached { pid, frame: frame.clone(), full: capture });
        let mut bytes = self.pixel_bytes();
        if bytes > CACHE_PIXEL_BUDGET {
            let mut older: Vec<_> = self.frames.iter()
                .filter(|(other, _)| **other != key)
                .map(|(&other, c)| (c.frame.taken, other))
                .collect();
            older.sort_unstable();
            for (_, other) in older {
                if bytes <= CACHE_PIXEL_BUDGET {
                    break;
                }
                if let Some(old) = self.frames.remove(&other) {
                    bytes -= old.frame.pixels.len();
                }
            }
        }
        frame
    }
}

impl Cached {
    /// Down to a thumbnail (a small window's picture already is one, and stays full).
    fn shrink(&mut self) {
        if let Some(thumb) = resized(&self.frame, PREVIEW_EDGE) {
            self.frame = Arc::new(thumb);
            self.full = false;
        }
    }
}

thread_local! {
    static SNAPS: RefCell<FrameCache> = RefCell::new(FrameCache::default());
}

pub fn get(hwnd: HWND) -> Option<Arc<Snap>> {
    let pid = owner_pid(hwnd);
    if let Some(s) = cached(hwnd, pid) {
        return Some(s);
    }
    load_preview(hwnd, pid)
}

pub fn get_preview(hwnd: HWND) -> Option<Arc<Snap>> {
    let pid = owner_pid(hwnd);
    let thumb = SNAPS.with(|s| s.borrow_mut().preview(hwnd.0 as isize, pid));
    thumb.or_else(|| load_preview(hwnd, pid))
}

pub fn preview_dimensions(hwnd: HWND) -> Option<(u32, u32)> {
    let pid = owner_pid(hwnd);
    let (w, h) = cached(hwnd, pid).map(|s| (s.w, s.h)).or_else(|| open_recovery(hwnd, pid).map(|(_, dimensions)| dimensions))?;
    Some(fit_dimensions(w, h, PREVIEW_EDGE))
}

fn load_preview(hwnd: HWND, pid: u32) -> Option<Arc<Snap>> {
    let snap = Arc::new(load_recovery(hwnd, pid, PREVIEW_EDGE, 0)?);
    Some(SNAPS.with(|s| s.borrow_mut().insert(hwnd.0 as isize, pid, snap, false)))
}

/// An explicit restore can borrow a sharper recovery image for the animation. It does not
/// promote the minimized window back into the resident cache.
pub fn get_for_restore(hwnd: HWND) -> Option<Arc<Snap>> {
    let pid = owner_pid(hwnd);
    let current = cached(hwnd, pid);
    if current.as_ref().is_some_and(|frame| edge(frame) > PREVIEW_EDGE) {
        return current;
    }
    let min_edge = current.as_ref().map_or(0, |frame| edge(frame));
    load_recovery(hwnd, pid, ANIMATION_EDGE, min_edge).map(Arc::new).or(current)
}

fn cached(hwnd: HWND, pid: u32) -> Option<Arc<Snap>> {
    SNAPS.with(|s| s.borrow().get(hwnd.0 as isize, pid))
}

thread_local! {
    /// When a window was last seen unchanged since its picture was taken (see [`vouch`]).
    static VOUCHED: RefCell<HashMap<isize, Instant>> = RefCell::new(HashMap::new());
}

/// How old the picture in memory of `hwnd` really is (not counting [`vouch`]).
pub fn age(hwnd: HWND) -> Option<Duration> {
    cached(hwnd, owner_pid(hwnd)).map(|s| s.taken.elapsed())
}

/// Nobody has used the mouse or keyboard since `hwnd`'s picture was taken, and it is still in
/// front: its picture still shows it, so count it as fresh without taking it again.
pub fn vouch(hwnd: HWND) {
    if cached(hwnd, owner_pid(hwnd)).is_some() {
        VOUCHED.with(|v| v.borrow_mut().insert(hwnd.0 as isize, Instant::now()));
    }
}

/// How long ago `snap` (a picture of `hwnd`) was known to match the window.
pub fn freshness(hwnd: HWND, snap: &Snap) -> Duration {
    let age = snap.taken.elapsed();
    VOUCHED.with(|v| v.borrow().get(&(hwnd.0 as isize)).filter(|t| **t >= snap.taken).map_or(age, |t| t.elapsed().min(age)))
}

/// Drop snapshots of windows that no longer exist.
pub fn keep_only(alive: &[HWND]) {
    SNAPS.with(|s| s.borrow_mut().frames.retain(|k, _| alive.iter().any(|h| h.0 as isize == *k)));
    VOUCHED.with(|v| v.borrow_mut().retain(|k, _| alive.iter().any(|h| h.0 as isize == *k)));
    // Every dock asks on each refresh; the folder is looked through at most every 10 seconds,
    // away from the UI.
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let due = LAST.lock().is_ok_and(|mut last| {
        let due = last.is_none_or(|t| t.elapsed() >= Duration::from_secs(10));
        if due {
            *last = Some(Instant::now());
        }
        due
    });
    if due {
        let _ = std::thread::Builder::new().name("Harbor snapshot tidy".into()).spawn(|| prune_disk(&folder()));
    }
}

/// The most the recovery images may take on disk, and how long one is kept.
const DISK_BUDGET: u64 = 64 * 1024 * 1024;
const DISK_MAX_AGE: Duration = Duration::from_secs(3 * 24 * 3600);

/// A link or junction (never followed: deleting through one could hit someone else's files).
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_type().is_symlink() || meta.file_attributes() & 0x400 != 0
}

fn prune_disk(folder: &Path) {
    if std::fs::symlink_metadata(folder).map_or(true, |m| is_link(&m) || !m.is_dir()) {
        return;
    }
    let Ok(dir) = std::fs::read_dir(folder) else { return };
    let mut kept: Vec<(std::time::SystemTime, u64, std::path::PathBuf)> = Vec::new();
    for f in dir.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        let Ok(meta) = f.metadata() else { continue };
        if is_link(&meta) || !meta.is_file() {
            continue;
        }
        // Staging files belong to this run's writer while it works. Any other one was left
        // by an earlier run (`{key}.tmp` by older versions, `{key}.{pid}.tmp` by one that
        // quit mid-write).
        if let Some(stem) = name.strip_suffix(".tmp") {
            if stem.rsplit_once('.').map(|(_, pid)| pid) != Some(&*std::process::id().to_string()) {
                let _ = std::fs::remove_file(f.path());
            }
            continue;
        }
        let Some(key) = name.strip_suffix(".bin").and_then(|k| isize::from_str_radix(k, 16).ok()) else { continue };
        let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let old = modified.elapsed().is_ok_and(|age| age > DISK_MAX_AGE);
        if old || !unsafe { IsWindow(HWND(key as *mut _)) }.as_bool() {
            let _ = std::fs::remove_file(f.path());
            continue;
        }
        kept.push((modified, meta.len(), f.path()));
    }
    // Over the budget: the oldest go first.
    let mut total: u64 = kept.iter().map(|k| k.1).sum();
    kept.sort_unstable();
    for (_, len, path) in kept {
        if total <= DISK_BUDGET {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= len;
        }
    }
}

fn folder() -> std::path::PathBuf {
    std::env::temp_dir().join("HarborDock").join("snaps")
}

fn owner_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

struct SaveJob {
    key: isize,
    pid: u32,
    snap: Arc<Snap>,
    full: bool,
}

/// Pixel bytes and jobs held by the writer: queued or being written.
static WRITER_PIXELS: AtomicUsize = AtomicUsize::new(0);
static WRITER_JOBS: AtomicUsize = AtomicUsize::new(0);
const WRITER_QUEUE: usize = 8;
/// Preview seeds may fill only this many places in the queue: the rest stay free for the sharp
/// images saved on minimize.
const SEED_JOBS: usize = 6;
/// How far the sharp images may take the writer past its pixel budget (two full-size frames).
const FULL_EXTRA_PIXELS: usize = 32 * 1024 * 1024;

impl Drop for SaveJob {
    fn drop(&mut self) {
        WRITER_PIXELS.fetch_sub(self.snap.pixels.len(), Ordering::AcqRel);
        WRITER_JOBS.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Whether a save may join the writer's queue, given what it already holds.
fn writer_admits(full: bool, jobs_before: usize, pixels_before: usize, bytes: usize) -> bool {
    let pixels = pixels_before.saturating_add(bytes);
    if full {
        pixels <= WRITER_PIXEL_BUDGET + FULL_EXTRA_PIXELS
    } else {
        jobs_before < SEED_JOBS && pixels <= WRITER_PIXEL_BUDGET
    }
}

// A single writer owns each staging filename. A slow disk can skip preview updates
// without blocking the dock or accumulating an unbounded queue of full-size images.
static WRITER: LazyLock<Option<mpsc::SyncSender<SaveJob>>> = LazyLock::new(|| {
    let (send, recv) = mpsc::sync_channel(WRITER_QUEUE);
    std::thread::Builder::new().name("Harbor snapshot cache".into()).spawn(move || {
        while let Ok(job) = recv.recv() {
            let _ = write_snapshot(job);
        }
    }).ok()?;
    Some(send)
});

/// `full`: the sharp image saved on minimize. Preview seeds are dropped when the writer is busy;
/// a sharp image still finds a free place in the queue (see `SEED_JOBS`) and some room past
/// the pixel budget. True when it was queued.
fn save(hwnd: HWND, pid: u32, snap: Arc<Snap>, full: bool) -> bool {
    let Some(writer) = &*WRITER else { return false };
    let bytes = snap.pixels.len();
    let jobs_before = WRITER_JOBS.fetch_add(1, Ordering::AcqRel);
    let pixels_before = WRITER_PIXELS.fetch_add(bytes, Ordering::AcqRel);
    // From here the job gives both counts back when it's dropped: refused, or written.
    let job = SaveJob { key: hwnd.0 as isize, pid, snap, full };
    writer_admits(full, jobs_before, pixels_before, bytes) && writer.try_send(job).is_ok()
}

fn write_snapshot(job: SaveJob) -> std::io::Result<()> {
    let SaveJob { key, pid, snap, full } = &job;
    if owner_pid(HWND(*key as *mut _)) != *pid {
        return Ok(());
    }
    store_checkpoint(&folder(), *key, *pid, snap, *full).map(|_| ())
}

/// Returns true when a recovery image was written.
fn store_checkpoint(dir: &Path, key: isize, pid: u32, snap: &Snap, full: bool) -> std::io::Result<bool> {
    let dest = dir.join(format!("{key:x}.bin"));
    if let Ok(mut file) = std::fs::File::open(&dest) {
        if let Some(size) = read_cache_header(&mut file, pid) {
            // Foreground refreshes already have a recovery image. A full-size minimize only
            // needs to replace it if the pixels or dimensions changed.
            if !full || (size == (snap.w, snap.h) && same_pixels(&mut file, &snap.pixels)) {
                return Ok(false);
            }
        }
    }

    // Seed a new cache at preview size. A minimize saves the sharp image used to restore it.
    let smaller = if full { None } else { resized(snap, PREVIEW_EDGE) };
    let frame = smaller.as_ref().unwrap_or(snap);
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{key:x}.{}.tmp", std::process::id()));
    // This run's writer is the only one using this name, so anything already there was left by a
    // crashed run that had the same process id: remove it (a link itself, never what it points
    // to) and start a new file.
    let create = || std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp);
    let mut file = match create() {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::remove_file(&tmp)?;
            create()?
        }
        other => other?,
    };
    let written = (|| {
        file.write_all(&CACHE_VERSION)?;
        for v in [pid, frame.w, frame.h] {
            file.write_all(&v.to_le_bytes())?;
        }
        file.write_all(&frame.pixels)
    })();
    drop(file);
    let result = written.and_then(|()| std::fs::rename(&tmp, dest));
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result.map(|()| true)
}

fn same_pixels(file: &mut std::fs::File, pixels: &[u8]) -> bool {
    let mut buffer = [0; 16 * 1024];
    pixels.chunks(buffer.len()).all(|chunk| {
        let saved = &mut buffer[..chunk.len()];
        file.read_exact(saved).is_ok() && saved == chunk
    })
}

fn cache_pixel_bytes(w: u32, h: u32) -> Option<usize> {
    if !(1..=LEGACY_EDGE).contains(&w) || !(1..=LEGACY_EDGE).contains(&h) {
        return None;
    }
    Some(w as usize * h as usize * 4)
}

fn read_cache_header(file: &mut std::fs::File, expected_owner: u32) -> Option<(u32, u32)> {
    let mut header = [0u8; 16];
    file.read_exact(&mut header).ok()?;
    // Older caches may contain a desktop-region fallback. Use only window-only captures.
    if header[..4] != CACHE_VERSION {
        return None;
    }
    let word = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
    let (pid, w, h) = (word(4), word(8), word(12));
    let len = cache_pixel_bytes(w, h)?;
    // The same window (a handle is reused once its window is gone).
    if pid == 0 || pid != expected_owner || file.metadata().ok()?.len() != (header.len() + len) as u64 {
        return None;
    }
    Some((w, h))
}

fn load_recovery(hwnd: HWND, expected_owner: u32, limit: u32, min_edge: u32) -> Option<Snap> {
    let (mut file, (w, h)) = open_recovery(hwnd, expected_owner)?;
    if w.max(h).min(limit) <= min_edge {
        return None;
    }
    let (pixels, w, h) = read_frame_pixels(&mut file, w, h, limit).ok()?;
    let old = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(3600)).unwrap_or_else(std::time::Instant::now);
    Some(Snap { pixels, w, h, taken: old, inset: guess_inset(hwnd), dark: is_dark(hwnd), no_border: true })
}

fn open_recovery(hwnd: HWND, expected_owner: u32) -> Option<(std::fs::File, (u32, u32))> {
    let mut file = std::fs::File::open(folder().join(format!("{:x}.bin", hwnd.0 as isize))).ok()?;
    let dimensions = read_cache_header(&mut file, expected_owner)?;
    Some((file, dimensions))
}

/// Downsample older recovery files while reading, with one source row as scratch space.
fn read_frame_pixels(file: &mut (impl Read + Seek), w: u32, h: u32, limit: u32) -> std::io::Result<(Vec<u8>, u32, u32)> {
    let (tw, th) = fit_dimensions(w, h, limit);
    let target_stride = tw as usize * 4;
    let mut pixels = vec![0u8; target_stride * th as usize];
    if (tw, th) == (w, h) {
        file.read_exact(&mut pixels)?;
        return Ok((pixels, tw, th));
    }
    let mut row = vec![0u8; w as usize * 4];
    let mut next = 0;
    for (y, target) in pixels.chunks_exact_mut(target_stride).enumerate() {
        let source = y * h as usize / th as usize;
        if source != next {
            file.seek_relative(((source - next) * row.len()) as i64)?;
        }
        file.read_exact(&mut row)?;
        next = source + 1;
        sample_row(&row, target);
    }
    Ok((pixels, tw, th))
}

/// `hwnd` is being minimized: keep its picture sharp on disk too, so it still comes back sharp
/// after the dock restarts. A thumbnail never replaces a sharper image already saved; it only
/// seeds one when there's none.
pub fn minimized(hwnd: HWND) {
    let pid = owner_pid(hwnd);
    if let Some((s, full)) = SNAPS.with(|c| c.borrow().get_full(hwnd.0 as isize, pid)) {
        let queued = save(hwnd, pid, s, full);
        // A sharp image the busy writer couldn't take stays sharp in memory for the restore
        // (until the next capture shrinks it, as for any other window).
        if queued || !full {
            SNAPS.with(|s| s.borrow_mut().demote(hwnd.0 as isize, pid));
        }
    }
}

/// What's on the screen in `area`, as it is now (top-down BGRA, opaque).
/// Used only for a temporary compositor backdrop.
pub fn screen(area: RECT) -> Option<Snap> {
    unsafe { grab(GetDesktopWindow(), Some(area)) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Preview,
    Foreground,
    PreMinimize,
}

#[derive(Default)]
struct CaptureQueue {
    /// Windows being captured: why, and since when.
    in_flight: HashMap<isize, (Purpose, Instant)>,
    /// Finished captures: window, owner, picture (if it worked), and when it started.
    ready: VecDeque<(isize, u32, Option<Snap>, Instant)>,
}

static CAPTURES: LazyLock<Mutex<CaptureQueue>> = LazyLock::new(|| Mutex::new(CaptureQueue::default()));
const CAPTURE_LIMIT: usize = 2;
/// A capture still running after this is stuck on a window that stopped responding. It keeps
/// its window from getting a second worker, but no longer takes up one of the shared slots...
const CAPTURE_STALL: Duration = Duration::from_secs(2);
/// ...up to this many workers in all, stuck ones included: each holds a thread and the window's
/// bitmap until its window answers.
const CAPTURE_THREADS: usize = 4;

impl CaptureQueue {
    fn begin(&mut self, window: isize, purpose: Purpose) -> bool {
        if let Some((current, _)) = self.in_flight.get_mut(&window) {
            if purpose == Purpose::PreMinimize || *current == Purpose::Preview {
                *current = purpose;
            }
            return false;
        }
        let running = self.in_flight.values().filter(|(_, since)| since.elapsed() < CAPTURE_STALL).count();
        if running >= CAPTURE_LIMIT || self.in_flight.len() >= CAPTURE_THREADS {
            return false;
        }
        self.in_flight.insert(window, (purpose, Instant::now()));
        true
    }
}

/// PrintWindow can wait for the target's UI thread. Keep at most one worker per target
/// and bound the total so a stalled window can't block Harbor Dock's own UI or spawn workers indefinitely.
pub fn capture_soon(hwnd: HWND, notify: HWND, msg: u32, purpose: Purpose) {
    let pid = owner_pid(hwnd);
    // A window that has stopped responding would only tie up a worker.
    if pid == 0 || unsafe { IsIconic(hwnd).as_bool() || IsHungAppWindow(hwnd).as_bool() } {
        return;
    }
    let (h, n) = (hwnd.0 as isize, notify.0 as isize);
    if !CAPTURES.lock().unwrap().begin(h, purpose) {
        return;
    }
    let worker = std::thread::Builder::new().name("Harbor window capture".into()).spawn(move || {
        let hwnd = HWND(h as *mut _);
        let started = std::time::Instant::now();
        let mut snap = (owner_pid(hwnd) == pid).then(|| unsafe { grab(hwnd, None) }).flatten();
        if let Some(s) = &mut snap {
            s.taken = started;
        }
        let mut pending = CAPTURES.lock().unwrap();
        if unsafe { PostMessageW(HWND(n as *mut _), msg, WPARAM(0), LPARAM(0)) }.is_ok() {
            // The message handler takes the same lock before reading the completion.
            pending.ready.push_back((h, pid, snap, started));
        } else {
            pending.in_flight.remove(&h);
        }
    });
    if worker.is_err() {
        CAPTURES.lock().unwrap().in_flight.remove(&h);
    }
}

/// Keeps a finished window-only capture on the main thread.
pub fn take_ready() -> Option<(HWND, Purpose, bool)> {
    let (h, pid, snap, purpose) = {
        let mut pending = CAPTURES.lock().ok()?;
        let (h, pid, snap, _) = pending.ready.pop_front()?;
        let (purpose, _) = pending.in_flight.remove(&h)?;
        (h, pid, snap, purpose)
    };
    let hwnd = HWND(h as *mut _);
    Some((hwnd, purpose, keep_ready(hwnd, pid, snap, true)))
}

/// `seed`: also queue it as the window's preview-size recovery image if it has none yet.
fn keep_ready(hwnd: HWND, pid: u32, snap: Option<Snap>, seed: bool) -> bool {
    let Some(frame) = snap.filter(|_| owner_pid(hwnd) == pid && !unsafe { IsIconic(hwnd) }.as_bool()) else { return false };
    let frame = Arc::new(frame);
    if seed {
        save(hwnd, pid, frame.clone(), false);
    }
    keep(hwnd, pid, frame);
    true
}

/// The dock is about to minimize `hwnd` (its icon was clicked): take its picture first, waiting
/// at most `wait` for it, since a minimized window can't be captured. A window too slow to answer
/// keeps the picture it had. Main thread. True when a picture taken after the click was kept.
///
/// No preview seed is queued: the minimize right after saves this picture at full size.
pub fn capture_before_minimize(hwnd: HWND, notify: HWND, msg: u32, wait: Duration) -> bool {
    let now = Instant::now();
    // Asked for already when the mouse went down on its icon (see `capture_on_press`)?
    let asked = PRESSED.take().filter(|(h, t)| *h == hwnd.0 as isize && now.duration_since(*t) < Duration::from_secs(2)).map_or(now, |(_, t)| t);
    // That picture is already in.
    if cached(hwnd, owner_pid(hwnd)).is_some_and(|s| s.taken >= asked) {
        return true;
    }
    capture_soon(hwnd, notify, msg, Purpose::Preview);
    let h = hwnd.0 as isize;
    let until = now + wait;
    loop {
        {
            let Ok(mut pending) = CAPTURES.lock() else { return false };
            if let Some(i) = pending.ready.iter().position(|(k, ..)| *k == h) {
                let (_, pid, snap, started) = pending.ready.remove(i).unwrap();
                pending.in_flight.remove(&h);
                drop(pending);
                // A capture already running for it when the icon was clicked started before it:
                // keep it if it worked (it's newer than what's cached), then take another one.
                let current = started >= asked;
                let kept = keep_ready(hwnd, pid, snap, false);
                if current || Instant::now() >= until {
                    return kept && current;
                }
                capture_soon(hwnd, notify, msg, Purpose::Preview);
                continue;
            }
            // Nothing running for it (no free worker, or it has stopped responding).
            if !pending.in_flight.contains_key(&h) {
                return false;
            }
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

thread_local! {
    /// The window whose icon the mouse went down on, and when (see `capture_on_press`).
    static PRESSED: std::cell::Cell<Option<(isize, Instant)>> = const { std::cell::Cell::new(None) };
}

/// The mouse went down on the icon of `hwnd`, the window in front: a release will minimize it,
/// so start its picture now. Main thread.
pub fn capture_on_press(hwnd: HWND, notify: HWND, msg: u32) {
    PRESSED.set(Some((hwnd.0 as isize, Instant::now())));
    capture_soon(hwnd, notify, msg, Purpose::Preview);
}

fn keep(hwnd: HWND, pid: u32, snap: Arc<Snap>) {
    SNAPS.with(|s| s.borrow_mut().insert(hwnd.0 as isize, pid, snap, true));
}

unsafe fn grab(hwnd: HWND, area: Option<RECT>) -> Option<Snap> {
    unsafe {
        let from_screen = area.is_some();
        if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let mut wr = RECT::default();
        // The visible part (without the invisible resize borders around it).
        let mut fr = RECT::default();
        if let Some(a) = area {
            wr = a;
            fr = a;
        } else {
            GetWindowRect(hwnd, &mut wr).ok()?;
            if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut fr as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
                fr = wr;
            }
        }
        let (ww, wh) = (wr.right - wr.left, wr.bottom - wr.top);
        let (cw, ch) = (fr.right - fr.left, fr.bottom - fr.top);
        // Minimized windows sit far off-screen with a tiny size: nothing worth keeping.
        if cw < 80 || ch < 60 || ww <= 0 || wh <= 0 || wr.left <= -30000 {
            return None;
        }
        let (cx, cy) = ((fr.left - wr.left).max(0), (fr.top - wr.top).max(0));
        let inset = (cx, cy, (wr.right - fr.right).max(0), (wr.bottom - fr.bottom).max(0));
        let limit = if from_screen { LEGACY_EDGE } else { ANIMATION_EDGE };
        let (tw, th) = fit_dimensions(cw as u32, ch as u32, limit);
        let (tw, th) = (tw as i32, th as i32);

        let screen = GetDC(HWND::default());
        let full_dc = CreateCompatibleDC(screen);
        let full = CreateCompatibleBitmap(screen, ww, wh);
        let old_full = SelectObject(full_dc, full);
        let ok = if from_screen {
            BitBlt(full_dc, 0, 0, ww, wh, screen, wr.left, wr.top, SRCCOPY).is_ok()
        } else {
            // PW_RENDERFULLCONTENT (2): also captures GPU-drawn content (browsers, modern apps).
            PrintWindow(hwnd, full_dc, PRINT_WINDOW_FLAGS(2)).as_bool()
        };

        let small_dc = CreateCompatibleDC(screen);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: tw,
                biHeight: -th, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let small = ok.then(|| CreateDIBSection(small_dc, &bi, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0).ok()).flatten();
        let mut result = None;
        if let Some(small) = small {
            let old_small = SelectObject(small_dc, small);
            SetStretchBltMode(small_dc, HALFTONE);
            let _ = SetBrushOrgEx(small_dc, 0, 0, None);
            // An app that leaves display scaling to Windows draws its picture at its unscaled
            // size: only the top-left part of the bitmap is filled.
            let s = if from_screen { 1.0 } else { picture_scale(hwnd) };
            let at = |v: i32| (v as f32 * s).round() as i32;
            let _ = StretchBlt(small_dc, 0, 0, tw, th, full_dc, at(cx), at(cy), at(cw), at(ch), SRCCOPY);
            let _ = GdiFlush();
            if !bits.is_null() {
                let len = (tw * th * 4) as usize;
                let mut pixels = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
                // GDI leaves alpha at 0; make it opaque. Also reject blank (nearly all black) pictures
                // from the window itself: an app that hands back a black picture often still has its
                // title bar drawn.
                let mut lit = 0usize;
                for p in pixels.chunks_exact_mut(4) {
                    p[3] = 255;
                    if p[0] as u32 + p[1] as u32 + p[2] as u32 > 24 {
                        lit += 1;
                    }
                }
                // Windows hands over the window's 1-pixel border drawn dark (on screen it's faint):
                // take the pixels just inside it instead, so the picture has no black outline.
                if !from_screen && tw > 4 && th > 4 {
                    let (wu, hu) = (tw as usize, th as usize);
                    for y in 0..hu {
                        for (dst, src) in [(0usize, 1usize), (wu - 1, wu - 2)] {
                            let (d, s) = ((y * wu + dst) * 4, (y * wu + src) * 4);
                            pixels.copy_within(s..s + 4, d);
                        }
                    }
                    for (dst, src) in [(0usize, 1usize), (hu - 1, hu - 2)] {
                        let (d, s) = (dst * wu * 4, src * wu * 4);
                        pixels.copy_within(s..s + wu * 4, d);
                    }
                }
                // Only the window's own picture can be a blank stand-in. What's copied off the
                // screen is what's there, however dark: a page in a pure-black dark mode (X)
                // was turned down every time, and the effect kept playing an old picture of
                // the window (another page) instead.
                if from_screen || lit > pixels.len() / 4 / 4 {
                    result = Some(Snap { pixels, w: tw as u32, h: th as u32, taken: std::time::Instant::now(), inset, dark: is_dark(hwnd), no_border: !from_screen });
                }
            }
            SelectObject(small_dc, old_small);
            let _ = DeleteObject(small);
        }
        SelectObject(full_dc, old_full);
        let _ = DeleteObject(full);
        let _ = DeleteDC(small_dc);
        let _ = DeleteDC(full_dc);
        ReleaseDC(HWND::default(), screen);
        result
    }
}

/// How big the window draws its own picture compared to its size on screen: below 1 for an
/// app that isn't aware of display scaling (Windows enlarges it on screen, not in its picture).
fn picture_scale(hwnd: HWND) -> f32 {
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
    unsafe {
        let wdpi = GetDpiForWindow(hwnd);
        let (mut mx, mut my) = (0u32, 0u32);
        let ok = GetDpiForMonitor(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut mx, &mut my).is_ok();
        if ok && wdpi > 0 && mx > 0 && wdpi < mx { wdpi as f32 / mx as f32 } else { 1.0 }
    }
}

fn edge(snap: &Snap) -> u32 {
    snap.w.max(snap.h)
}

fn fit_dimensions(w: u32, h: u32, limit: u32) -> (u32, u32) {
    let edge = w.max(h) as u64;
    if edge <= limit as u64 {
        return (w, h);
    }
    let scaled = |dimension: u32| ((dimension as u64 * limit as u64 + edge / 2) / edge).max(1) as u32;
    (scaled(w), scaled(h))
}

fn sample_row(source: &[u8], target: &mut [u8]) {
    let tw = target.len() / 4;
    let sw = source.len() / 4;
    for (x, pixel) in target.chunks_exact_mut(4).enumerate() {
        let from = x * sw / tw * 4;
        pixel.copy_from_slice(&source[from..from + 4]);
    }
}

fn resized(s: &Snap, limit: u32) -> Option<Snap> {
    if edge(s) <= limit {
        return None;
    }
    let (w, h) = fit_dimensions(s.w, s.h, limit);
    let stride = s.w as usize * 4;
    let mut pixels = vec![0u8; w as usize * h as usize * 4];
    for (y, target) in pixels.chunks_exact_mut(w as usize * 4).enumerate() {
        let from = y * s.h as usize / h as usize * stride;
        sample_row(&s.pixels[from..from + stride], target);
    }
    Some(Snap { pixels, w, h, taken: s.taken, inset: s.inset, dark: s.dark, no_border: s.no_border })
}

/// The invisible resize borders of a window that can't be asked (minimized): Windows' sizing
/// border plus padding on the left, right and bottom, none at the top.
fn guess_inset(hwnd: HWND) -> (i32, i32, i32, i32) {
    use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        if style & WS_THICKFRAME.0 == 0 {
            return (0, 0, 0, 0);
        }
        let dpi = GetDpiForWindow(hwnd).max(96);
        let b = GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
        (b, 0, b, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_hd_frames_and_one_4k_frame_keep_one_bounded_animation_image() {
        let mut cache = FrameCache::default();
        for key in 1..=4 {
            cache.insert(key, 1, Arc::new(frame(1920, 1080, 10)), true);
        }
        cache.insert(5, 1, Arc::new(frame(3840, 2160, 11)), true);

        let newest = cache.get(5, 1).unwrap();
        assert_eq!((newest.w, newest.h), (1920, 1080));
        for key in 1..=4 {
            let thumb = cache.get(key, 1).unwrap();
            assert_eq!((thumb.w, thumb.h), (960, 540));
        }
        assert_eq!(cache.pixel_bytes(), 16_588_800);

        let thumb = cache.demote(5, 1).unwrap();
        assert_eq!((thumb.w, thumb.h), (960, 540));
        assert_eq!(cache.pixel_bytes(), 10_368_000);
    }

    #[test]
    fn cached_recovery_thumbnails_cannot_grow_past_the_byte_budget() {
        let mut cache = FrameCache::default();
        for key in 1..=20 {
            cache.insert(key, 1, Arc::new(frame(960, 960, 10)), false);
            assert!(cache.pixel_bytes() <= CACHE_PIXEL_BUDGET);
        }
        assert!(cache.get(1, 1).is_none());
        assert!(cache.get(20, 1).is_some());
        assert!(cache.get(20, 2).is_none());
    }

    #[test]
    fn recovery_image_downsamples_while_reading() {
        let mut source = Vec::new();
        for i in 0..32u8 {
            source.extend_from_slice(&[i, i, i, 255]);
        }
        let mut file = std::io::Cursor::new(source);
        let (pixels, w, h) = read_frame_pixels(&mut file, 8, 4, 4).unwrap();
        assert_eq!((w, h), (4, 2));
        let first_channels: Vec<_> = pixels.chunks_exact(4).map(|p| p[0]).collect();
        assert_eq!(first_channels, [0, 2, 4, 6, 16, 18, 20, 22]);
    }

    fn frame(w: u32, h: u32, value: u8) -> Snap {
        Snap {
            pixels: vec![value; (w * h * 4) as usize],
            w,
            h,
            taken: std::time::Instant::now(),
            inset: (0, 0, 0, 0),
            dark: false,
            no_border: true,
        }
    }

    #[test]
    fn periodic_captures_write_once_and_minimize_updates_the_recovery_image() {
        let dir = std::env::temp_dir().join(format!("harbor-snapshot-checkpoint-{}", std::process::id()));
        let path = dir.join("1234.bin");
        let first = frame(1000, 20, 1);
        let newer = frame(1000, 20, 2);
        assert!(store_checkpoint(&dir, 0x1234, 71, &first, false).unwrap());
        let initial = std::fs::read(&path).unwrap();
        for _ in 0..20 {
            assert!(!store_checkpoint(&dir, 0x1234, 71, &first, false).unwrap());
            assert!(!store_checkpoint(&dir, 0x1234, 71, &newer, false).unwrap());
        }
        assert_eq!(std::fs::read(&path).unwrap(), initial);

        assert!(store_checkpoint(&dir, 0x1234, 71, &newer, true).unwrap());
        let sharp = std::fs::read(&path).unwrap();
        assert_eq!(sharp.len(), 16 + newer.pixels.len());
        assert_eq!(&sharp[16..], &newer.pixels);
        assert!(!store_checkpoint(&dir, 0x1234, 71, &newer, true).unwrap());
        assert!(!store_checkpoint(&dir, 0x1234, 71, &first, false).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), sharp);

        let mut latest = newer;
        *latest.pixels.last_mut().unwrap() = 3;
        assert!(store_checkpoint(&dir, 0x1234, 71, &latest, true).unwrap());
        let sharp = std::fs::read(&path).unwrap();
        assert_eq!(&sharp[16..], &latest.pixels);

        // A fresh process can reuse the checkpoint, including the full-size frame.
        assert!(!store_checkpoint(&dir, 0x1234, 71, &first, false).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), sharp);
        std::fs::remove_file(&path).unwrap();
        assert!(store_checkpoint(&dir, 0x1234, 71, &first, false).unwrap());
        // A window with a different owner needs its own checkpoint.
        assert!(store_checkpoint(&dir, 0x1234, 72, &latest, false).unwrap());
        assert_eq!(&std::fs::read(&path).unwrap()[4..8], &72u32.to_le_bytes());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn capture_queue_deduplicates_targets_and_bounds_worker_count() {
        let mut queue = CaptureQueue::default();
        assert!(queue.begin(1, Purpose::Preview));
        assert!(!queue.begin(1, Purpose::PreMinimize));
        assert!(queue.in_flight[&1].0 == Purpose::PreMinimize);
        assert!(queue.begin(2, Purpose::Foreground));
        assert!(!queue.begin(3, Purpose::Foreground));
        queue.in_flight.remove(&1);
        assert!(queue.begin(3, Purpose::Foreground));
    }

    #[test]
    fn cache_dimensions_are_bounded_before_allocating_image_bytes() {
        assert_eq!(cache_pixel_bytes(1920, 1080), Some(8_294_400));
        assert_eq!(cache_pixel_bytes(1, 0), None);
        assert_eq!(cache_pixel_bytes(3840, 3841), None);
    }

    #[test]
    fn pruning_keeps_this_runs_staged_snapshot_and_removes_leftovers() {
        let dir = std::env::temp_dir().join(format!("harbor-snapshot-stage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ours = dir.join(format!("1234.{}.tmp", std::process::id()));
        let crashed = dir.join(format!("1234.{}.tmp", std::process::id().wrapping_add(1)));
        let legacy = dir.join("1234.tmp");
        for f in [&ours, &crashed, &legacy] {
            std::fs::write(f, b"staged image").unwrap();
        }
        prune_disk(&dir);
        let kept = [ours.exists(), crashed.exists(), legacy.exists()];
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(kept, [true, false, false]);
    }

    #[test]
    fn only_an_untouched_capture_may_replace_the_sharp_recovery_image() {
        let mut cache = FrameCache::default();
        cache.insert(1, 1, Arc::new(frame(1920, 1080, 10)), true);
        assert!(cache.get_full(1, 1).unwrap().1);
        // Another window's capture shrinks this one to a thumbnail.
        cache.insert(2, 1, Arc::new(frame(1920, 1080, 11)), true);
        let (thumb, full) = cache.get_full(1, 1).unwrap();
        assert_eq!((thumb.w, full), (960, false));
        assert!(cache.get_full(2, 1).unwrap().1);
        // A small window's picture is already thumbnail-sized: shrinking leaves it full.
        cache.insert(3, 1, Arc::new(frame(800, 600, 12)), true);
        cache.demote(3, 1);
        assert!(cache.get_full(3, 1).unwrap().1);
        // A picture read back from disk is never written back over it.
        cache.insert(4, 1, Arc::new(frame(800, 600, 13)), false);
        assert!(!cache.get_full(4, 1).unwrap().1);
    }

    #[test]
    fn a_stalled_capture_stops_taking_up_a_shared_slot() {
        let mut queue = CaptureQueue::default();
        let long_ago = Instant::now().checked_sub(CAPTURE_STALL * 2).unwrap();
        queue.in_flight.insert(1, (Purpose::Foreground, long_ago));
        queue.in_flight.insert(2, (Purpose::Foreground, long_ago));
        assert!(queue.begin(3, Purpose::Foreground));
        assert!(queue.begin(4, Purpose::Foreground));
        assert!(!queue.begin(5, Purpose::Foreground));
        // The stalled window still gets no second worker.
        assert!(!queue.begin(1, Purpose::Foreground));
    }

    #[test]
    fn a_preview_leaves_a_retained_sharp_frame_sharp() {
        let mut cache = FrameCache::default();
        cache.insert(1, 1, Arc::new(frame(1920, 1080, 10)), true);
        let thumb = cache.preview(1, 1).unwrap();
        assert_eq!((thumb.w, thumb.h), (960, 540));
        let (kept, full) = cache.get_full(1, 1).unwrap();
        assert_eq!((kept.w, full), (1920, true));
        // Once demoted (saved on minimize), the preview is the cached thumbnail itself.
        cache.demote(1, 1);
        assert_eq!(cache.preview(1, 1).unwrap().w, 960);
        assert_eq!(cache.pixel_bytes(), 960 * 540 * 4);
    }

    #[test]
    fn preview_seeds_leave_room_for_the_sharp_minimize_save() {
        let frame = 1920 * 1080 * 4;
        // Seeds stop at their share of the queue and at the pixel budget.
        assert!(writer_admits(false, SEED_JOBS - 1, 0, frame));
        assert!(!writer_admits(false, SEED_JOBS, 0, frame));
        assert!(!writer_admits(false, 0, WRITER_PIXEL_BUDGET, frame));
        // A sharp save still fits with the seeds' share full and the budget used up...
        assert!(SEED_JOBS + 2 <= WRITER_QUEUE);
        assert!(writer_admits(true, SEED_JOBS, WRITER_PIXEL_BUDGET, 1920 * 1920 * 4));
        // ...but the writer's memory stays bounded.
        assert!(!writer_admits(true, 0, WRITER_PIXEL_BUDGET + FULL_EXTRA_PIXELS, frame));
    }

    #[test]
    fn a_staging_file_left_by_a_crashed_run_does_not_block_saves() {
        let dir = std::env::temp_dir().join(format!("harbor-snapshot-leftover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let leftover = dir.join(format!("abc.{}.tmp", std::process::id()));
        std::fs::write(&leftover, b"half-written").unwrap();
        let written = store_checkpoint(&dir, 0xabc, 7, &frame(100, 80, 5), true);
        let saved = std::fs::read(dir.join("abc.bin"));
        let leftover_gone = !leftover.exists();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(written.unwrap());
        assert_eq!(saved.unwrap().len(), 16 + 100 * 80 * 4);
        assert!(leftover_gone);
    }

    #[test]
    fn stalled_captures_cannot_pile_up_past_the_thread_cap() {
        let mut queue = CaptureQueue::default();
        let long_ago = Instant::now().checked_sub(CAPTURE_STALL * 2).unwrap();
        for key in 1..=CAPTURE_THREADS as isize {
            queue.in_flight.insert(key, (Purpose::Foreground, long_ago));
        }
        assert!(!queue.begin(99, Purpose::PreMinimize));
        queue.in_flight.remove(&1);
        assert!(queue.begin(99, Purpose::PreMinimize));
    }
}
