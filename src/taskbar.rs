//! Optionally hides the Windows taskbar while the dock runs, and always brings it back.
//!
//! Hiding = Windows' own "automatically hide the taskbar" (so apps get the full screen)
//! plus hiding the taskbar windows themselves (so they don't pop up at the screen edge
//! and steal the mouse from the dock). Both are undone when the option is turned off or
//! the dock quits.

use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// We are currently hiding the taskbar.
static HIDDEN: AtomicBool = AtomicBool::new(false);
/// We switched Windows' taskbar auto-hide on, so we switch it back off when done.
static WE_SET_AUTOHIDE: AtomicBool = AtomicBool::new(false);

const ABS_AUTOHIDE: u32 = 0x1;

pub fn is_hidden() -> bool {
    HIDDEN.load(Ordering::Relaxed)
}

/// Is this one of the taskbar windows (main or on another display)?
pub fn is_taskbar(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    let cls = String::from_utf16_lossy(&buf[..n]);
    cls == "Shell_TrayWnd" || cls == "Shell_SecondaryTrayWnd"
}

fn taskbars() -> Vec<HWND> {
    let mut out = Vec::new();
    unsafe {
        // Windows' own taskbar, not the dock's tray window of the same name.
        if let Some(main) = crate::tray::windows_taskbar() {
            out.push(main);
        }
        let mut after = HWND::default();
        while let Ok(h) = FindWindowExW(HWND::default(), after, w!("Shell_SecondaryTrayWnd"), None) {
            if h.is_invalid() {
                break;
            }
            out.push(h);
            after = h;
        }
    }
    out
}

fn autohide_state() -> u32 {
    let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, ..Default::default() };
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 }
}

/// False if it didn't take (no taskbar to set it on: Explorer restarting, say).
fn set_autohide(on: bool) -> bool {
    let Some(&main) = taskbars().first() else { return false };
    let state = autohide_state();
    let new = if on { state | ABS_AUTOHIDE } else { state & !ABS_AUTOHIDE };
    let mut abd = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: main,
        lParam: LPARAM(new as isize),
        ..Default::default()
    };
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
    }
    // Read back, with the same taskbar still there (without one the state reads as off).
    let took = (autohide_state() & ABS_AUTOHIDE != 0) == on;
    took && unsafe { IsWindow(main).as_bool() } && taskbars().first() == Some(&main)
}

/// A note that Not Another Dock switched Windows' taskbar auto-hide on, kept on disk: a copy that was
/// ended before it could switch it back off (force-closed, or replaced by an update) leaves
/// the job to the next one, or to the uninstaller.
fn note_path() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("HarborDock").join("taskbar-autohide-was-ours"))
}

fn noted() -> bool {
    note_path().is_some_and(|p| p.exists())
}

fn set_note(on: bool) {
    let Some(p) = note_path() else { return };
    if on {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&p, "");
    } else {
        let _ = std::fs::remove_file(&p);
    }
}

/// Hide or show the taskbar to match the setting. Safe to call repeatedly.
pub fn apply(hide: bool) {
    if hide {
        if autohide_state() & ABS_AUTOHIDE == 0 {
            if !set_autohide(true) {
                return;
            }
            WE_SET_AUTOHIDE.store(true, Ordering::Relaxed);
            set_note(true);
        } else if noted() {
            // Already on, from a copy of ours that ended without switching it back off. (Without
            // the note it may be the user's own setting: leave it alone.)
            WE_SET_AUTOHIDE.store(true, Ordering::Relaxed);
            set_note(true);
        }
        HIDDEN.store(true, Ordering::Relaxed);
        rehide();
    } else if HIDDEN.swap(false, Ordering::Relaxed) {
        for h in taskbars() {
            unsafe {
                let _ = ShowWindow(h, SW_SHOWNA);
            }
        }
        if WE_SET_AUTOHIDE.swap(false, Ordering::Relaxed) || noted() {
            // The note stays until it really is off.
            if set_autohide(false) {
                set_note(false);
            }
        }
    }
}

/// Safety net at start-up when the option is off: if a previous run ended without
/// restoring the taskbar (e.g. it was force-closed), show it again.
pub fn ensure_visible() {
    for h in taskbars() {
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_SHOWNA);
            }
        }
    }
    // And auto-hide, if it was ours.
    if noted() && set_autohide(false) {
        set_note(false);
    }
}

/// Hide the taskbar windows again (Windows shows them after Explorer restarts, etc.).
pub fn rehide() {
    if !is_hidden() {
        return;
    }
    for h in taskbars() {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
}
