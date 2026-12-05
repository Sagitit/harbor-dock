//! Sees a window's minimize button being clicked a moment before the window does, so the magic
//! lamp's cover (already built and waiting over the window, invisible: see `minanim::stand_by`)
//! can be shown before the window disappears.
//!
//! Windows only says a window is minimizing once it has started to go, which can be a screen
//! refresh too late to cover it: a frame of what's behind it flashes. A mouse watcher hears the
//! button being let go before the window itself does.
//!
//! It runs on a thread of its own and does next to nothing for each mouse event, so it can never
//! hold the mouse up: only a left press over the waiting window is looked at, and what's under
//! it is asked (the minimize button?) on yet another thread.

use crate::minanim::{LAMP_HWND, STANDBY_TARGET, WM_APP_LAMP_PRESHOWN};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Sender, channel};
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The waiting window's minimize button is held down: which window, where, and since when.
static DOWN: Mutex<Option<(isize, POINT, Instant)>> = Mutex::new(None);
/// Where presses go to be looked at (off the watcher's thread).
static ASK: Mutex<Option<Sender<(isize, POINT)>>> = Mutex::new(None);

/// How far the mouse may move between press and release, in pixels, for it to still count as
/// a click on the button (a caption button is about this wide).
const SLOP: i32 = 24;

/// Starts watching (once).
pub fn start() {
    if ASK.lock().map(|a| a.is_some()).unwrap_or(true) {
        return;
    }
    let (tx, rx) = channel::<(isize, POINT)>();
    if let Ok(mut a) = ASK.lock() {
        *a = Some(tx);
    }
    // Asks the window under a press whether it's its minimize button.
    std::thread::spawn(move || {
        while let Ok((target, pt)) = rx.recv() {
            unsafe {
                let root = GetAncestor(WindowFromPoint(pt), GA_ROOT);
                if root.0 as isize != target {
                    continue;
                }
                let lp = ((pt.y as u32 & 0xFFFF) << 16) | (pt.x as u32 & 0xFFFF);
                let mut hit = 0usize;
                let ok = SendMessageTimeoutW(root, WM_NCHITTEST, WPARAM(0), LPARAM(lp as isize), SMTO_ABORTIFHUNG, 60, Some(&mut hit));
                if ok.0 != 0 && hit as u32 == HTMINBUTTON {
                    if let Ok(mut d) = DOWN.lock() {
                        *d = Some((target, pt, Instant::now()));
                    }
                }
            }
        }
    });
    // The watcher itself, with the message loop its hook needs.
    std::thread::spawn(|| unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), HINSTANCE(module.0), 0) else { return };
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
    });
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 {
            let m = wp.0 as u32;
            if m == WM_LBUTTONDOWN || m == WM_LBUTTONUP {
                let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
                let target = STANDBY_TARGET.load(Ordering::Relaxed);
                if m == WM_LBUTTONDOWN {
                    if let Ok(mut d) = DOWN.try_lock() {
                        *d = None;
                    }
                    if target != 0 {
                        if let Ok(a) = ASK.try_lock() {
                            if let Some(tx) = a.as_ref() {
                                let _ = tx.send((target, pt));
                            }
                        }
                    }
                } else {
                    let down = DOWN.try_lock().ok().and_then(|mut d| d.take());
                    if let Some((h, at, when)) = down {
                        let lamp = LAMP_HWND.load(Ordering::Relaxed);
                        // Let go on the button it was pressed on: the window is about to minimize.
                        if h == target && lamp != 0 && (pt.x - at.x).abs() <= SLOP && (pt.y - at.y).abs() <= SLOP && when.elapsed().as_secs() < 5 {
                            let lamp = HWND(lamp as *mut _);
                            let _ = SetLayeredWindowAttributes(lamp, COLORREF(0), 255, LWA_ALPHA);
                            // The dock's thread takes it from here (and hides the cover again if
                            // the window doesn't go after all).
                            let _ = PostMessageW(lamp, WM_APP_LAMP_PRESHOWN, WPARAM(h as usize), LPARAM(0));
                        }
                    }
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}
