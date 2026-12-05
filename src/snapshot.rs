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

/// Snapshots are kept small: they're only shown at preview size.
const MAX_W: i32 = 960;

pub struct Snap {
    /// Premultiplied BGRA (fully opaque).
    pub pixels: Vec<u8>,
    pub w: u32,
    pub h: u32,
    /// When it was taken.
    pub taken: std::time::Instant,
}

thread_local! {
    static SNAPS: RefCell<HashMap<isize, Rc<Snap>>> = RefCell::new(HashMap::new());
}

pub fn get(hwnd: HWND) -> Option<Rc<Snap>> {
    SNAPS.with(|s| s.borrow().get(&(hwnd.0 as isize)).cloned())
}

/// Drop snapshots of windows that no longer exist.
pub fn keep_only(alive: &[HWND]) {
    SNAPS.with(|s| s.borrow_mut().retain(|k, _| alive.iter().any(|h| h.0 as isize == *k)));
}

/// Takes a snapshot of `hwnd` if it's showing on screen. Returns true if one was saved.
pub fn capture(hwnd: HWND) -> bool {
    store(hwnd, unsafe { grab(hwnd, false, None) })
}

fn store(hwnd: HWND, snap: Option<Snap>) -> bool {
    match snap {
        Some(snap) => {
            SNAPS.with(|s| s.borrow_mut().insert(hwnd.0 as isize, Rc::new(snap)));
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
                // GDI leaves alpha at 0; make it opaque. Also reject blank (all-black) captures.
                let mut lit = 0usize;
                for p in pixels.chunks_exact_mut(4) {
                    p[3] = 255;
                    if p[0] as u32 + p[1] as u32 + p[2] as u32 > 24 {
                        lit += 1;
                    }
                }
                if lit > pixels.len() / 4 / 50 {
                    result = Some(Snap { pixels, w: tw as u32, h: th as u32, taken: std::time::Instant::now() });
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
