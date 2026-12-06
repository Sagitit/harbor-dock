//! Sees a window's minimize button being clicked a moment before the window does, so the magic
//! lamp's cover (already built and waiting over the window, invisible: see `minanim::stand_by`)
//! can be shown before the window disappears.
//!
//! Windows only says a window is minimizing once it has started to go, which can be a screen
//! refresh too late to cover it: a frame of what's behind it flashes. A mouse watcher hears the
//! button being let go before the window itself does.
//!
//! It also tells Windows' own minimize animation to keep out of the way for a moment (see
//! `minanim::quiet_windows_animation`) when a minimize is coming: a minimize button pressed, or
//! Win+D, Win+M or Win+Down. That animation stays on otherwise, for everything else it does
//! (maximizing, opening, closing).
//!
//! It runs on a thread of its own and does next to nothing for each mouse or key event, so it can
//! never hold them up: a left press is only passed on, and what's under it is asked (which
//! button?) on yet another thread.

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
    // Asks what's under a press: a minimize button? Then a minimize is coming: Windows' own
    // animation keeps out of it, and the cover waiting over the window gets ready to show.
    std::thread::spawn(move || {
        while let Ok((target, pt)) = rx.recv() {
            unsafe {
                if hit_test(pt) != Some(HTMINBUTTON) {
                    continue;
                }
                crate::minanim::quiet_windows_animation();
                if GetAncestor(WindowFromPoint(pt), GA_ROOT).0 as isize == target {
                    if let Ok(mut d) = DOWN.lock() {
                        *d = Some((target, pt, Instant::now()));
                    }
                }
            }
        }
    });
    // The watcher itself, with the message loop its hooks need.
    std::thread::spawn(|| unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), HINSTANCE(module.0), 0) else { return };
        let keys = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), HINSTANCE(module.0), 0).ok();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
        if let Some(k) = keys {
            let _ = UnhookWindowsHookEx(k);
        }
    });
}

/// What the window at `pt` says is there (HTMINBUTTON for its minimize button...). The window
/// right under it is asked first: some apps draw their title bar as a window of its own inside
/// theirs (File Explorer), and only that one knows where its buttons are.
unsafe fn hit_test(pt: POINT) -> Option<u32> {
    unsafe {
        let ask = |w: HWND| -> Option<u32> {
            let lp = ((pt.y as u32 & 0xFFFF) << 16) | (pt.x as u32 & 0xFFFF);
            let mut hit = 0usize;
            let ok = SendMessageTimeoutW(w, WM_NCHITTEST, WPARAM(0), LPARAM(lp as isize), SMTO_ABORTIFHUNG, 60, Some(&mut hit));
            (ok.0 != 0).then_some(hit as u32)
        };
        let under = WindowFromPoint(pt);
        let root = GetAncestor(under, GA_ROOT);
        let own = ask(under);
        if under == root || matches!(own, Some(HTMINBUTTON | HTMAXBUTTON | HTCLOSE | HTCAPTION)) {
            return own;
        }
        ask(root)
    }
}

/// Win+D (show the desktop), Win+M (minimize all) and Win+Down (minimize) are about to minimize
/// windows: Windows' own animation keeps out of it.
unsafe extern "system" fn key_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_DOWN, VK_LWIN, VK_RWIN};
        if code >= 0 && (wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN) {
            let vk = (*(lp.0 as *const KBDLLHOOKSTRUCT)).vkCode;
            let win = GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0;
            if win && (vk == b'D' as u32 || vk == b'M' as u32 || vk == VK_DOWN.0 as u32) {
                crate::minanim::quiet_windows_animation();
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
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
                    if let Ok(a) = ASK.try_lock() {
                        if let Some(tx) = a.as_ref() {
                            let _ = tx.send((target, pt));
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
