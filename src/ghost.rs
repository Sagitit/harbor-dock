//! A tray icon following the mouse while you drag it between the dock and the hidden icons.
//! It fades in as you pick it up; let go and it either melts into where you dropped it, or,
//! if the drop doesn't count, glides back to where it came from.

use std::cell::{Cell, RefCell};
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const TIMER_ANIM: usize = 1;
const ALPHA: f32 = 230.0;
const PICK_MS: f32 = 120.0;
const DROP_MS: f32 = 170.0;
const BACK_MS: f32 = 230.0;

/// What the ghost is doing.
#[derive(Clone, Copy)]
enum Motion {
    /// Fading in under the mouse.
    Pick { start: Instant },
    /// Following the mouse.
    Follow,
    /// Moving from `from` to `to` while fading from `a0` to `a1`, then hiding.
    Leave { start: Instant, from: (f32, f32), to: (f32, f32), ms: f32, a0: f32, a1: f32 },
}

struct Ghost {
    hwnd: HWND,
    pixels: Vec<u8>,
    w: i32,
    h: i32,
    /// Its centre on screen, and opacity (0–255).
    pos: (f32, f32),
    alpha: f32,
    /// Where it was picked up from.
    home: (f32, f32),
    motion: Motion,
}

thread_local! {
    static GHOST: RefCell<Option<Ghost>> = const { RefCell::new(None) };
    static CLASS: Cell<bool> = const { Cell::new(false) };
}

fn window(w: i32, h: i32) -> Option<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        if !CLASS.with(|c| c.replace(true)) {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: HINSTANCE(instance.0),
                lpszClassName: w!("HarborDockDragGhost"),
                ..Default::default()
            });
        }
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            w!("HarborDockDragGhost"),
            w!(""),
            WS_POPUP,
            0,
            0,
            w,
            h,
            None,
            None,
            HINSTANCE(instance.0),
            None,
        )
        .ok()
    }
}

impl Ghost {
    /// Puts the picture on screen at its position and opacity.
    fn render(&self) {
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(screen);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.w,
                    biHeight: -self.h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            if let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                std::ptr::copy_nonoverlapping(self.pixels.as_ptr(), bits as *mut u8, (self.w * self.h * 4) as usize);
                let old = SelectObject(dc, bmp);
                let at = POINT { x: (self.pos.0 - self.w as f32 / 2.0).round() as i32, y: (self.pos.1 - self.h as f32 / 2.0).round() as i32 };
                let size = SIZE { cx: self.w, cy: self.h };
                let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: self.alpha.clamp(0.0, 255.0) as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
                let _ = UpdateLayeredWindow(self.hwnd, screen, Some(&at), Some(&size), dc, Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
                SelectObject(dc, old);
                let _ = DeleteObject(bmp);
            }
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
        }
    }
}

fn pt(p: POINT) -> (f32, f32) {
    (p.x as f32, p.y as f32)
}

/// Picks up the picture (premultiplied BGRA) at `home`, under the mouse at `at`.
pub fn show(img: &(Vec<u8>, u32, u32), home: POINT, at: POINT) {
    let (px, w, h) = img;
    let (w, h) = (*w as i32, *h as i32);
    if w == 0 || h == 0 || px.len() < (w * h * 4) as usize {
        return;
    }
    hide();
    let Some(hwnd) = window(w, h) else { return };
    let g = Ghost { hwnd, pixels: px[..(w * h * 4) as usize].to_vec(), w, h, pos: pt(at), alpha: 0.0, home: pt(home), motion: Motion::Pick { start: Instant::now() } };
    g.render();
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        SetTimer(hwnd, TIMER_ANIM, 15, None);
    }
    GHOST.with(|s| *s.borrow_mut() = Some(g));
}

/// Keeps the picture centred on the mouse.
pub fn move_to(at: POINT) {
    GHOST.with(|s| {
        if let Some(g) = s.borrow_mut().as_mut() {
            if matches!(g.motion, Motion::Leave { .. }) {
                return;
            }
            g.pos = pt(at);
            unsafe {
                let _ = SetWindowPos(g.hwnd, HWND_TOPMOST, (g.pos.0 - g.w as f32 / 2.0).round() as i32, (g.pos.1 - g.h as f32 / 2.0).round() as i32, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    });
}

/// Let go: `taken` = the drop counted (it melts away where it is), otherwise it glides home.
pub fn drop(taken: bool) {
    GHOST.with(|s| {
        if let Some(g) = s.borrow_mut().as_mut() {
            let (to, ms, a1) = if taken { ((g.pos.0, g.pos.1 - 6.0), DROP_MS, 0.0) } else { (g.home, BACK_MS, 0.0) };
            g.motion = Motion::Leave { start: Instant::now(), from: g.pos, to, ms, a0: g.alpha, a1 };
            unsafe {
                SetTimer(g.hwnd, TIMER_ANIM, 15, None);
            }
        }
    });
}

/// Gone at once.
pub fn hide() {
    if let Some(g) = GHOST.with(|s| s.borrow_mut().take()) {
        unsafe {
            let _ = DestroyWindow(g.hwnd);
        }
    }
}

fn step() {
    let mut done = false;
    GHOST.with(|s| {
        let mut s = s.borrow_mut();
        let Some(g) = s.as_mut() else { return };
        match g.motion {
            Motion::Pick { start } => {
                let k = (start.elapsed().as_secs_f32() * 1000.0 / PICK_MS).min(1.0);
                g.alpha = ALPHA * (1.0 - (1.0 - k).powi(3));
                if k >= 1.0 {
                    g.motion = Motion::Follow;
                    unsafe {
                        let _ = KillTimer(g.hwnd, TIMER_ANIM);
                    }
                }
                g.render();
            }
            Motion::Follow => unsafe {
                let _ = KillTimer(g.hwnd, TIMER_ANIM);
            },
            Motion::Leave { start, from, to, ms, a0, a1 } => {
                let k = (start.elapsed().as_secs_f32() * 1000.0 / ms).min(1.0);
                let e = 1.0 - (1.0 - k).powi(3);
                g.pos = (from.0 + (to.0 - from.0) * e, from.1 + (to.1 - from.1) * e);
                // Going home it stays solid until the end; dropped, it fades as it settles.
                g.alpha = if a1 < a0 && to == g.home { a0 * (1.0 - k.powi(4)) } else { a0 + (a1 - a0) * e };
                g.render();
                done = k >= 1.0;
            }
        }
    });
    if done {
        hide();
    }
}

extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp.0 == TIMER_ANIM {
        step();
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}
