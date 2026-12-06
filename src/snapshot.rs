//! Snapshots of windows, so a minimized window still has a picture in the previews.
//!
//! Windows has no live image of a minimized window, so we keep a small copy of each window's
//! last look: taken shortly after it comes to the front, and again just as it is minimized.
//! Foreground captures keep the in-memory image fresh. Disk holds one recovery image per
//! window, refreshed when it is minimized.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::*;

/// The newest snapshots are kept sharp, at full size (the minimize effect starts from it, in
/// place of the window itself); older ones are halved (they are only shown at preview size).
const MAX_W: i32 = 3840;
const CACHE_VERSION: [u8; 4] = *b"HDS2";
const OLD_W: u32 = 1280;
/// How many of the newest snapshots are kept sharp.
const SHARP: usize = 4;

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

thread_local! {
    static SNAPS: RefCell<HashMap<isize, (u32, Arc<Snap>)>> = RefCell::new(HashMap::new());
}

pub fn get(hwnd: HWND) -> Option<Arc<Snap>> {
    let pid = owner_pid(hwnd);
    if let Some(s) = cached(hwnd, pid) {
        return Some(s);
    }
    // Kept on disk too, so a window minimized before the dock (re)started still has one.
    let snap = Arc::new(load(hwnd, pid)?);
    SNAPS.with(|s| s.borrow_mut().insert(hwnd.0 as isize, (pid, snap.clone())));
    Some(snap)
}

fn cached(hwnd: HWND, pid: u32) -> Option<Arc<Snap>> {
    SNAPS.with(|s| s.borrow().get(&(hwnd.0 as isize)).filter(|(owner, _)| *owner == pid).map(|(_, frame)| frame.clone()))
}

/// Drop snapshots of windows that no longer exist.
pub fn keep_only(alive: &[HWND]) {
    SNAPS.with(|s| s.borrow_mut().retain(|k, _| alive.iter().any(|h| h.0 as isize == *k)));
    prune_disk(&folder());
}

