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
/// Let go before the press had been looked at (a busy computer): where, and when.
static EARLY_UP: Mutex<Option<(POINT, Instant)>> = Mutex::new(None);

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
                let t0 = Instant::now();
                let hit = hit_test(pt);
                if t0.elapsed().as_millis() > 30 {
                    crate::minanim::log(&format!("minimize button watcher: press looked at in {:?} ({hit:?})", t0.elapsed()));
                }
                if hit != Some(HTMINBUTTON) {
                    continue;
                }
                crate::minanim::quiet_windows_animation();
                let root = GetAncestor(WindowFromPoint(pt), GA_ROOT);
                // No cover waiting over this one (it wasn't the window in front): have one built
                // now, before the button is let go.
                if root.0 as isize != target && !root.is_invalid() {
                    crate::premin_pressed(root);
                }
                // Already let go (the look took longer than the click): if it was on the button,
                // the window is about to go: show its cover now, if it's the one waiting.
                let up = EARLY_UP.lock().ok().and_then(|mut u| u.take());
                if let Some((at, when)) = up {
                    let lamp = LAMP_HWND.load(Ordering::Relaxed);
                    let on_button = (at.x - pt.x).abs() <= SLOP && (at.y - pt.y).abs() <= SLOP && when.elapsed().as_millis() < 500;
                    if on_button && lamp != 0 && root.0 as isize == STANDBY_TARGET.load(Ordering::Relaxed) {
                        preshow(root.0 as isize, lamp);
                    }
                    continue;
                }
                if let Ok(mut d) = DOWN.lock() {
                    *d = Some((root.0 as isize, pt, Instant::now()));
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
///
/// A window with an ordinary Windows title bar is also asked where its buttons are drawn, and
/// that wins: on some Windows builds the hit test still uses the old, narrower button sizes, so
/// the left part of the minimize button reads as title bar, and the left part of the maximize
/// button as minimize.
unsafe fn hit_test(pt: POINT) -> Option<u32> {
    unsafe {
        let ask = |w: HWND| -> Option<u32> {
            let lp = ((pt.y as u32 & 0xFFFF) << 16) | (pt.x as u32 & 0xFFFF);
            let mut hit = 0usize;
            // A busy window may take a while to answer, but it can't minimize before it has
            // (the same thread does both), so the answer is worth waiting for.
            let ok = SendMessageTimeoutW(w, WM_NCHITTEST, WPARAM(0), LPARAM(lp as isize), SMTO_ABORTIFHUNG, 300, Some(&mut hit));
            (ok.0 != 0).then_some(hit as u32)
        };
        let under = WindowFromPoint(pt);
        let root = GetAncestor(under, GA_ROOT);
        let own = ask(under);
        let caption = |hit: Option<u32>| matches!(hit, Some(HTMINBUTTON | HTMAXBUTTON | HTCLOSE | HTCAPTION));
        // An answer from a title bar window of the app's own (File Explorer) stands as it is.
        if under != root && caption(own) {
            return own;
        }
        let hit = if under == root { own } else { ask(root) };
        if caption(hit) {
            let mut info = TITLEBARINFOEX { cbSize: std::mem::size_of::<TITLEBARINFOEX>() as u32, ..Default::default() };
            let ok = SendMessageTimeoutW(root, WM_GETTITLEBARINFOEX, WPARAM(0), LPARAM(&mut info as *mut _ as isize), SMTO_ABORTIFHUNG, 300, None);
            if ok.0 != 0 {
                if let Some(drawn) = drawn_button(&info.rgrect, &info.rgstate, pt) {
                    return Some(drawn);
                }
            }
        }
        hit
    }
}

/// Which of the minimize, maximize and close buttons a window's title bar draws at `pt`, from
/// where it says they are (`WM_GETTITLEBARINFOEX`: boxes and states, in its order). None when it
/// draws none of them there, or doesn't say (apps that draw their own title bar give empty
/// boxes): the hit test's answer stands then.
fn drawn_button(rects: &[RECT; 6], states: &[u32; 6], pt: POINT) -> Option<u32> {
    const UNAVAILABLE: u32 = 0x1;
    const INVISIBLE: u32 = 0x8000;
    const OFFSCREEN: u32 = 0x10000;
    let at = |i: usize| {
        let r = &rects[i];
        states[i] & (INVISIBLE | OFFSCREEN) == 0 && pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
    };
    if at(2) {
        // A greyed-out minimize button doesn't minimize anything.
        return Some(if states[2] & UNAVAILABLE == 0 { HTMINBUTTON } else { HTCAPTION });
    }
    if at(3) {
        return Some(HTMAXBUTTON);
    }
    if at(5) {
        return Some(HTCLOSE);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, right: i32) -> RECT {
        RECT { left, top: 81, right, bottom: 118 }
    }

    /// Character Map at 125 % on Windows build 26300: where its title bar draws its buttons.
    fn charmap() -> ([RECT; 6], [u32; 6]) {
        let rects = [RECT { left: 18, top: 81, right: 582, bottom: 118 }, RECT::default(), rect(403, 463), rect(463, 522), RECT::default(), rect(522, 582)];
        // Maximize greyed out, the help button and the reserved slot not there.
        (rects, [0x100000, 0x8000, 0, 0x1, 0x8000, 0])
    }

    #[test]
    fn the_drawn_minimize_button_counts_where_the_hit_test_says_title_bar() {
        let (rects, states) = charmap();
        // The hit test says title bar from 403 to 447; clicking there minimizes.
        assert_eq!(drawn_button(&rects, &states, POINT { x: 420, y: 100 }), Some(HTMINBUTTON));
        assert_eq!(drawn_button(&rects, &states, POINT { x: 462, y: 100 }), Some(HTMINBUTTON));
    }

    #[test]
    fn the_drawn_maximize_button_is_not_a_minimize() {
        let (rects, states) = charmap();
        // The hit test says minimize from 448 to 491; clicking at 470 doesn't minimize.
        assert_eq!(drawn_button(&rects, &states, POINT { x: 470, y: 100 }), Some(HTMAXBUTTON));
        assert_eq!(drawn_button(&rects, &states, POINT { x: 560, y: 100 }), Some(HTCLOSE));
    }

    #[test]
    fn elsewhere_or_without_boxes_the_hit_test_stands() {
        let (rects, states) = charmap();
        assert_eq!(drawn_button(&rects, &states, POINT { x: 200, y: 100 }), None);
        assert_eq!(drawn_button(&rects, &states, POINT { x: 420, y: 130 }), None);
        // An app that draws its own title bar (Electron, Store apps) says nothing.
        assert_eq!(drawn_button(&[RECT::default(); 6], &[0x8000; 6], POINT { x: 0, y: 0 }), None);
        assert_eq!(drawn_button(&[RECT::default(); 6], &[0; 6], POINT { x: 0, y: 0 }), None);
    }

    #[test]
    fn a_greyed_out_minimize_button_is_not_a_minimize() {
        let (rects, mut states) = charmap();
        states[2] = 0x1;
        assert_eq!(drawn_button(&rects, &states, POINT { x: 420, y: 100 }), Some(HTCAPTION));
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

/// The window `h` is about to minimize: show the cover waiting over it, on the effect window
/// `lamp`.
fn preshow(h: isize, lamp: isize) {
    unsafe {
        let lamp = HWND(lamp as *mut _);
        let _ = SetLayeredWindowAttributes(lamp, COLORREF(0), 255, LWA_ALPHA);
        // The dock's thread takes it from here (and hides the cover again if the window doesn't
        // go after all).
        let _ = PostMessageW(lamp, WM_APP_LAMP_PRESHOWN, WPARAM(h as usize), LPARAM(0));
    }
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 {
            let m = wp.0 as u32;
            if m == WM_LBUTTONDOWN || m == WM_LBUTTONUP {
                let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
                // (Read again at the let-go: a cover may have been built since the press.)
                let target = STANDBY_TARGET.load(Ordering::Relaxed);
                if m == WM_LBUTTONDOWN {
                    if let Ok(mut d) = DOWN.try_lock() {
                        *d = None;
                    }
                    if let Ok(mut u) = EARLY_UP.try_lock() {
                        *u = None;
                    }
                    if let Ok(a) = ASK.try_lock() {
                        if let Some(tx) = a.as_ref() {
                            let _ = tx.send((target, pt));
                        }
                    }
                } else {
                    let down = DOWN.try_lock().ok().and_then(|mut d| d.take());
                    match down {
                        Some((h, at, when)) => {
                            let lamp = LAMP_HWND.load(Ordering::Relaxed);
                            // Let go on the button it was pressed on: the window is about to minimize.
                            if h == target && lamp != 0 && (pt.x - at.x).abs() <= SLOP && (pt.y - at.y).abs() <= SLOP && when.elapsed().as_secs() < 5 {
                                preshow(h, lamp);
                            }
                        }
                        // The press is still being looked at (or wasn't on a minimize button):
                        // the look decides when it's done.
                        None => {
                            if let Ok(mut u) = EARLY_UP.try_lock() {
                                *u = Some((pt, Instant::now()));
                            }
                        }
                    }
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}
