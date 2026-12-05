//! Windows' own panels, opened from the dock: Quick Settings (Wi-Fi, Bluetooth, volume…) and
//! the notification centre with the calendar.
//!
//! Windows places them at the right edge of the screen, where its taskbar keeps the clock, and
//! only closes them by itself when the taskbar opened them. So the dock moves each panel to sit
//! above the icon you clicked, and closes it when you click anywhere else (or the icon again).

use std::cell::{Cell, RefCell};
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Panel {
    QuickSettings,
    Notifications,
}

impl Panel {
    fn uri(self) -> &'static str {
        match self {
            Panel::QuickSettings => "ms-actioncenter:controlcenter/&showFooter=true",
            Panel::Notifications => "ms-actioncenter:",
        }
    }

    fn window(self) -> Option<HWND> {
        unsafe {
            match self {
                Panel::QuickSettings => FindWindowW(w!("ControlCenterWindow"), None),
                Panel::Notifications => FindWindowW(w!("Windows.UI.Core.CoreWindow"), w!("Notification Center")),
            }
            .ok()
            .filter(|h| !h.is_invalid())
        }
    }

    /// Is the panel on screen?
    pub fn is_open(self) -> bool {
        self.window().is_some_and(shown)
    }
}

fn shown(h: HWND) -> bool {
    unsafe {
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
        IsWindowVisible(h).as_bool() && cloaked == 0
    }
}

/// The panel we opened and are looking after.
struct Open {
    panel: Panel,
    /// The dock icon it belongs to (screen pixels); clicks there are the icon's, not "elsewhere".
    zone: RECT,
    /// Top of the dock's glass: the panel sits just above it.
    dock_top: i32,
    started: Instant,
    /// When it first showed up.
    seen_at: Option<Instant>,
    focused: bool,
    /// Checks have slowed down (it's settled).
    slow: bool,
}

/// How long the notification centre's own slide-in from the right takes (seconds); it happens
/// below the screen, out of sight.
const SLIDE_IN: f32 = 0.24;
/// Then it rises from the dock for this long.
const RISE: f32 = 0.26;

thread_local! {
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
    static TIMER: Cell<usize> = const { Cell::new(0) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
    /// A click elsewhere asked for this panel to close.
    static CLOSE_SOON: Cell<Option<Panel>> = const { Cell::new(None) };
}

/// Opens a panel above `zone` (or closes it if it's already open: clicking the icon again).
pub fn open(panel: Panel, zone: RECT, dock_top: i32) {
    if panel.is_open() {
        close(panel);
        return;
    }
    unsafe {
        // Let Windows' panel come to the front and take the keyboard.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    crate::status::open(panel.uri());
    OPEN.with(|o| *o.borrow_mut() = Some(Open { panel, zone, dock_top, started: Instant::now(), seen_at: None, focused: false, slow: false }));
    set_timer(16);
    hook(true);
}

/// Closes a panel the way pressing Esc in it would.
pub fn close(panel: Panel) {
    if let Some(h) = panel.window().filter(|&h| shown(h)) {
        unsafe {
            // The panel's keyboard input arrives through a window nested inside it; tell them all.
            let mut targets = vec![h];
            unsafe extern "system" fn collect(c: HWND, lp: LPARAM) -> BOOL {
                unsafe { (*(lp.0 as *mut Vec<HWND>)).push(c) };
                TRUE
            }
            let _ = EnumChildWindows(h, Some(collect), LPARAM(&mut targets as *mut _ as isize));
            for t in targets {
                let _ = PostMessageW(t, WM_KEYDOWN, WPARAM(0x1B), LPARAM(0x0001_0001));
                let _ = PostMessageW(t, WM_KEYUP, WPARAM(0x1B), LPARAM(0xC001_0001u32 as isize));
            }
            // The notification centre ignores posted keys. When it has the keyboard, a real Esc
            // press goes to it and nowhere else.
            // Otherwise Win+N, Windows' own shortcut to open and close it.
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let key = |vk, up: bool| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() },
                },
            };
            let size = std::mem::size_of::<INPUT>() as i32;
            if GetForegroundWindow() == h {
                SendInput(&[key(VK_ESCAPE, false), key(VK_ESCAPE, true)], size);
            } else if panel == Panel::Notifications {
                let n = VIRTUAL_KEY(b'N' as u16);
                SendInput(&[key(VK_LWIN, false), key(n, false), key(n, true), key(VK_LWIN, true)], size);
            }
        }
    }
    if OPEN.with(|o| o.borrow().as_ref().is_some_and(|o| o.panel == panel)) {
        stop();
    }
}

fn stop() {
    OPEN.with(|o| *o.borrow_mut() = None);
    let t = TIMER.with(|t| t.replace(0));
    if t != 0 {
        unsafe {
            let _ = KillTimer(None, t);
        }
    }
    hook(false);
}

