//! Not Another Dock: a lightweight macOS/GNOME-style dock for Windows.
//!
//! Design for efficiency: the dock does nothing until something happens. Window changes arrive
//! as system events, config changes as file-system notifications, and all animation runs on
//! the system compositor's own thread (the same engine WinUI uses), so idle CPU stays at zero.
//!
//! Structure: one hidden "controller" window receives system-wide notifications (settings file
//! changed, displays changed, apps opened/closed) and fans them out to the dock windows, one per
//! display the user chose. All docks share a single graphics engine.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod apps;
mod audio;
mod config;
mod diagnostics;
mod dock;
mod gfx;
mod health;
mod install;
mod install_ui;
mod update;
mod preview;
mod minanim;
mod premin;
mod media;
mod net;
mod menu;
mod jumplist;
mod tiles;
mod calendar;
mod effects;
mod liquid;
mod mica;
mod widgets;
mod frames;
mod notes;
mod ghost;
mod overflow;
mod quick;
mod morph;
mod motion;
mod power;
mod trayicon;
mod settings;
mod filedrop;
mod folders;
mod setup;
mod status;
mod tray;
mod traymenu;
mod snapshot;
mod startup;
mod taskbar;
mod textedit;

use dock::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const WM_APP_CONFIG_CHANGED: u32 = WM_APP + 1;
/// Another copy was started with --settings: open the settings window.
const WM_APP_OPEN_SETTINGS: u32 = WM_APP + 20;
/// Open the setup screen (first run, Settings' "Run setup again", or --setup from another copy).
const WM_APP_OPEN_SETUP: u32 = WM_APP + 21;
/// A picture of the window in front, taken on another thread, is ready.
const WM_APP_SNAP_READY: u32 = WM_APP + 22;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// "Restart Not Another Dock" was picked: on the way out, start a fresh copy.
pub static RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A smart-hide check is already scheduled (so window moves don't keep postponing it).
static SMART_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Broadcast when Explorer (and so the taskbar) restarts.
static TASKBAR_CREATED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

thread_local! {
    /// A widget frame that came while its dock was busy, per dock window: sent again shortly.
    static FRAME_RETRY: RefCell<std::collections::HashMap<isize, usize>> = RefCell::new(Default::default());
    static DOCKS: RefCell<Vec<Dock>> = const { RefCell::new(Vec::new()) };
    static ENGINE: RefCell<Option<Rc<gfx::Engine>>> = const { RefCell::new(None) };
}

/// Runs `f` on the dock that owns `hwnd`. Returns false if re-entered (e.g. while a menu is open).
fn with_dock(hwnd: HWND, f: impl FnOnce(&mut Dock)) -> bool {
    DOCKS.with(|d| match d.try_borrow_mut() {
        Ok(mut docks) => match docks.iter_mut().find(|d| d.hwnd == hwnd) {
            Some(dock) => {
                f(dock);
                true
            }
            None => false,
        },
        Err(_) => false,
    })
}

fn for_each_dock(mut f: impl FnMut(&mut Dock)) {
    DOCKS.with(|d| {
        if let Ok(mut docks) = d.try_borrow_mut() {
            docks.iter_mut().for_each(&mut f);
        }
    });
}

fn controller() -> HWND {
    HWND(CONTROLLER_HWND.load(Ordering::Relaxed) as *mut _)
}

/// Has the docks look again at which apps are open soon (Not Another Dock's own windows, like
/// Settings, don't raise the window events that usually do it).
pub fn refresh_soon() {
    let c = controller();
    if !c.is_invalid() {
        unsafe {
            let _ = SetTimer(c, TIMER_REFRESH, 120, None);
        }
    }
}

/// Posted to the controller by the minimize-button watcher (from its own thread): the minimize
/// button of the window in WPARAM is held down, and no cover is waiting over it.
pub const WM_APP_PREMIN_PRESSED: u32 = WM_APP + 23;
/// Sent to the controller window: a click on Not Another Dock's own tray icon.
const WM_APP_OWN_TRAY: u32 = WM_APP + 24;
/// Posted to the controller window: open the dock's menu for a click on that icon.
const WM_APP_TRAY_MENU: u32 = WM_APP + 25;
/// Controller timer: put Not Another Dock's own tray icon next to the clock, the first time.
const TIMER_OWN_TRAY: usize = 40;
/// Controller timer: look over the dock's drawing every few seconds (see `health`).
const TIMER_HEALTH: usize = 41;
const HEALTH_EVERY_MS: u32 = 5000;
/// Controller timer: restart to put the drawing right, a moment after trouble was seen.
const TIMER_REPAIR: usize = 42;
/// Online updates: time to ask GitHub, or to switch to a downloaded update (see `update`).
const TIMER_UPDATE: usize = 43;
/// Controller timer: widgets changed while a menu held the docks; tell them once it lets go.
const TIMER_MEDIA: usize = 44;
/// Health checks in a row that found a dock hidden by Windows.
static CLOAKED_CHECKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The dock window seen hidden by Windows on the last health check (0: none).
static CLOAKED_DOCK: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// The restart waiting on `TIMER_REPAIR` is for a dock hidden by Windows: called off if it shows again.
static REPAIR_FOR_CLOAK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The taskbar was shown because no dock worked (see `keep_a_dock`).
static TASKBAR_LENT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How many times we've waited for Windows to list our own tray icon.
static OWN_TRAY_TRIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The minimize button of `hwnd` was just pressed (see `WM_APP_PREMIN_PRESSED`).
pub fn premin_pressed(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(controller(), WM_APP_PREMIN_PRESSED, WPARAM(hwnd.0 as usize), LPARAM(0));
    }
}

