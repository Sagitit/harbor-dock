//! A tray icon following the mouse while you drag it between the dock and the hidden icons.

use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

thread_local! {
    static GHOST: Cell<isize> = const { Cell::new(0) };
    static SIZE: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}

/// Shows the picture (premultiplied BGRA) centred on `at`.
pub fn show(img: &(Vec<u8>, u32, u32), at: POINT) {
    let (px, w, h) = img;
    let (w, h) = (*w as i32, *h as i32);
    if w == 0 || h == 0 || px.len() < (w * h * 4) as usize {
        return;
    }
    unsafe {
        let hwnd = match GHOST.with(|g| g.get()) {
            0 => {
                let Ok(instance) = GetModuleHandleW(None) else { return };
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: HINSTANCE(instance.0),
                    lpszClassName: w!("HarborDockDragGhost"),
                    ..Default::default()
                });
                let Ok(hwnd) = CreateWindowExW(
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
                ) else {
                    return;
                };
                GHOST.with(|g| g.set(hwnd.0 as isize));
                hwnd
            }
            g => HWND(g as *mut _),
        };
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(screen);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u8, (w * h * 4) as usize);
            let old = SelectObject(dc, bmp);
            let pos = POINT { x: at.x - w / 2, y: at.y - h / 2 };
            let size = SIZE { cx: w, cy: h };
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 220, AlphaFormat: AC_SRC_ALPHA as u8 };
            let _ = UpdateLayeredWindow(hwnd, screen, Some(&pos), Some(&size), dc, Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp);
        }
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        SIZE.with(|s| s.set((w, h)));
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

/// Keeps the picture centred on the mouse.
pub fn move_to(at: POINT) {
    let g = GHOST.with(|g| g.get());
    if g == 0 {
        return;
    }
    let (w, h) = SIZE.with(|s| s.get());
    unsafe {
        let _ = SetWindowPos(HWND(g as *mut _), HWND_TOPMOST, at.x - w / 2, at.y - h / 2, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, msg, wp, lp) }
}

pub fn hide() {
    let g = GHOST.with(|g| g.get());
    if g != 0 {
        unsafe {
            let _ = ShowWindow(HWND(g as *mut _), SW_HIDE);
        }
    }
}