fn set_timer(ms: u32) {
    let old = TIMER.with(|t| t.get());
    unsafe {
        if old != 0 {
            let _ = KillTimer(None, old);
        }
        let id = SetTimer(None, 0, ms, Some(tick));
        TIMER.with(|t| t.set(id));
    }
}

/// Places the panel centred above its icon, just above the dock, inside the screen.
fn place(h: HWND, o: &Open) {
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_err() {
            return;
        }
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromRect(&o.zone, MONITOR_DEFAULTTONEAREST), &mut mi);
        let screen = mi.rcMonitor;
        let s = GetDpiForWindow(h).max(96) as f32 / 96.0;
        let w = r.right - r.left;
        let centre = (o.zone.left + o.zone.right) / 2;
        let x = (centre - w / 2).clamp(screen.left, (screen.right - w).max(screen.left));
        let full = screen.bottom - screen.top;
        let (y, height) = match o.panel {
            // Quick Settings lays itself out for the screen minus a taskbar (48 px), whatever its
            // window's size, so the window keeps that height and moves up instead: its drawing
            // stops ~14 px above the window's bottom, and should end 10 px above the dock.
            Panel::QuickSettings => {
                let height = full - (48.0 * s) as i32;
                let bottom = o.dock_top - (10.0 * s) as i32 + (14.4 * s) as i32;
                (bottom - height, height)
            }
            // The notification centre fills the whole screen's height. It slides in from the
            // screen's right edge by itself; that happens out of sight below the screen, then it
            // rises from the dock into place.
            Panel::Notifications => {
                let since = o.seen_at.map_or(0.0, |t| t.elapsed().as_secs_f32());
                let rise = ((since - SLIDE_IN) / RISE).clamp(0.0, 1.0);
                let ease = 1.0 - (1.0 - rise).powi(3);
                let hidden = screen.bottom - screen.top;
                (screen.top + ((1.0 - ease) * hidden as f32).round() as i32, full)
            }
        };
        if r.left != x || r.top != y || r.bottom - r.top != height {
            let _ = SetWindowPos(h, None, x, y, w, height, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

unsafe extern "system" fn tick(_: HWND, _: u32, _: usize, _: u32) {
    let mut done = false;
    let mut slow = false;
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let Some(op) = o.as_mut() else {
            done = true;
            return;
        };
        match op.panel.window().filter(|&h| shown(h)) {
            Some(h) => {
                op.seen_at.get_or_insert_with(Instant::now);
                place(h, op);
                if !op.focused {
                    // With the keyboard, the panel also closes itself on Esc or a click elsewhere.
                    op.focused = true;
                    unsafe {
                        let _ = SetForegroundWindow(h);
                    }
                }
                if !op.slow && op.seen_at.is_some_and(|t| t.elapsed().as_secs_f32() > SLIDE_IN + RISE + 0.3) {
                    op.slow = true;
                    slow = true;
                }
            }
            // Closed (Esc, a choice in it, Windows' own light dismiss) or it never appeared.
            None => done = op.seen_at.is_some() || op.started.elapsed().as_secs() >= 3,
        }
    });
    if done {
        stop();
    } else if slow {
        // Settled: keep an eye on it (it may grow, e.g. a notification expands) less often.
        set_timer(150);
    }
}

fn hook(on: bool) {
    unsafe {
        let old = HOOK.with(|h| h.get());
        if on && old == 0 {
            let module = GetModuleHandleW(None).unwrap_or_default();
            if let Ok(h) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), HINSTANCE(module.0), 0) {
                HOOK.with(|c| c.set(h.0 as isize));
            }
        } else if !on && old != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(old as *mut _));
            HOOK.with(|c| c.set(0));
        }
    }
}

/// Every mouse button press anywhere while a panel is open: outside the panel and its dock
/// icon, close the panel (after the hook returns; hooks must be quick).
unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
            let info = &*(lp.0 as *const MSLLHOOKSTRUCT);
            let pt = info.pt;
            let target = OPEN.with(|o| o.borrow().as_ref().map(|o| (o.panel, o.zone)));
            if let Some((panel, zone)) = target {
                let in_zone = pt.x >= zone.left && pt.x < zone.right && pt.y >= zone.top && pt.y < zone.bottom;
                let root = GetAncestor(WindowFromPoint(pt), GA_ROOT);
                let in_panel = panel.window().is_some_and(|h| h == root);
                if !in_zone && !in_panel {
                    CLOSE_SOON.with(|c| c.set(Some(panel)));
                    SetTimer(None, 0, 1, Some(close_soon));
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

unsafe extern "system" fn close_soon(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    if let Some(p) = CLOSE_SOON.with(|c| c.take()) {
        close(p);
    }
}