fn prune_disk(folder: &Path) {
    if let Ok(dir) = std::fs::read_dir(folder) {
        for f in dir.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            // Only the writer owns staging files.
            let Some(key) = name.strip_suffix(".bin").and_then(|k| isize::from_str_radix(k, 16).ok()) else { continue };
            if !unsafe { IsWindow(HWND(key as *mut _)) }.as_bool() {
                let _ = std::fs::remove_file(f.path());
            }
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

// A single writer owns each staging filename. A slow disk can skip preview updates
// without blocking the dock or accumulating an unbounded queue of full-size images.
static WRITER: LazyLock<Option<mpsc::SyncSender<SaveJob>>> = LazyLock::new(|| {
    let (send, recv) = mpsc::sync_channel(8);
    std::thread::Builder::new().name("Harbor snapshot cache".into()).spawn(move || {
        while let Ok(job) = recv.recv() {
            let _ = write_snapshot(job);
        }
    }).ok()?;
    Some(send)
});

fn save(hwnd: HWND, pid: u32, snap: Arc<Snap>, full: bool) {
    if let Some(writer) = &*WRITER {
        let _ = writer.try_send(SaveJob { key: hwnd.0 as isize, pid, snap, full });
    }
}

fn write_snapshot(job: SaveJob) -> std::io::Result<()> {
    let SaveJob { key, pid, snap, full } = job;
    if owner_pid(HWND(key as *mut _)) != pid {
        return Ok(());
    }
    store_checkpoint(&folder(), key, pid, &snap, full).map(|_| ())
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
    let smaller;
    let frame = if snap.w > 960 && !full {
        smaller = halved(snap);
        &smaller
    } else {
        snap
    };
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{key:x}.{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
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
    if !(1..=MAX_W as u32).contains(&w) || !(1..=MAX_W as u32).contains(&h) {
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

fn load(hwnd: HWND, expected_owner: u32) -> Option<Snap> {
    let mut file = std::fs::File::open(folder().join(format!("{:x}.bin", hwnd.0 as isize))).ok()?;
    let (w, h) = read_cache_header(&mut file, expected_owner)?;
    let len = cache_pixel_bytes(w, h)?;
    let old = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(3600)).unwrap_or_else(std::time::Instant::now);
    let mut pixels = vec![0u8; len];
    file.read_exact(&mut pixels).ok()?;
    Some(Snap { pixels, w, h, taken: old, inset: guess_inset(hwnd), dark: is_dark(hwnd), no_border: true })
}

/// `hwnd` is being minimized: keep its picture sharp on disk too, so it still comes back sharp
/// after the dock restarts.
pub fn minimized(hwnd: HWND) {
    let pid = owner_pid(hwnd);
    if let Some(s) = cached(hwnd, pid) {
        save(hwnd, pid, s, true);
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
    in_flight: HashMap<isize, Purpose>,
    ready: VecDeque<(isize, u32, Option<Snap>)>,
}

static CAPTURES: LazyLock<Mutex<CaptureQueue>> = LazyLock::new(|| Mutex::new(CaptureQueue::default()));
const CAPTURE_LIMIT: usize = 2;

impl CaptureQueue {
    fn begin(&mut self, window: isize, purpose: Purpose) -> bool {
        if let Some(current) = self.in_flight.get_mut(&window) {
            if purpose == Purpose::PreMinimize || *current == Purpose::Preview {
                *current = purpose;
            }
            return false;
        }
        if self.in_flight.len() >= CAPTURE_LIMIT {
            return false;
        }
        self.in_flight.insert(window, purpose);
        true
    }
}

/// PrintWindow can wait for the target's UI thread. Keep at most one worker per target
/// and bound the total so a stalled window can't block Harbor Dock's own UI or spawn workers indefinitely.
pub fn capture_soon(hwnd: HWND, notify: HWND, msg: u32, purpose: Purpose) {
    let pid = owner_pid(hwnd);
    if pid == 0 || unsafe { IsIconic(hwnd).as_bool() } {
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
            pending.ready.push_back((h, pid, snap));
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
        let (h, pid, snap) = pending.ready.pop_front()?;
        let purpose = pending.in_flight.remove(&h)?;
        (h, pid, snap, purpose)
    };
    let hwnd = HWND(h as *mut _);
    if let Some(frame) = snap.filter(|_| owner_pid(hwnd) == pid && !unsafe { IsIconic(hwnd) }.as_bool()) {
        let frame = Arc::new(frame);
        save(hwnd, pid, frame.clone(), false);
        keep(hwnd, pid, frame);
        return Some((hwnd, purpose, true));
    }
    Some((hwnd, purpose, false))
}

fn keep(hwnd: HWND, pid: u32, snap: Arc<Snap>) {
    SNAPS.with(|s| {
        let mut s = s.borrow_mut();
        s.insert(hwnd.0 as isize, (pid, snap));
        // Minimized windows and the newest captures stay sharp for the restore animation.
        let mut by_age: Vec<_> = s.iter().map(|(key, (_, frame))| (*key, frame.taken)).collect();
        by_age.sort_by(|a, b| b.1.cmp(&a.1));
        for (key, _) in by_age.into_iter().skip(SHARP) {
            if unsafe { IsIconic(HWND(key as *mut _)) }.as_bool() {
                continue;
            }
            if let Some((_, old)) = s.get_mut(&key).filter(|(_, frame)| frame.w > OLD_W) {
                *old = Arc::new(halved(old));
            }
        }
    });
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
        let scale = (MAX_W as f32 / cw.max(ch) as f32).min(1.0);
        let tw = (cw as f32 * scale).round().max(1.0) as i32;
        let th = (ch as f32 * scale).round().max(1.0) as i32;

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

/// A copy at half the size (every other pixel), for the previews.
fn halved(s: &Snap) -> Snap {
    let (w, h) = ((s.w / 2).max(1), (s.h / 2).max(1));
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let row = (y * 2 * s.w * 4) as usize;
        for x in 0..w {
            let i = row + (x * 2 * 4) as usize;
            pixels.extend_from_slice(&s.pixels[i..i + 4]);
        }
    }
    Snap { pixels, w, h, taken: s.taken, inset: s.inset, dark: s.dark, no_border: s.no_border }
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
        assert!(queue.in_flight[&1] == Purpose::PreMinimize);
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
    fn pruning_keeps_a_staged_snapshot_until_its_writer_finishes() {
        let dir = std::env::temp_dir().join(format!("harbor-snapshot-stage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let staging = dir.join("1234.tmp");
        std::fs::write(&staging, b"staged image").unwrap();
        prune_disk(&dir);
        let existed = staging.exists();
        if existed {
            std::fs::remove_file(staging).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
        assert!(existed);
    }
}
