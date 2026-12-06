//! Snapshots of windows, so a minimized window still has a picture in the previews.
//!
//! Windows has no live image of a minimized window, so we keep a small copy of each window's
//! last look: taken shortly after it comes to the front, and again just as it is minimized.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::*;

/// The newest snapshots are kept sharp, at full size (the minimize effect starts from it, in
/// place of the window itself); older ones are halved (they are only shown at preview size).
const MAX_W: i32 = 3840;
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
    static SNAPS: RefCell<HashMap<isize, Rc<Snap>>> = RefCell::new(HashMap::new());
}

pub fn get(hwnd: HWND) -> Option<Rc<Snap>> {
    if let Some(s) = SNAPS.with(|s| s.borrow().get(&(hwnd.0 as isize)).cloned()) {
        return Some(s);
    }
    // Kept on disk too, so a window minimized before the dock (re)started still has one.
    let snap = Rc::new(load(hwnd)?);
    SNAPS.with(|s| s.borrow_mut().insert(hwnd.0 as isize, snap.clone()));
    Some(snap)
}

/// Drop snapshots of windows that no longer exist.
pub fn keep_only(alive: &[HWND]) {
    SNAPS.with(|s| s.borrow_mut().retain(|k, _| alive.iter().any(|h| h.0 as isize == *k)));
    // And the saved copies of windows that are gone.
    if let Ok(dir) = std::fs::read_dir(folder()) {
        for f in dir.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            let key = name.strip_suffix(".bin").and_then(|k| isize::from_str_radix(k, 16).ok());
            let gone = match key {
                Some(k) => !unsafe { IsWindow(HWND(k as *mut _)) }.as_bool(),
                None => true,
            };
            if gone {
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

/// Saves a snapshot to disk in the background: [pid, w, h] then the pixels.
fn save(hwnd: HWND, snap: &Snap, full: bool) {
    // On disk at preview size (every other pixel of a large one), unless it's a minimized
    // window's: that one is what the window grows back out of, so it stays sharp.
    let (pid, key) = (owner_pid(hwnd), hwnd.0 as isize);
    let (w, h, pixels) = if snap.w > 960 && !full {
        let (w2, h2) = (snap.w / 2, snap.h / 2);
        let mut px = Vec::with_capacity((w2 * h2 * 4) as usize);
        for y in 0..h2 {
            let row = (y * 2 * snap.w * 4) as usize;
            for x in 0..w2 {
                let i = row + (x * 2 * 4) as usize;
                px.extend_from_slice(&snap.pixels[i..i + 4]);
            }
        }
        (w2, h2, px)
    } else {
        (snap.w, snap.h, snap.pixels.clone())
    };
    std::thread::spawn(move || {
        let dir = folder();
        let _ = std::fs::create_dir_all(&dir);
        let mut data = Vec::with_capacity(12 + pixels.len());
        for v in [pid, w, h] {
            data.extend_from_slice(&v.to_le_bytes());
        }
        data.extend_from_slice(&pixels);
        let tmp = dir.join(format!("{key:x}.tmp"));
        if std::fs::write(&tmp, &data).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join(format!("{key:x}.bin")));
        }
    });
}

fn load(hwnd: HWND) -> Option<Snap> {
    let data = std::fs::read(folder().join(format!("{:x}.bin", hwnd.0 as isize))).ok()?;
    let word = |i: usize| data.get(i * 4..i * 4 + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (pid, w, h) = (word(0)?, word(1)?, word(2)?);
    // The same window (a handle is reused once its window is gone).
    if pid != owner_pid(hwnd) || data.len() != 12 + (w * h * 4) as usize {
        return None;
    }
    let old = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(3600)).unwrap_or_else(std::time::Instant::now);
    Some(Snap { pixels: data[12..].to_vec(), w, h, taken: old, inset: guess_inset(hwnd), dark: is_dark(hwnd), no_border: true })
}

/// `hwnd` is being minimized: keep its picture sharp on disk too, so it still comes back sharp
/// after the dock restarts.
pub fn minimized(hwnd: HWND) {
    if let Some(s) = SNAPS.with(|s| s.borrow().get(&(hwnd.0 as isize)).cloned()) {
        save(hwnd, &s, true);
    }
}

/// Takes a snapshot of `hwnd` if it's showing on screen. Returns true if one was saved.
pub fn capture(hwnd: HWND) -> bool {
    let snap = unsafe { grab(hwnd, false, None) }.or_else(|| {
        // Some apps (Steam and other web-based ones) hand back a black picture: if the window
        // is in front, copy it off the screen instead.
        // Not while a window coming back from the dock is hidden under the effect's cover.
        if unsafe { GetForegroundWindow() } == hwnd && !crate::minanim::covering() { unsafe { grab(hwnd, true, None) } } else { None }
    });
    store(hwnd, snap)
}

/// A new picture of a window from the window itself, never copied off the screen (something
/// may be covering it): for a window coming back from the dock while the effect covers it.
pub fn fresh(hwnd: HWND) -> Option<Rc<Snap>> {
    let snap = unsafe { grab(hwnd, false, None) }?;
    store(hwnd, Some(snap));
    get(hwnd)
}

/// What's on the screen in `area`, as it is now (top-down BGRA, opaque).
pub fn screen(area: RECT) -> Option<Snap> {
    unsafe { grab(GetDesktopWindow(), true, Some(area)) }
}

/// A picture `capture_soon` took on its own thread, waiting for the main thread to keep it.
static READY: std::sync::Mutex<Option<(isize, Option<Snap>)>> = std::sync::Mutex::new(None);
/// `capture_soon` is taking one.
static TAKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Like `capture`, but the picture is taken on a thread of its own, so the dock never stops for
/// it (a window minimizing just then would have to wait, and flash). `notify` is sent `msg`
/// when it's ready: then `take_ready` keeps it.
pub fn capture_soon(hwnd: HWND, notify: HWND, msg: u32) {
    use std::sync::atomic::Ordering;
    if TAKING.swap(true, Ordering::AcqRel) {
        return;
    }
    // As in `capture`: off the screen only for the window in front, and not while a window
    // coming back from the dock is hidden under the effect's cover.
    let screen_ok = unsafe { GetForegroundWindow() } == hwnd && !crate::minanim::covering();
    let (h, n) = (hwnd.0 as isize, notify.0 as isize);
    std::thread::spawn(move || {
        let hwnd = HWND(h as *mut _);
        let snap = unsafe { grab(hwnd, false, None) }.or_else(|| if screen_ok { unsafe { grab(hwnd, true, None) } } else { None });
        // A window that minimized meanwhile: its picture may be of it going.
        let snap = snap.filter(|_| !unsafe { IsIconic(hwnd) }.as_bool());
        if let Some(s) = &snap {
            save(hwnd, s, false);
        }
        if let Ok(mut r) = READY.lock() {
            *r = Some((h, snap));
        }
        TAKING.store(false, Ordering::Release);
        unsafe {
            let _ = PostMessageW(HWND(n as *mut _), msg, WPARAM(0), LPARAM(0));
        }
    });
}

/// Keeps the picture `capture_soon` took. Returns its window, and whether there was a picture.
pub fn take_ready() -> Option<(HWND, bool)> {
    let (h, snap) = READY.lock().ok()?.take()?;
    let hwnd = HWND(h as *mut _);
    let snap = snap.filter(|_| !unsafe { IsIconic(hwnd) }.as_bool());
    Some((hwnd, keep(hwnd, snap)))
}

fn store(hwnd: HWND, snap: Option<Snap>) -> bool {
    if let Some(s) = &snap {
        save(hwnd, s, false);
    }
    keep(hwnd, snap)
}

fn keep(hwnd: HWND, snap: Option<Snap>) -> bool {
    match snap {
        Some(snap) => {
            SNAPS.with(|s| {
                let mut s = s.borrow_mut();
                s.insert(hwnd.0 as isize, Rc::new(snap));
                // Minimized windows' pictures, and the few newest, stay sharp: a window brought back
                // from the dock grows out of its picture, then hands over to the window itself, and a
                // blurry picture would pop. The others are only shown at preview size.
                let mut by_age: Vec<(isize, std::time::Instant)> = s.iter().map(|(k, v)| (*k, v.taken)).collect();
                by_age.sort_by(|a, b| b.1.cmp(&a.1));
                for (k, _) in by_age.into_iter().skip(SHARP) {
                    if unsafe { IsIconic(HWND(k as *mut _)) }.as_bool() {
                        continue;
                    }
                    if let Some(old) = s.get_mut(&k) {
                        if old.w > OLD_W {
                            *old = Rc::new(halved(old));
                        }
                    }
                }
            });
            true
        }
        None => false,
    }
}

unsafe fn grab(hwnd: HWND, from_screen: bool, area: Option<RECT>) -> Option<Snap> {
    unsafe {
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
        let tw = cw.min(MAX_W);
        let th = ((ch as f32) * tw as f32 / cw as f32).round().max(1.0) as i32;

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
        let small = CreateDIBSection(small_dc, &bi, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0);
        let mut result = None;
        if let (true, Ok(small)) = (ok, small) {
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