/// Takes a picture of the window in front soon (see TIMER_SNAP), instead of at the next round.
pub fn snap_soon() {
    unsafe {
        SetTimer(controller(), TIMER_SNAP, 30, None);
    }
}

pub fn request_window_snapshot(hwnd: HWND) {
    snapshot::capture_soon(hwnd, controller(), WM_APP_SNAP_READY, snapshot::Purpose::Preview);
}

/// The dock is about to minimize `hwnd`: its picture as it is right now, for the effect and the
/// previews (waiting a moment for it; a window that doesn't answer keeps its older picture).
pub fn snapshot_before_minimize(hwnd: HWND) {
    snapshot::capture_before_minimize(hwnd, controller(), WM_APP_SNAP_READY, std::time::Duration::from_millis(250));
}

/// Opens the setup screen once the current message is handled (from Settings).
pub fn open_setup() {
    unsafe {
        let _ = PostMessageW(controller(), WM_APP_OPEN_SETUP, WPARAM(0), LPARAM(0));
    }
}

fn lparam_point(lp: LPARAM) -> (f32, f32) {
    let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
    (x, y)
}

/// Messages for a dock window: mouse input and that dock's own timers.
extern "system" fn dock_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let handled = match msg {
        WM_NCHITTEST => {
            let (x, y) = lparam_point(lp);
            let mut point = POINT { x: x as i32, y: y as i32 };
            let mapped = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut point).as_bool() };
            let transparent = mapped && DOCKS.with(|d| {
                d.try_borrow().ok().is_some_and(|docks| docks.iter().any(|dock| dock.hwnd == hwnd && dock.bounce_region_pass_through(point)))
            });
            if transparent { return LRESULT(HTTRANSPARENT as isize); }
            false
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_point(lp);
            with_dock(hwnd, |d| d.on_mouse_move(x, y))
        }
        // On a widget's edge: the left-right arrows (drag to make it wider or narrower).
        WM_SETCURSOR if crate::dock::grip_cursor() && (lp.0 & 0xFFFF) as u32 == HTCLIENT => {
            unsafe {
                if let Ok(c) = LoadCursorW(None, IDC_SIZEWE) {
                    SetCursor(c);
                }
            }
            return LRESULT(1);
        }
        WM_MOUSELEAVE => {
            // Busy (a menu open, an app starting): check again shortly rather than lose it.
            if !with_dock(hwnd, |d| d.on_mouse_leave()) {
                unsafe {
                    SetTimer(hwnd, crate::dock::TIMER_LEAVE, 50, None);
                }
            }
            true
        }
        crate::dock::WM_APP_WIDGET_FRAME => {
            // Busy (a menu open): this frame keeps the animation going, so it's sent again
            // shortly rather than lost (the frame clock waits for it).
            if !with_dock(hwnd, |d| d.on_flow_frame(wp.0)) {
                FRAME_RETRY.with(|r| r.borrow_mut().insert(hwnd.0 as isize, wp.0));
                unsafe {
                    SetTimer(hwnd, crate::dock::TIMER_FRAME_RETRY, 30, None);
                }
            }
            true
        }
        crate::dock::WM_APP_DROP_LEAVE => {
            if !with_dock(hwnd, |d| d.drop_leave()) {
                unsafe {
                    SetTimer(hwnd, crate::dock::TIMER_DROP_LEAVE, 50, None);
                }
            }
            true
        }
        // Files were recycled or the bin emptied: its picture changes at once (the timer would
        // see it soon too).
        crate::dock::WM_APP_BIN => {
            with_dock(hwnd, |d| d.check_bin());
            true
        }
        crate::liquid::WM_APP_LIQUID => {
            // The pop-ups' copies first: the dock may be busy (a menu of its own is open).
            crate::liquid::on_message(hwnd);
            with_dock(hwnd, |d| d.on_liquid_frame())
        }
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_point(lp);
            with_dock(hwnd, |d| d.on_left_down(x, y))
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_point(lp);
            with_dock(hwnd, |d| d.on_left_up(x, y))
        }
        WM_CAPTURECHANGED => with_dock(hwnd, |d| d.cancel_drag()),
        WM_MBUTTONUP | WM_RBUTTONUP => {
            let (x, y) = lparam_point(lp);
            with_dock(hwnd, |d| d.on_click(x, y, msg))
        }
        WM_MOUSEWHEEL => {
            // Wheel messages carry screen coordinates.
            let mut pt = POINT { x: (lp.0 & 0xFFFF) as u16 as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32 };
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
            }
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16;
            with_dock(hwnd, |d| d.on_wheel(pt.x as f32, pt.y as f32, delta))
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER => {
            let id = wp.0;
            if id != TIMER_REGION {
                unsafe {
                    let _ = KillTimer(hwnd, id);
                }
            }
            match id {
                TIMER_REFRESH => with_dock(hwnd, |d| d.refresh()),
                TIMER_REGION => with_dock(hwnd, |d| d.on_region_timer()),
                crate::dock::TIMER_BOUNCE_REGION => {
                    if !with_dock(hwnd, |d| d.on_bounce_region_timer()) {
                        unsafe { SetTimer(hwnd, id, 32, None); }
                    }
                    true
                }
                TIMER_AUTOHIDE => with_dock(hwnd, |d| d.tuck()),
                TIMER_PREVIEW => with_dock(hwnd, |d| d.on_preview_timer()),
                TIMER_PREVIEW_HIDE => with_dock(hwnd, |d| d.on_preview_hide_timer()),
                TIMER_STATUS => with_dock(hwnd, |d| d.on_status_timer()),
                TIMER_TIP => with_dock(hwnd, |d| d.on_tip_timer()),
                crate::dock::TIMER_FRAME_RETRY => {
                    if let Some(generation) = FRAME_RETRY.with(|r| r.borrow_mut().remove(&(hwnd.0 as isize))) {
                        unsafe {
                            let _ = PostMessageW(hwnd, crate::dock::WM_APP_WIDGET_FRAME, WPARAM(generation), LPARAM(0));
                        }
                    }
                    true
                }
                crate::dock::TIMER_DROP_LEAVE => {
                    unsafe {
                        let _ = PostMessageW(hwnd, crate::dock::WM_APP_DROP_LEAVE, WPARAM(0), LPARAM(0));
                    }
                    true
                }
                TIMER_BIN => {
                    // (Busy, a menu open: look again shortly.)
                    if !with_dock(hwnd, |d| d.check_bin()) {
                        unsafe {
                            SetTimer(hwnd, id, 500, None);
                        }
                    }
                    true
                }
                // While the dock is busy (its menu open), these must not be lost: try again shortly.
                crate::dock::TIMER_LEAVE => {
                    // (Still busy: the next try.)
                    if !with_dock(hwnd, |d| d.on_leave_timer()) {
                        unsafe {
                            SetTimer(hwnd, id, 50, None);
                        }
                    }
                    true
                }
                TIMER_REVEAL | TIMER_STOW => {
                    let done = with_dock(hwnd, |d| if id == TIMER_REVEAL { d.finish_reveal() } else { d.on_stow_timer() });
                    if !done && DOCKS.with(|d| d.try_borrow_mut().is_err()) {
                        unsafe {
                            SetTimer(hwnd, id, 16, None);
                        }
                    }
                    true
                }
                _ => false,
            }
        }
        WM_DPICHANGED => unsafe {
            SetTimer(controller(), TIMER_REBUILD, 400, None);
            false
        },
        _ => false,
    };
    if handled && msg != WM_DPICHANGED {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// Runs  on the dock whose preview popup is hwnd.
fn with_preview_dock(hwnd: HWND, f: impl FnOnce(&mut Dock)) -> bool {
    DOCKS.with(|d| match d.try_borrow_mut() {
        Ok(mut docks) => match docks.iter_mut().find(|d| d.preview.as_ref().is_some_and(|p| p.hwnd == hwnd)) {
            Some(dock) => {
                f(dock);
                true
            }
            None => false,
        },
        Err(_) => false,
    })
}

/// Messages for a window-preview popup.
extern "system" fn preview_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let handled = match msg {
        WM_MOUSEMOVE => {
            let (x, y) = lparam_point(lp);
            with_preview_dock(hwnd, |d| d.on_preview_mouse_move(x, y))
        }
        WM_MOUSELEAVE => with_preview_dock(hwnd, |d| d.on_preview_mouse_leave()),
        WM_LBUTTONUP => {
            let (x, y) = lparam_point(lp);
            with_preview_dock(hwnd, |d| d.on_preview_click(x, y))
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_TIMER => with_preview_dock(hwnd, |d| d.on_preview_window_timer(wp.0)),
        _ => false,
    };
    if handled {
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The minimize-effect window: shows the animation only; never takes the mouse or focus.
extern "system" fn lamp_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            minanim::on_timer(hwnd, wp.0);
            LRESULT(0)
        }
        minanim::WM_APP_LAMP_PRESHOWN => {
            minanim::on_preshown(hwnd);
            LRESULT(0)
        }
        minanim::WM_APP_LAMP_BUILD => {
            minanim::on_build();
            LRESULT(0)
        }
        minanim::WM_APP_LAMP_COMMITTED => {
            minanim::on_committed(hwnd, wp.0);
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Messages for the hidden controller window: things that concern every dock.
extern "system" fn controller_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => {
            let id = wp.0;
            unsafe {
                let _ = KillTimer(hwnd, id);
            }
            if matches!(id, TIMER_CONFIG | TIMER_REBUILD | TIMER_MEDIA) && DOCKS.with(|d| d.try_borrow_mut().is_err()) {
                // The context menu pumps messages while borrowing the docks. Keep this
                // notification pending until the menu releases them.
                unsafe { SetTimer(hwnd, id, 150, None) };
                return LRESULT(0);
            }
            // Nor while an icon or widget is being dragged: the drop is worked out from the dock as
            // it was when the drag began (which app is at which place).
            // A drag whose button is no longer down is left over (its release went missing): it's
            // called off rather than holding reloads back for good.
            if matches!(id, TIMER_CONFIG | TIMER_REBUILD) && !main_button_down() {
                for_each_dock(|d| {
                    if d.dragging() {
                        unsafe {
                            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                        }
                        d.cancel_drag();
                    }
                });
            }
            if matches!(id, TIMER_CONFIG | TIMER_REBUILD) && DOCKS.with(|d| d.try_borrow().is_ok_and(|docks| docks.iter().any(Dock::dragging))) {
                unsafe { SetTimer(hwnd, id, 150, None) };
                return LRESULT(0);
            }
            match id {
                TIMER_REFRESH => for_each_dock(|d| d.refresh()),
                TIMER_MEDIA => unsafe {
                    let _ = KillTimer(hwnd, TIMER_MEDIA);
                    for_each_dock(|d| d.widgets_changed());
                },
                TIMER_CONFIG => {
                    let cfg = config::Config::load().0;
                    if cfg.status_area {
                        tray::start(hwnd, WM_APP_TRAY);
                    } else {
                        tray::stop();
                    }
                    for_each_dock(Dock::reload_config);
                    sync_docks();
                    // Not while it stands in for a dock that doesn't work (see `keep_a_dock`).
                    taskbar::apply(cfg.hide_taskbar && !TASKBAR_LENT.load(Ordering::Relaxed));
                    settings::config_changed();
                    setup::config_changed();
                    // OLED care may have been switched on (or off: one more tick puts it back).
                    unsafe {
                        SetTimer(hwnd, TIMER_OLED, 500, None);
                    }
                }
                TIMER_TASKBAR => taskbar::rehide(),
                TIMER_SNAP => unsafe {
                    let fg = GetForegroundWindow();
                    // Not for full-screen games and videos: reading their picture costs them frames.
                    let mut mi = windows::Win32::Graphics::Gdi::MONITORINFO { cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32, ..Default::default() };
                    let _ = windows::Win32::Graphics::Gdi::GetMonitorInfoW(windows::Win32::Graphics::Gdi::MonitorFromWindow(fg, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST), &mut mi);
                    // A maximized window is no game, even when it fills the screen (the taskbar is
                    // hidden, and browsers draw their own title bar): keep its picture fresh.
                    // Taken every time, even with nobody at the mouse or keyboard: a video or a
                    // progress bar changes by itself. An unchanged picture costs no redraw (the
                    // cover skips identical pixels).
                    if !IsIconic(fg).as_bool() && (IsZoomed(fg).as_bool() || !apps::foreground_is_fullscreen(mi.rcMonitor)) {
                        // With the fresh picture, the minimize cover waits ready over it.
                        // Taken on a thread of its own (see WM_APP_SNAP_READY).
                        snapshot::capture_soon(fg, hwnd, WM_APP_SNAP_READY, snapshot::Purpose::Foreground);
                    } else {
                        minanim::stand_down_all();
                    }
                    // With the magic lamp on, keep the picture fresh: a minimize then starts
                    // straight away instead of waiting on a slow read of the screen.
                    if minanim::enabled() {
                        SetTimer(hwnd, TIMER_SNAP, 2000, None);
                    }
                },
                TIMER_OLED => unsafe {
                    // How long since the last mouse or keyboard input.
                    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
                    use windows::Win32::System::SystemInformation::GetTickCount;
                    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
                    let idle = if GetLastInputInfo(&mut li).as_bool() { GetTickCount().wrapping_sub(li.dwTime) } else { 0 };
                    // While a dock is busy (its menu is open), try again on the next tick: the
                    // docks couldn't be asked whether they still need it.
                    let mut needed = DOCKS.with(|d| d.try_borrow_mut().is_err());
                    for_each_dock(|d| {
                        d.oled_tick(idle);
                        needed |= d.oled_active();
                    });
                    // Only while a dock uses it (a settings change starts it again).
                    if needed {
                        SetTimer(hwnd, TIMER_OLED, 500, None);
                    }
                },
                TIMER_HEALTH => unsafe {
                    check_health();
                    SetTimer(hwnd, TIMER_HEALTH, HEALTH_EVERY_MS, None);
                },
                TIMER_UPDATE if !cfg!(feature = "store") => unsafe {
                    update::tick();
                    SetTimer(hwnd, TIMER_UPDATE, update::tick_every_ms(), None);
                },
                TIMER_REPAIR => unsafe {
                    if DOCKS.with(|d| d.try_borrow_mut().is_err()) {
                        // A menu is open: once it closes.
                        SetTimer(hwnd, TIMER_REPAIR, 1000, None);
                    } else if REPAIR_FOR_CLOAK.swap(false, Ordering::Relaxed) && cloaked_dock().is_none() {
                        health::log("the dock is showing again: not restarting");
                    } else if health::may_repair() {
                        health::log("restarting to put the dock right");
                        RESTART.store(true, Ordering::Relaxed);
                        PostQuitMessage(0);
                    }
                },
                TIMER_SYNC => sync_docks(),
                TIMER_REBUILD => {
                    sync_docks();
                    for_each_dock(|d| d.rebuild());
                }
                TIMER_SMART => {
                    SMART_PENDING.store(false, Ordering::Relaxed);
                    for_each_dock(|d| d.update_smart_hide());
                }
                TIMER_OWN_TRAY => {
                    // Once Windows has listed the new icon, show it next to the clock (only the
                    // first time: after that it stays where you put it).
                    if tray::promote_own(trayicon::UID) {
                        config::write_if_changed(&config::config_dir().join("tray-icon-placed"), "");
                    } else if OWN_TRAY_TRIES.fetch_add(1, Ordering::Relaxed) < 20 {
                        unsafe {
                            SetTimer(hwnd, TIMER_OWN_TRAY, 1500, None);
                        }
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_CONFIG_CHANGED => unsafe {
            SetTimer(hwnd, TIMER_CONFIG, 250, None);
            LRESULT(0)
        },
        WM_APP_TRAY => {
            overflow::refresh();
            for_each_dock(|d| d.redraw_status());
            LRESULT(0)
        }
        WM_APP_OPEN_SETTINGS => {
            if let Some(engine) = ENGINE.with(|e| e.borrow().clone()) {
                settings::open(&engine);
            }
            LRESULT(0)
        }
        WM_APP_OWN_TRAY => {
            if trayicon::clicked(lp) {
                // Posted: when the icon sits in the dock's own clock-and-tray area, this arrives
                // while the dock is still handling the click and can't open a menu yet.
                unsafe {
                    let _ = PostMessageW(hwnd, WM_APP_TRAY_MENU, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_APP_TRAY_MENU => {
            // The dock's own menu, on the dock of the display the mouse is on.
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
            }
            DOCKS.with(|d| {
                if let Ok(mut docks) = d.try_borrow_mut() {
                    // No drag carries on under the menu (see `Dock::on_click`).
                    if docks.iter().any(Dock::dragging) {
                        unsafe {
                            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                        }
                        docks.iter_mut().for_each(Dock::cancel_drag);
                    }
                    let i = docks.iter().position(|d| d.on_display(pt)).unwrap_or(0);
                    if let Some(dock) = docks.get_mut(i) {
                        dock.tray_menu();
                    }
                }
            });
            LRESULT(0)
        }
        WM_ENDSESSION if wp.0 != 0 => {
            // Signing out or shutting down (the power button can do it): Windows ends the dock
            // without its usual way out, so give the taskbar back now.
            taskbar::apply(false);
            LRESULT(0)
        }
        WM_APP_OPEN_SETUP => {
            if let Some(engine) = ENGINE.with(|e| e.borrow().clone()) {
                setup::open(&engine);
            }
            LRESULT(0)
        }
        WM_APP_SNAP_READY => {
            while let Some((w, purpose, got)) = snapshot::take_ready() {
                let foreground = unsafe { GetForegroundWindow() } == w;
                let for_cover = purpose == snapshot::Purpose::PreMinimize
                    || (purpose == snapshot::Purpose::Foreground && foreground);
                if for_cover {
                    if let Some(engine) = ENGINE.with(|e| e.borrow().clone()).filter(|_| got) {
                        minanim::stand_by(&engine, w);
                    } else {
                        minanim::stand_down(w, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_PREMIN_PRESSED => {
            // A minimize button is held down on a window with no cover waiting (it wasn't the
            // window in front: a click on another window, a recorder's toolbar, a menu had the
            // focus). Take its picture and build the cover now, while the button is still down:
            // otherwise the window would start to go, Windows' own fade showing, before a cover
            // could be built.
            let w = HWND(wp.0 as *mut _);
            if minanim::enabled() && unsafe { IsWindow(w).as_bool() && !IsIconic(w).as_bool() } {
                snapshot::capture_soon(w, hwnd, WM_APP_SNAP_READY, snapshot::Purpose::PreMinimize);
            }
            LRESULT(0)
        }
        diagnostics::WM_APP_DELIVERY => {
            settings::diagnostics_changed();
            LRESULT(0)
        }
        update::WM_APP_UPDATE => {
            // Settings shows where updates stand.
            settings::config_changed();
            LRESULT(0)
        }
        install::WM_APP_QUIT => unsafe {
            // A newer copy is being installed, or Not Another Dock uninstalled: end the usual way
            // (the taskbar comes back).
            PostQuitMessage(0);
            LRESULT(0)
        },
        WM_APP_SYNC_DOCKS => {
            sync_docks();
            LRESULT(0)
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => unsafe {
            SetTimer(hwnd, TIMER_REBUILD, 400, None);
            DefWindowProcW(hwnd, msg, wp, lp)
        },
        media::WM_APP_MEDIA => {
            // The song, or play/pause, changed (or the app playing it).
            if DOCKS.with(|d| d.try_borrow_mut().is_err()) {
                // A menu holds the docks: tell them once it lets go.
                unsafe { SetTimer(hwnd, TIMER_MEDIA, 150, None) };
            } else {
                for_each_dock(|d| d.widgets_changed());
            }
            LRESULT(0)
        }
        startup::WM_APP_STARTUP_CHANGED => {
            // Starting with Windows was changed (or couldn't be): show how it is now.
            settings::config_changed();
            setup::config_changed();
            LRESULT(0)
        }
        _ if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::Relaxed) => unsafe {
            // Explorer restarted and brought a fresh taskbar: hide it again once it's settled.
            SetTimer(hwnd, TIMER_TASKBAR, 500, None);
            // And put Not Another Dock's own icon back in its tray.
            trayicon::add(hwnd, WM_APP_OWN_TRAY);
            LRESULT(0)
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

const CLOAK_TROUBLE: &str = "the dock window stayed hidden by Windows";

/// The dock window (on any display) that Windows is hiding although it should show, if any.
/// `None` too while the docks are busy (a menu open).
fn cloaked_dock() -> Option<isize> {
    DOCKS.with(|d| d.try_borrow().ok().and_then(|docks| docks.iter().find(|d| d.cloaked()).map(|d| d.hwnd.0 as isize)))
}

/// Looks for signs that Windows broke the dock's drawing (see `health`), and if there are,
/// restarts the dock a moment later.
fn check_health() {
    if let Some(e) = ENGINE.with(|e| e.borrow().as_ref().and_then(|e| e.lost())) {
        health::want_repair(&format!("graphics device lost ({:#010x})", e.code().0 as u32));
    }
    if let Some(e) = liquid::lost() {
        health::want_repair(&format!("liquid glass graphics device lost ({:#010x})", e.code().0 as u32));
    }
    if health::dwm_restarted() {
        health::want_repair("the desktop compositor (DWM) restarted");
    }
    // The same dock window hidden by Windows on three looks in a row (not just a moment, as in
    // Task View).
    if DOCKS.with(|d| d.try_borrow().is_ok()) {
        let now = cloaked_dock().unwrap_or(0);
        let before = CLOAKED_DOCK.swap(now, Ordering::Relaxed);
        let n = if now != 0 && now == before { CLOAKED_CHECKS.fetch_add(1, Ordering::Relaxed) + 1 } else { 0 };
        if n == 0 {
            CLOAKED_CHECKS.store(0, Ordering::Relaxed);
        }
        if n >= 2 {
            CLOAKED_CHECKS.store(0, Ordering::Relaxed);
            health::want_repair(CLOAK_TROUBLE);
        }
    }
    // Liquid glass whose screen copy couldn't start again (Windows refused it for a moment):
    // try again.
    for_each_dock(|d| d.sync_liquid());
    keep_a_dock();
    if let Some(reason) = health::take_wanted() {
        REPAIR_FOR_CLOAK.store(reason == CLOAK_TROUBLE, Ordering::Relaxed);
        // A moment to let Windows settle (a driver or the compositor coming back).
        unsafe {
            SetTimer(controller(), TIMER_REPAIR, 3000, None);
        }
    }
}

/// No dock works (its window couldn't draw, say, while Windows was recovering): give the
/// taskbar back meanwhile, and try again. Once a dock works again (made here, or by a rebuild
/// after a display change), the taskbar goes back to what the settings say.
fn keep_a_dock() {
    if dock_works() == Some(true) {
        settle_taskbar();
        return;
    }
    if dock_works().is_none() {
        return;
    }
    let (cfg, _) = config::Config::load();
    if wanted_displays(&cfg, &list_displays()).is_empty() {
        return;
    }
    if taskbar::is_hidden() {
        health::log("no working dock: showing the taskbar until there is one");
        taskbar::apply(false);
        TASKBAR_LENT.store(true, Ordering::Relaxed);
    }
    if ENGINE.with(|e| e.borrow().as_ref().is_some_and(|e| e.lost().is_some())) {
        // Nothing can be drawn with a lost device: only a restart helps (see `check_health`).
        return;
    }
    // Try again: a dock that couldn't draw builds itself again, a missing one is made.
    for_each_dock(|d| {
        if !d.usable() {
            d.rebuild();
        }
    });
    sync_docks();
    if dock_works() == Some(true) {
        settle_taskbar();
    }
}

/// Whether any dock works (`None` while the docks are busy: a menu open). None does while the
/// drawing device is lost, however they were built (until a restart, which may be held back).
fn dock_works() -> Option<bool> {
    let lost = ENGINE.with(|e| e.borrow().as_ref().is_some_and(|e| e.lost().is_some()));
    DOCKS.with(|d| d.try_borrow().ok().map(|d| !lost && d.iter().any(|d| d.usable())))
}

/// The taskbar was shown while no dock worked: a dock works again, so hide it again if the
/// settings ask for that.
fn settle_taskbar() {
    if TASKBAR_LENT.swap(false, Ordering::Relaxed) {
        health::log("dock working again");
        if config::Config::load().0.hide_taskbar {
            taskbar::apply(true);
        }
    }
}

/// Makes sure there is exactly one dock on each display the settings ask for.
fn sync_docks() {
    let (cfg, _) = config::Config::load();
    let displays = list_displays();
    let wanted: Vec<HMONITOR> = wanted_displays(&cfg, &displays);
    let Some(engine) = ENGINE.with(|e| e.borrow().clone()) else { return };
    DOCKS.with(|d| {
        let Ok(mut docks) = d.try_borrow_mut() else {
            // Busy (a menu open, which now stays open while settings change): try again in a
            // moment. Not by posting straight back: posted messages come before the mouse, so
            // that would shut out the clicks that close the menu.
            unsafe {
                SetTimer(controller(), TIMER_SYNC, 150, None);
            }
            return;
        };
        docks.retain(|dock| {
            let keep = wanted.contains(&dock.hmon);
            if !keep {
                dock::forget_icon_spots(dock.hwnd);
                unsafe {
                    crate::widgets::forget_dock(dock.hwnd.0 as isize);
                    filedrop::unregister(dock.hwnd);
                    let _ = DestroyWindow(dock.hwnd);
                }
            }
            keep
        });
        for mon in wanted {
            if docks.iter().any(|d| d.hmon == mon) {
                continue;
            }
            if let Some(dock) = create_dock(&engine, mon) {
                docks.push(dock);
            }
        }
    });
}

fn create_dock(engine: &Rc<gfx::Engine>, mon: HMONITOR) -> Option<Dock> {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            w!("HarborDockWindow"),
            w!("Not Another Dock"),
            WS_POPUP,
            0,
            0,
            100,
            100,
            None,
            None,
            HINSTANCE(instance.0),
            None,
        )
        .ok()?;
        // Let the compositor blur what's behind the dock (acrylic / frosted glass).
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
        let no_round = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as *const _, 4);
        let gfx = gfx::Gfx::new(engine, hwnd).inspect_err(|e| health::log(&format!("dock window couldn't draw: {}", e.message())));
        let Ok(gfx) = gfx else {
            let _ = DestroyWindow(hwnd);
            return None;
        };
        let dock = Dock::new(hwnd, gfx, mon);
        // Files, shortcuts and apps can be dragged onto it (to pin them, or into the Recycle Bin).
        filedrop::register(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        Some(dock)
    }
}

/// System notifications about windows opening, closing, hiding, gaining focus...
/// We only schedule a (debounced) refresh here: no work happens per event.
unsafe extern "system" fn win_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    unsafe {
        if event == EVENT_OBJECT_SHOW && taskbar::is_hidden() && taskbar::is_taskbar(hwnd) {
            // Windows brought the taskbar back (e.g. Win key): hide it again right away.
            SetTimer(controller(), TIMER_TASKBAR, 30, None);
            return;
        }
        if event == EVENT_OBJECT_HIDE || event == EVENT_OBJECT_DESTROY || event == EVENT_OBJECT_CLOAKED {
            // A minimize cover waiting over it would be wrong now.
            minanim::stand_down(hwnd, false);
        }
        if event == EVENT_OBJECT_LOCATIONCHANGE {
            // A window moved or resized (also maximize/restore). Check smart hide at most
            // every 100 ms, so it keeps up while a window is being dragged.
            if hwnd.is_invalid() || GetAncestor(hwnd, GA_ROOT) != hwnd {
                return;
            }
            minanim::stand_down(hwnd, true);
            // Maximized or un-maximized (no effect plays: see `minanim::on_moved`).
            if minanim::on_moved(hwnd) {
                // A fresh picture of its new look, for its minimize.
                SetTimer(controller(), TIMER_SNAP, 450, None);
            }
            if !SMART_PENDING.swap(true, Ordering::Relaxed) {
                SetTimer(controller(), TIMER_SMART, 100, None);
            }
            return;
        }
        if event == EVENT_SYSTEM_MINIMIZESTART {
            // Pour it into its dock icon (the magic lamp), from the picture the dock keeps fresh:
            // some apps vanish within milliseconds, so the effect has to be up at once.
            let spot = (dock::icon_spot(hwnd), ENGINE.with(|e| e.borrow().clone()));
            let played = match &spot {
                (Some(r), Some(engine)) => minanim::play(engine, hwnd, *r, false),
                _ => false,
            };
            if !played {
                // Keep a picture for the preview when the window is still drawable. Start any
                // fallback animation from its previous frame without waiting on the target app.
                request_window_snapshot(hwnd);
                if let (Some(r), Some(engine)) = spot {
                    minanim::play(&engine, hwnd, r, true);
                }
            }
            snapshot::minimized(hwnd);
        }
        if event == EVENT_SYSTEM_FOREGROUND {
            // Once it has settled in front, save how it looks for minimized-window previews.
            SetTimer(controller(), TIMER_SNAP, 700, None);
        }
        if event != EVENT_OBJECT_DESTROY && event != EVENT_SYSTEM_FOREGROUND {
            if hwnd.is_invalid() || GetAncestor(hwnd, GA_ROOT) != hwnd {
                return;
            }
        }
        let c = controller();
        if !c.is_invalid() {
            SetTimer(c, TIMER_REFRESH, 120, None);
        }
    }
}

/// Watches the settings folder so edits to config.json apply instantly.
fn watch_config(hwnd_raw: isize) {
    std::thread::spawn(move || unsafe {
        let dir = config::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        let Ok(handle) = FindFirstChangeNotificationW(&HSTRING::from(dir.as_os_str()), false, FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_FILE_NAME) else {
            return;
        };
        loop {
            if WaitForSingleObject(handle, INFINITE) != WAIT_OBJECT_0 {
                break;
            }
            let _ = PostMessageW(HWND(hwnd_raw as *mut _), WM_APP_CONFIG_CHANGED, WPARAM(0), LPARAM(0));
            if FindNextChangeNotification(handle).is_err() {
                break;
            }
        }
    });
}

fn fatal(msg: &str) -> ! {
    unsafe {
        MessageBoxW(HWND::default(), &HSTRING::from(msg), w!("Not Another Dock"), MB_ICONERROR);
    }
    std::process::exit(1);
}

fn main() {
    unsafe {
        if !cfg!(feature = "store") {
            // The standalone build manages its own installer and sign-in service.
            if let Some(code) = startup::handle_start() {
                std::process::exit(code);
            }
            if !install::handle_start() {
                return;
            }
        }
        // One copy of the app at a time.
        let _mutex = CreateMutexW(None, true, w!("HarborDock.SingleInstance"));
        let want_settings = std::env::args().any(|a| a.eq_ignore_ascii_case("--settings"));
        let want_setup = std::env::args().any(|a| a.eq_ignore_ascii_case("--setup"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Already running: "HarborDock.exe --settings" opens that copy's settings window.
            if want_settings {
                if let Ok(ctl) = FindWindowW(w!("HarborDockController"), None) {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let _ = PostMessageW(ctl, WM_APP_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
                }
            }
            if want_setup {
                if let Ok(ctl) = FindWindowW(w!("HarborDockController"), None) {
                    let _ = AllowSetForegroundWindow(ASFW_ANY);
                    let _ = PostMessageW(ctl, WM_APP_OPEN_SETUP, WPARAM(0), LPARAM(0));
                }
            }
            return;
        }
        // Started at sign-in: loaded now, shown as soon as Explorer's taskbar is there.
        startup::wait_for_shell();
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if !cfg!(feature = "store") {
            dock::register_app();
        }

        let instance = GetModuleHandleW(None).unwrap_or_default();
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(dock_wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockWindow"),
            hCursor: cursor,
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(controller_wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockController"),
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(preview_wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockPreview"),
            hCursor: cursor,
            ..Default::default()
        });
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(lamp_wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockLamp"),
            ..Default::default()
        });
        // Hidden top-level window: receives display/setting broadcasts that message-only windows miss.
        let ctl = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("HarborDockController"),
            w!("Not Another Dock Controller"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            HINSTANCE(instance.0),
            None,
        )
        .unwrap_or_else(|e| fatal(&format!("Could not start Not Another Dock.\n\n{e}")));
        CONTROLLER_HWND.store(ctl.0 as isize, Ordering::Relaxed);
        media::start(ctl);

        let engine = gfx::Engine::new().unwrap_or_else(|e| fatal(&format!("Graphics setup failed.\n\n{e}")));
        minanim::prepare(&engine);
        let cfg = config::Config::load().0;
        minanim::set_enabled(cfg.lamp());
        minanim::set_genie(cfg.lamp_style.trim().eq_ignore_ascii_case("genie"));
        ENGINE.with(|e| *e.borrow_mut() = Some(engine));
        let (cfg, _) = config::Config::load(); // creates the settings file on first run
        if cfg.hide_taskbar {
            taskbar::apply(true);
        } else {
            taskbar::ensure_visible();
        }
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        SetTimer(ctl, TIMER_OLED, 500, None);
        if cfg.status_area {
            // Show the tray icons in the dock: apps now tell the dock about them too.
            tray::start(ctl, WM_APP_TRAY);
        }
        // The apps' jump lists, read ahead in the background for the dock's menus.
        jumplist::warm();
        // Not Another Dock's own tray icon: click it for Settings.
        trayicon::add(ctl, WM_APP_OWN_TRAY);
        if !config::config_dir().join("tray-icon-placed").exists() {
            SetTimer(ctl, TIMER_OWN_TRAY, 1500, None);
        }
        // Keep a fresh picture of the window in front from the start (not only once another
        // window comes to the front): the magic lamp starts from it.
        SetTimer(ctl, TIMER_SNAP, 700, None);
        sync_docks();
        // No dock could be made: not without a taskbar too (and try again).
        keep_a_dock();
        health::log(&format!("Not Another Dock {} started", env!("CARGO_PKG_VERSION")));
        // Remember which compositor is running now, then check every few seconds.
        let _ = health::dwm_restarted();
        SetTimer(ctl, TIMER_HEALTH, HEALTH_EVERY_MS, None);
        if !cfg!(feature = "store") {
            update::init(ctl);
            SetTimer(ctl, TIMER_UPDATE, update::tick_every_ms(), None);
        }
        if !cfg!(feature = "store") && std::env::var("HARBOR_TEST_REPAIR").is_ok_and(|v| v == "1") {
            // For checking the self-restart: act as if the drawing broke.
            health::want_repair("test (HARBOR_TEST_REPAIR=1)");
        }
        if want_settings {
            let _ = PostMessageW(ctl, WM_APP_OPEN_SETTINGS, WPARAM(0), LPARAM(0));
        }
        // The first time Not Another Dock starts: a short guide to set it up.
        if want_setup || !setup::done() {
            let _ = PostMessageW(ctl, WM_APP_OPEN_SETUP, WPARAM(0), LPARAM(0));
        }

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZESTART),
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        ];
        for (lo, hi) in ranges {
            SetWinEventHook(lo, hi, None, Some(win_event), 0, 0, flags);
        }
        watch_config(ctl.0 as isize);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        trayicon::remove(ctl);
        DOCKS.with(|d| d.borrow_mut().clear());
        tray::stop();
        // Always give the taskbar back on the way out.
        taskbar::apply(false);
        minanim::release_windows_animation();
        if RESTART.load(Ordering::Relaxed) {
            // Let go of the one-copy lock first, so the new copy doesn't think we're still running.
            if let Ok(m) = &_mutex {
                let _ = ReleaseMutex(*m);
                let _ = CloseHandle(*m);
            }
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).spawn();
            }
        }
        // Then just end: tearing down the glass panels after the graphics engine has gone
        // makes Windows fault on the way out.
        let _ = windows::Win32::System::Threading::TerminateProcess(windows::Win32::System::Threading::GetCurrentProcess(), 0);
    }
}

/// The main mouse button (left, or right with the buttons swapped) is held down right now.
fn main_button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
    // GetAsyncKeyState reads the physical buttons.
    let key = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { VK_RBUTTON } else { VK_LBUTTON };
    (unsafe { GetAsyncKeyState(key.0 as i32) }) < 0
}
