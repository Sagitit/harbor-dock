//! The "magic lamp" minimize effect (as in Compiz and macOS's genie): a minimizing window
//! narrows into a funnel and pours into its app's dock icon; restoring plays it backwards.
//!
//! How: the dock keeps a recent picture of the window, cuts it into thin horizontal strips the
//! moment it minimizes, and lets the compositor move them. Windows' own minimize animation is
//! switched off for a moment around each minimize the dock sees coming (it would play on top,
//! and can't be switched off per window); see `quiet_windows_animation`.
//! Each strip's path is worked out up front from one progress value P (0 = window, 1 = inside the icon) and handed over as keyframes:
//!   - first the window bends: rows near the icon narrow towards the icon's width,
//!   - then it slides down into the icon, each row narrowing more the closer it gets.

use crate::gfx::{Engine, Gfx, ms, v2, v3};
use crate::snapshot;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Strips are about this many pixels tall: thinner = smoother curve.
const STRIP_PX: f32 = 3.0;
const MAX_STRIPS: usize = 360;
/// Length of the whole effect.
fn duration_ms() -> u32 {
    crate::motion::ms(if genie() { 480 } else { 300 }, crate::motion::Kind::Lamp)
}
/// Share of the effect spent bending before the slide starts.
const BEND: f32 = 0.35;
/// Share of the way down (window top to icon) before the sides start curving in.
const NECK_FROM: f32 = 0.3;
/// After a restore: how long the effect's last frame takes to fade into the real window.
fn handoff_ms() -> u32 {
    crate::motion::ms(110, crate::motion::Kind::Lamp)
}
/// How long the effect's last frame stays fully over a restored window before it fades: some
/// apps (Steam and other web-based ones) show black for a moment while they redraw.
fn hold_ms() -> u32 {
    crate::motion::ms(140, crate::motion::Kind::Lamp)
}
const TIMER_DONE: usize = 1;
const TIMER_HIDE: usize = 2;
/// A restore under the backdrop: bring the window back now (the cover is on the screen).
const TIMER_EARLY: usize = 3;
/// A restore under the backdrop: take a new picture of the window for the effect.
const TIMER_FRESH: usize = 4;
/// A minimize the dock asked for, held back until its cover is on the screen.
const TIMER_MINIMIZE: usize = 5;
/// How long that takes, at most (two screen refreshes, with room to spare).
const MINIMIZE_AFTER_MS: u32 = 40;
/// A cover shown on a minimize-button click, checked: did the window go?
const TIMER_UNSHOW: usize = 6;
const UNSHOW_MS: u32 = 300;
/// How long after the window is back new pictures of it are still taken (the effect is
/// mostly opened out by then).
const FRESH_FOR_MS: u128 = 340;
/// The drop shadow drawn under the window during the effect: Windows 11's own (an active
/// window's), measured off the screen, so nothing changes when the window takes over from the
/// effect or hands over to it. It's two blurred boxes a little inside the window's edges: a
/// near one all round, and a softer far one that falls lower. Sizes in pixels at 100% scale.
const SHADOW_INSET: f32 = 7.6;
const SHADOW_NEAR_BLUR: f32 = 16.7;
const SHADOW_FAR_BLUR: f32 = 21.6;
const SHADOW_FAR_DROP: f32 = 38.7;
/// How dark the near and far boxes are: dark-mode windows get a darker shadow.
const SHADOW_LIGHT: (f32, f32) = (0.327, 0.253);
const SHADOW_DARK: (f32, f32) = (0.795, 0.51);
/// Windows' thin border line along a window's edge (the picture of the window doesn't have
/// it): a see-through grey, this much of it over whatever is behind the window (its shadow,
/// the wallpaper), not over the window itself. Measured the same on light and dark windows.
const BORDER_ALPHA: f32 = 0.43;
const BORDER_GREY: f32 = 116.0;

/// How far a window's shadow reaches past its edges (screen pixels, with a little room).
fn shadow_reach(win: RECT) -> i32 {
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let (mut dx, mut dy) = (96u32, 96u32);
    unsafe {
        let _ = GetDpiForMonitor(MonitorFromRect(&win, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    }
    let s = dx.max(96) as f32 / 96.0;
    ((SHADOW_FAR_DROP + 3.0 * SHADOW_FAR_BLUR - SHADOW_INSET) * s).ceil() as i32 + 8
}

/// A shadow picture: the picture, its size in pixels, how much larger than the window it is on
/// every side and how much lower it sits (see `Lamp::shadow_picture`).
type Shadow = (CompositionDrawingSurface, u32, u32, f32, f32);
type ShadowMade = RefCell<Option<((i32, i32, bool, u32), Shadow)>>;

/// Where a genie's strips head: the window's top, how far the funnel reaches, and which way.
struct Path {
    wy: f32,
    span: f32,
    minimizing: bool,
}

/// The error function (Abramowitz and Stegun 7.1.26, good to about 1e-7): how much of a
/// blurred edge has been crossed.
fn erf(x: f32) -> f32 {
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let y = 1.0 - (((((1.061_405_4 * t - 1.453_152) * t) + 1.421_413_7) * t - 0.284_496_74) * t + 0.254_829_6) * t * (-x * x).exp();
    if x >= 0.0 { y } else { -y }
}
/// Keyframes per strip path (the compositor draws straight lines between them).
const STEPS: usize = 20;

/// Ease-in-out timing (cubic bezier 0.45, 0, 0.55, 1): how far along the effect is at time t.
/// Where a restore is at time t: out of the icon at once (ease-out), with the last straightening
/// of the bend squeezed into the tail, so it doesn't sit there visibly bent.
fn restore_path(t: f32) -> f32 {
    const C: f32 = 0.12;
    let x = 1.0 - ease_out(t);
    if x <= C { x * BEND / C } else { BEND + (x - C) * (1.0 - BEND) / (1.0 - C) }
}

/// The plain shrink's timing (cubic bezier 0.4, 0, 0.2, 1): quick to start, gentle to land.
fn scale_ease(t: f32) -> f32 {
    let (x1, y1, x2, y2) = (0.4f32, 0.0f32, 0.2f32, 1.0f32);
    let bez = |a: f32, b: f32, u: f32| 3.0 * a * u * (1.0 - u) * (1.0 - u) + 3.0 * b * u * u * (1.0 - u) + u * u * u;
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bez(x1, x2, mid) < t { lo = mid } else { hi = mid }
    }
    bez(y1, y2, (lo + hi) / 2.0)
}

/// Ease-out timing for restoring: it leaves the icon at once and settles gently into place.
fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn ease(t: f32) -> f32 {
    let (x1, y1, x2, y2) = (0.45f32, 0.0f32, 0.55f32, 1.0f32);
    let bez = |a: f32, b: f32, u: f32| 3.0 * a * u * (1.0 - u) * (1.0 - u) + 3.0 * b * u * u * (1.0 - u) + u * u * u;
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bez(x1, x2, mid) < t { lo = mid } else { hi = mid }
    }
    bez(y1, y2, (lo + hi) / 2.0)
}

struct Lamp {
    hwnd: HWND,
    gfx: Gfx,
    /// Last run (window, minimizing?, when): Windows asks twice per minimize.
    last: Option<(isize, bool, Instant)>,
    /// A minimized window the effect is pouring back out: it's restored when the effect ends.
    pending: Option<HWND>,
    /// A minimize that's covered by its plain picture, waiting for its strips.
    queued: Option<(Arc<snapshot::Snap>, RECT, RECT, CompositionDrawingSurface)>,
    /// The drop shadow drawn under the effect: switched off once the real window (with its
    /// own) is back under it, so the two never stack.
    shade: RefCell<Option<ContainerVisual>>,
    /// A restore's last frame: one picture exactly over the window (see `run`).
    sharp: RefCell<Option<SpriteVisual>>,
    /// The last shadow picture drawn, for a window of that size (width, height, dark, scale):
    /// a minimize's cover and its strips use the same one, and windows keep their size.
    shadow_made: ShadowMade,
    /// The still picture of what's behind a window coming back (see `bring_back_early`).
    backdrop: Option<(HWND, Gfx)>,
    /// A window to bring back as soon as the backdrop covers its spot.
    early: Option<HWND>,
    /// The restore playing now: its window, the picture the strips show (redrawn in place
    /// with new pictures of the window), the picture's size, the window's place, and when
    /// the window came back.
    live: Option<(HWND, CompositionDrawingSurface, u32, u32, RECT, Option<Instant>)>,
    /// The cover for the window in front, built ahead of time and waiting over it, invisible
    /// (see `stand_by`).
    standby: Option<Standby>,
    /// The window to minimize when TIMER_MINIMIZE fires (see `before_minimize`).
    defer_min: Option<HWND>,
    /// A window coming back maximized: its picture from when it went (how it should look).
    /// Browsers and web-based apps (Zen, Steam) draw themselves at their un-maximized size for
    /// their first moments back, so new pictures of them are only used once they look like this
    /// again, and the effect's last frame stays over them until then (see `TIMER_DONE`).
    maxed_look: Option<Arc<snapshot::Snap>>,
    /// The window coming back maximized has drawn itself as it should look.
    settled: Cell<bool>,
    /// Since when the effect's end has been waiting for that.
    settle_wait: Cell<Option<Instant>>,
}

/// How long the effect's last frame may wait over a window coming back maximized for it to
/// draw itself at its full size.
const SETTLE_MAX_MS: u128 = 600;

/// Roughly the same picture: the same size, and on a grid of points, little difference in
/// brightness on average. (A window drawn at its un-maximized size is far off.)
fn looks_like(a: &snapshot::Snap, b: &snapshot::Snap) -> bool {
    if a.w != b.w || a.h != b.h || a.w < 8 || a.h < 8 {
        return false;
    }
    let (w, h) = (a.w as usize, a.h as usize);
    let (cols, rows) = (64, 36);
    let mut sum = 0.0f32;
    for gy in 0..rows {
        for gx in 0..cols {
            let (x, y) = ((gx * 2 + 1) * w / (cols * 2), (gy * 2 + 1) * h / (rows * 2));
            let i = (y * w + x) * 4;
            let luma = |p: &[u8]| 0.11 * p[i] as f32 + 0.59 * p[i + 1] as f32 + 0.3 * p[i + 2] as f32;
            sum += (luma(&a.pixels) - luma(&b.pixels)).abs();
        }
    }
    sum / ((cols * rows) as f32) < 10.0
}

/// A minimize cover made ready before the minimize: for which window, the window's place and
/// its icon's when it was made, and what `start` would have put up.
struct Standby {
    target: isize,
    place: RECT,
    icon: RECT,
    snap: Arc<snapshot::Snap>,
    win: RECT,
    picture: CompositionDrawingSurface,
    /// When it was built (not just repainted).
    made: Instant,
}

thread_local! {
    static LAMP: RefCell<Option<Lamp>> = const { RefCell::new(None) };
}

static ENABLED: AtomicBool = AtomicBool::new(true);
/// The genie (bending into a funnel) rather than a plain shrink into the icon ("lamp_style").
static GENIE: AtomicBool = AtomicBool::new(false);

/// Genie or plain shrink (the "lamp_style" setting).
pub fn set_genie(on: bool) {
    GENIE.store(on, Ordering::Relaxed);
}

fn genie() -> bool {
    GENIE.load(Ordering::Relaxed)
}

/// Turns the effect on or off (the "magic_lamp" setting). Off: Windows' own shrink into the icon.
/// On: Windows' own animation stays on, but is switched off for a moment around each minimize
/// (see `quiet_windows_animation`), so it doesn't play on top of the effect (it can't be
/// switched off for one window from outside its app).
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
    if on {
        // Watches for minimize-button clicks, to show the cover before the window goes.
        crate::premin::start();
        // A marker left by an earlier run that had it switched off for a moment and then didn't
        // get to put it back (killed, crashed): it was on in the user's settings, so back on.
        if !HELD.load(Ordering::Relaxed) && (windows_animation() || held_marker().exists()) {
            set_windows_animation(true);
            HELD.store(true, Ordering::Relaxed);
            if let Some(dir) = held_marker().parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            crate::config::write_if_changed(&held_marker(), "1");
        }
    } else {
        release_windows_animation();
        stand_down_all();
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Each `quiet_windows_animation`, numbered: only the last one's timer switches it back on.
static QUIET: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A minimize is coming (the dock is about to minimize a window, or a minimize button or
/// Win+D, Win+M or Win+Down was pressed: see `premin`): Windows' own animation is switched off
/// for a moment, or it would play its shrink on top of the lamp. It's on the rest of the time,
/// for everything else it animates: maximizing, opening and closing windows.
/// Only when it's on in the user's settings. Any thread.
pub fn quiet_windows_animation() {
    if !HELD.load(Ordering::Relaxed) || !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let n = QUIET.fetch_add(1, Ordering::AcqRel) + 1;
    set_windows_animation(false);
    log("windows animation: off for a moment");
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(QUIET_MS));
        if QUIET.load(Ordering::Acquire) == n && HELD.load(Ordering::Relaxed) {
            set_windows_animation(true);
        }
    });
}

/// How long Windows' own animation keeps out of a minimize: the minimize itself (the button let
/// go, a few windows going at Win+D) and its start, with room to spare.
const QUIET_MS: u64 = 1500;

/// `target` has just minimized (its app's dock icon is at `icon`): pour its last picture
/// into the icon. Restores that Windows starts itself (Alt+Tab etc.) just appear: the window
/// is already on screen by then, so the effect can't stand in for it.
/// Returns false only when there's no recent picture to play it with.
/// With `any_age`, an older picture will do (better than the window just vanishing), unless
/// Windows' own shrink is playing this minimize (it wasn't switched off for it): two effects at
/// once, one of them from an old picture, would be worse than Windows' alone.
pub fn play(engine: &Rc<Engine>, target: HWND, icon: RECT, any_age: bool) -> bool {
    if !ENABLED.load(Ordering::Relaxed) {
        return true;
    }
    if any_age && windows_animation() {
        // A cover shown for it that didn't fit any more (too old) goes away too, instead of
        // staying on the screen over whatever comes next.
        LAMP.with(|l| {
            if let Some(lamp) = l.try_borrow_mut().ok().as_mut().and_then(|l| l.as_mut()) {
                if lamp.standby.as_ref().is_some_and(|s| s.target == target.0 as isize) {
                    log("minimize: Windows animates it; waiting cover put away");
                    lamp.clear_standby();
                }
            }
        });
        return true;
    }
    unsafe {
        // Only for a window that really is minimizing.
        if !IsIconic(target).as_bool() {
            return true;
        }
        let Some(win) = restored_rect(target) else { return true };
        log(&format!("minimize starts, windows animation on: {}", windows_animation()));
        // Already running for this window.
        let recent = LAMP.with(|l| {
            l.borrow().as_ref().and_then(|l| l.last).is_some_and(|(h, m, t)| h == target.0 as isize && m && t.elapsed().as_millis() < 400)
        });
        if recent {
            return true;
        }
        let t0 = Instant::now();
        // The cover is already built and waiting over the window: just make it visible.
        let ready = LAMP.with(|l| l.try_borrow_mut().ok().and_then(|mut l| l.as_mut().map(|lamp| lamp.take_standby(target, win, icon))).unwrap_or(false));
        if ready {
            log(&format!("minimize: waiting cover shown in {:?}", t0.elapsed()));
            return true;
        }
        // The dock keeps a fresh picture of the window in front. Without a recent one, say so:
        // the caller then tries to take one now.
        let Some(snap) = snapshot::get(target).filter(|s| any_age || snapshot::freshness(target, s).as_millis() < 3000) else { return false };
        start(engine, target, &snap, win, icon, true);
        log(&format!("minimize: effect ready in {:?}, picture {}x{} for window {}x{}", t0.elapsed(), snap.w, snap.h, win.right - win.left, win.bottom - win.top));
        true
    }
}

/// Brings a minimized window back from the dock: the effect pours it out of its icon first,
/// and the real window takes over the moment the effect ends. Returns false (and does
/// nothing) when there's no effect to play, so the caller restores it the plain way.
/// The window comes back under a cover straight away (see `bring_back_early`), so the picture
/// that pours out is kept up to date; `dock` is the dock window and `glass` where its glass is.
/// Puts an effect window (always-on-top) just under the docks, so a dock never vanishes under
/// it: a minimizing window flows into its icon from behind the dock, and the still pictures
/// before and after the effect (as big as a maximized window) leave the dock showing.
fn under_docks(hwnd: HWND) {
    unsafe {
        let docks: Vec<HWND> = crate::dock::dock_windows()
            .into_iter()
            .filter(|d| IsWindowVisible(*d).as_bool() && (GetWindowLongW(*d, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0)
            .collect();
        // The lowest of them in the stacking order: under that one is under all of them.
        let mut lowest = None;
        let mut w = GetTopWindow(None).unwrap_or_default();
        for _ in 0..4096 {
            if w.is_invalid() {
                break;
            }
            if docks.contains(&w) {
                lowest = Some(w);
            }
            w = GetWindow(w, GW_HWNDNEXT).unwrap_or_default();
        }
        if let Some(d) = lowest {
            if d != hwnd {
                let _ = SetWindowPos(hwnd, d, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }
}

pub fn restore(engine: &Rc<Engine>, target: HWND, icon: RECT, dock: HWND, glass: RECT) -> bool {
    if !ENABLED.load(Ordering::Relaxed) || !unsafe { IsIconic(target) }.as_bool() {
        return false;
    }
    // Already on its way back (clicked again quickly): starting over would put the window in
    // place at once and pour a second copy out on top of it.
    let coming = LAMP.with(|l| {
        l.try_borrow().ok().is_some_and(|l| l.as_ref().is_some_and(|lamp| lamp.pending == Some(target) || lamp.early == Some(target) || lamp.live.as_ref().is_some_and(|v| v.0 == target)))
    });
    if coming {
        return true;
    }
    let t0 = Instant::now();
    let (Some(win), Some(snap)) = (restored_rect(target), snapshot::get_for_restore(target)) else {
        log(&format!("restore: no picture of the window ({})", restored_rect(target).is_some()));
        return false;
    };
    // What's behind the window's spot (and its shadow), before anything changes there.
    let area = cover_area(win);
    // Not while an effect is still on the screen (the window still pouring into its icon, when
    // it's clicked again quickly): the picture would be of the effect, and would stay up as a
    // second, frozen window while this one pours out.
    let playing = LAMP.with(|l| l.try_borrow().ok().is_some_and(|l| l.as_ref().is_some_and(|lamp| lamp.busy())));
    let behind = if playing { None } else { snapshot::screen(area) };
    let ok = start(engine, target, &snap, win, icon, false);
    let early = ok
        && behind.is_some_and(|b| {
            LAMP.with(|l| l.try_borrow_mut().ok().and_then(|mut l| l.as_mut().map(|lamp| lamp.bring_back_early(engine, b, area, dock, glass))).unwrap_or(false))
        });
    log(&format!(
        "restore: effect ready in {:?}, picture {}x{} for window {}x{}, window back early: {early}",
        t0.elapsed(),
        snap.w,
        snap.h,
        win.right - win.left,
        win.bottom - win.top
    ));
    ok
}

/// The window's spot with room for its shadow, kept on its display.
fn cover_area(win: RECT) -> RECT {
    let m = shadow_reach(win);
    let r = RECT { left: win.left - m, top: win.top - m, right: win.right + m, bottom: win.bottom + m };
    unsafe {
        let mon = MonitorFromRect(&win, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return r;
        }
        let d = mi.rcMonitor;
        RECT { left: r.left.max(d.left), top: r.top.max(d.top), right: r.right.min(d.right), bottom: r.bottom.min(d.bottom) }
    }
}

/// A restore's window is hidden under the backdrop: a picture of the screen taken now would be
/// of the backdrop, not the window.
pub fn covering() -> bool {
    LAMP.with(|l| l.try_borrow().ok().and_then(|l| l.as_ref().map(|lamp| lamp.live.as_ref().is_some_and(|v| v.5.is_some()) || lamp.early.is_some())).unwrap_or(false))
}

/// Posted to the effect window: build the strips for the minimize that was just covered.
pub const WM_APP_LAMP_BUILD: u32 = WM_APP + 41;
/// Posted to the effect window by the minimize-button watcher (see `premin`): it has just shown
/// the waiting cover for the window in WPARAM.
pub const WM_APP_LAMP_PRESHOWN: u32 = WM_APP + 42;
/// The window a cover is waiting over (0: none), and the effect window, for the minimize-button
/// watcher, which runs on a thread of its own.
pub static STANDBY_TARGET: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
pub static LAMP_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Posted to the effect window when the graphics have taken the cover a window coming back
/// is to return under (WPARAM: how long that took, in milliseconds).
pub const WM_APP_LAMP_COMMITTED: u32 = WM_APP + 43;

/// The cover for a window coming back has reached the graphics: a screen refresh more for it
/// to be on the screen, then the window comes back under it.
pub fn on_committed(lamp: HWND, waited_ms: usize) {
    log(&format!("restore: cover on the screen after {waited_ms} ms"));
    unsafe {
        SetTimer(lamp, TIMER_EARLY, 17, None);
    }
}

/// The minimize-button watcher showed the waiting cover: if the window hasn't gone shortly
/// (the click didn't minimize it after all), the cover goes invisible again.
pub fn on_preshown(lamp: HWND) {
    log("minimize button let go: cover shown");
    unsafe {
        SetTimer(lamp, TIMER_UNSHOW, UNSHOW_MS, None);
    }
}

/// The strips for a minimize whose plain picture is up: build them and start the effect.
pub fn on_build() {
    LAMP.with(|l| {
        let Ok(mut l) = l.try_borrow_mut() else { return };
        let Some(lamp) = l.as_mut() else { return };
        if let Some((snap, win, icon, picture)) = lamp.queued.take() {
            let _ = lamp.run(&snap, win, icon, true, Some(picture));
        }
    });
}

/// The picture is of the window's visible part: put it exactly there, not over the invisible
/// resize borders Windows counts as part of the window (it would land a few pixels off and
/// stretched, then jump sharp when the window itself takes over).
fn visible_part(snap: &snapshot::Snap, win: RECT) -> RECT {
    // A maximized window (its place is the whole work area): its picture is exactly that, with
    // no invisible borders to take off (they're off the screen). Taking them off anyway put the
    // picture a few pixels inside the screen's edges, rounded, and the window jumped out to
    // them when it took over.
    if !Lamp::framed(win) {
        return win;
    }
    let (l, t, r, b) = snap.inset;
    if win.right - win.left > l + r + 40 && win.bottom - win.top > t + b + 40 {
        RECT { left: win.left + l, top: win.top + t, right: win.right - r, bottom: win.bottom - b }
    } else {
        win
    }
}

/// Where a window that's showing would be put back after a minimize (what `restored_rect`
/// says once it's minimized).
fn place_now(hwnd: HWND) -> Option<RECT> {
    unsafe {
        if IsZoomed(hwnd).as_bool() {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            return GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool().then_some(mi.rcWork);
        }
    }
    restored_rect(hwnd)
}

/// The dock has just taken a fresh picture of the window in front: build its minimize cover now
/// and leave it over the window, invisible (and see-through to the mouse). Windows only says a
/// window is minimizing after it has started to go, a screen refresh too late to build the cover
/// then without a flash of what's behind; a cover that's ready only has to be made visible.
pub fn stand_by(engine: &Rc<Engine>, target: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return stand_down_all();
    }
    let usable = unsafe { !IsIconic(target).as_bool() && IsWindowVisible(target).as_bool() && (GetWindowLongW(target, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) == 0 };
    let spot = crate::dock::icon_spot(target);
    let snap = snapshot::get(target).filter(|s| snapshot::freshness(target, s).as_millis() < 1000);
    let (true, Some(place), Some(icon), Some(snap)) = (usable, place_now(target), spot, snap) else {
        log(&format!("stand by: no (usable {usable}, icon {}, picture {})", spot.is_some(), snapshot::get(target).map(|s| format!("{:?} old", s.taken.elapsed())).unwrap_or("none".into())));
        return stand_down_all();
    };
    LAMP.with(|l| {
        let Ok(mut l) = l.try_borrow_mut() else { return };
        if l.is_none() {
            *l = Lamp::new(engine);
        }
        let Some(lamp) = l.as_mut() else { return };
        if lamp.busy() {
            return;
        }
        let win = visible_part(&snap, place);
        // The same window in the same place: only the picture is new. Paint it over the old one
        // in place: a cover that's rebuilt is blank for a moment (until the graphics card has
        // drawn it), and a minimize just then would show what's behind for a frame.
        let same = lamp.standby.as_ref().is_some_and(|s| s.target == target.0 as isize && s.place == place && s.icon == icon && s.win == win && s.snap.w == snap.w && s.snap.h == snap.h);
        if same {
            // Nothing in the window changed: the cover already shows this picture.
            if lamp.standby.as_ref().is_some_and(|s| s.snap.pixels == snap.pixels) {
                if let Some(s) = lamp.standby.as_mut() {
                    s.snap = snap;
                }
                return;
            }
            let pixels = lamp.shaped(&snap, win);
            let painted = lamp.standby.as_ref().is_some_and(|s| lamp.gfx.draw_pixels(&s.picture, &pixels, snap.w, snap.h).is_ok());
            if painted {
                if let Some(s) = lamp.standby.as_mut() {
                    s.snap = snap;
                }
                return;
            }
        }
        unsafe {
            let _ = SetLayeredWindowAttributes(lamp.hwnd, COLORREF(0), 0, LWA_ALPHA);
        }
        match lamp.cover(&snap, win, icon) {
            Ok(picture) => {
                lamp.standby = Some(Standby { target: target.0 as isize, place, icon, snap, win, picture, made: Instant::now() });
                STANDBY_TARGET.store(target.0 as isize, Ordering::Relaxed);
            }
            Err(e) => {
                log(&format!("waiting cover failed: {e:?}"));
                lamp.standby = None;
                unsafe {
                    let _ = ShowWindow(lamp.hwnd, SW_HIDE);
                }
                lamp.clear_standby();
            }
        }
    });
}

/// `hwnd` moved, hid or went away: a cover waiting for it would now be wrong. (`moved`: only if
/// its place really changed.) A window that's minimizing keeps it: that's what it's for.
pub fn stand_down(hwnd: HWND, moved: bool) {
    LAMP.with(|l| {
        let Ok(mut l) = l.try_borrow_mut() else { return };
        let Some(lamp) = l.as_mut() else { return };
        let Some(s) = lamp.standby.as_ref() else { return };
        if s.target != hwnd.0 as isize || unsafe { IsIconic(hwnd) }.as_bool() || (moved && place_now(hwnd) == Some(s.place)) {
            return;
        }
        lamp.clear_standby();
    });
}

/// The dock itself is about to minimize `hwnd` (its icon was clicked): if its cover is waiting,
/// show it now, before the window goes, instead of waiting for Windows to say it's minimizing
/// (which can come a screen refresh too late). With no cover waiting (the window has only just
/// come back, say), one is put up now and the effect minimizes the window itself a moment later,
/// once the cover is on the screen: then it returns None, and the caller does nothing more.
/// Otherwise pass the result to `after_minimize`.
pub fn before_minimize(engine: &Rc<Engine>, hwnd: HWND) -> Option<bool> {
    if !ENABLED.load(Ordering::Relaxed) {
        return Some(false);
    }
    if waiting_cover_shown(hwnd) {
        return Some(true);
    }
    // A foreground capture runs every two seconds. Use a recent frame without waiting.
    let snap = snapshot::get(hwnd).filter(|s| snapshot::freshness(hwnd, s).as_millis() < 3000);
    let (Some(place), Some(icon), Some(snap)) = (place_now(hwnd), crate::dock::icon_spot(hwnd), snap) else { return Some(false) };
    if unsafe { IsIconic(hwnd) }.as_bool() || !start(engine, hwnd, &snap, place, icon, true) {
        return Some(false);
    }
    LAMP.with(|l| {
        if let Some(lamp) = l.try_borrow_mut().ok().as_mut().and_then(|l| l.as_mut()) {
            lamp.defer_min = Some(hwnd);
            unsafe {
                SetTimer(lamp.hwnd, TIMER_MINIMIZE, MINIMIZE_AFTER_MS, None);
            }
        }
    });
    None
}

/// Shows the cover waiting for `hwnd`, if there's one that fits.
fn waiting_cover_shown(hwnd: HWND) -> bool {
    LAMP.with(|l| {
        let Ok(mut l) = l.try_borrow_mut() else { return false };
        let Some(lamp) = l.as_mut() else { return false };
        let fits = lamp.standby.as_ref().is_some_and(|s| s.target == hwnd.0 as isize && place_now(hwnd) == Some(s.place) && crate::dock::icon_spot(hwnd) == Some(s.icon));
        if fits {
            // A newer picture of it (the dock takes one just before): paint it in first.
            let newer = snapshot::get(hwnd).filter(|n| lamp.standby.as_ref().is_some_and(|s| n.taken > s.snap.taken && n.w == s.snap.w && n.h == s.snap.h && n.inset == s.snap.inset));
            if let Some(n) = newer {
                let win = lamp.standby.as_ref().map(|s| s.win).unwrap_or_default();
                let pixels = lamp.shaped(&n, win);
                if lamp.standby.as_ref().is_some_and(|s| lamp.gfx.draw_pixels(&s.picture, &pixels, n.w, n.h).is_ok()) {
                    if let Some(s) = lamp.standby.as_mut() {
                        s.snap = n;
                    }
                }
            }
            unsafe {
                let _ = SetLayeredWindowAttributes(lamp.hwnd, COLORREF(0), 255, LWA_ALPHA);
                let _ = SetWindowPos(lamp.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            under_docks(lamp.hwnd);
        }
        fits
    })
}

/// After the dock asked `hwnd` to minimize: a cover shown for it goes invisible again if the
/// window didn't (when it did, the effect takes the cover over as usual).
pub fn after_minimize(hwnd: HWND, shown: bool) {
    if !shown || unsafe { IsIconic(hwnd) }.as_bool() {
        return;
    }
    LAMP.with(|l| {
        if let Some(lamp) = l.try_borrow().ok().as_ref().and_then(|l| l.as_ref()) {
            if lamp.standby.as_ref().is_some_and(|s| s.target == hwnd.0 as isize) {
                unsafe {
                    let _ = SetLayeredWindowAttributes(lamp.hwnd, COLORREF(0), 0, LWA_ALPHA);
                }
            }
        }
    });
}

/// Puts away any cover that's waiting.
pub fn stand_down_all() {
    LAMP.with(|l| {
        if let Ok(mut l) = l.try_borrow_mut() {
            if let Some(lamp) = l.as_mut() {
                lamp.clear_standby();
            }
        }
    });
}

fn start(engine: &Rc<Engine>, target: HWND, snap: &Arc<snapshot::Snap>, win: RECT, icon: RECT, minimizing: bool) -> bool {
    let win = visible_part(snap, win);
    let finish = LAMP.with(|l| {
        let mut l = l.borrow_mut();
        if l.is_none() {
            *l = Lamp::new(engine);
        }
        let lamp = l.as_mut()?;
        lamp.clear_standby();
        // A restore still waiting from an effect that got cut short: do it now.
        let earlier = lamp.pending.take().or(lamp.early.take());
        lamp.drop_backdrop();
        lamp.last = Some((target.0 as isize, minimizing, Instant::now()));
        let ok = if minimizing {
            // Some apps (browsers) vanish a few milliseconds after saying they're minimizing,
            // sooner than the strips can be built. So first put up a plain picture of the window
            // exactly where it was (about a millisecond), and build the strips a moment later.
            match lamp.cover(snap, win, icon) {
                Ok(picture) => {
                    lamp.queued = Some((snap.clone(), win, icon, picture));
                    unsafe { PostMessageW(lamp.hwnd, WM_APP_LAMP_BUILD, WPARAM(0), LPARAM(0)).is_ok() }
                }
                Err(e) => {
                    log(&format!("cover failed: {e:?}"));
                    false
                }
            }
        } else {
            match lamp.run(snap, win, icon, false, None) {
                Ok(picture) => {
                    lamp.live = Some((target, picture, snap.w, snap.h, win, None));
                    lamp.maxed_look = (!Lamp::framed(win)).then(|| snap.clone());
                    lamp.settled.set(false);
                    lamp.settle_wait.set(None);
                    true
                }
                Err(e) => {
                    log(&format!("restore effect failed: {e:?}"));
                    false
                }
            }
        };
        if ok && !minimizing {
            lamp.pending = Some(target);
        }
        Some((earlier, ok))
    });
    let (earlier, ok) = finish.unwrap_or((None, false));
    if let Some(w) = earlier {
        restore_now(w);
    }
    ok
}

/// Restores a window straight into place, without Windows' own zoom animation (the effect
/// has just shown it coming out of the icon).
fn restore_now(hwnd: HWND) {
    unsafe {
        let mut ai = ANIMATIONINFO { cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32, iMinAnimate: 0 };
        let got = SystemParametersInfoW(SPI_GETANIMATION, ai.cbSize, Some(&mut ai as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok();
        let was = ai.iMinAnimate;
        if got && was != 0 {
            // Only for this one restore: not saved, and put back straight after.
            ai.iMinAnimate = 0;
            let _ = SystemParametersInfoW(SPI_SETANIMATION, ai.cbSize, Some(&mut ai as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
        crate::apps::activate(hwnd);
        if got && was != 0 {
            ai.iMinAnimate = was;
            let _ = SystemParametersInfoW(SPI_SETANIMATION, ai.cbSize, Some(&mut ai as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
    }
}

/// Windows' own "animate windows when minimizing and maximizing" is on in the user's settings,
/// and the dock switches it off for a moment around each minimize it sees coming (see
/// `quiet_windows_animation`; never saved, and always put back on when the effect is turned off
/// or the dock quits).
static HELD: AtomicBool = AtomicBool::new(false);

fn windows_animation() -> bool {
    unsafe {
        let mut ai = ANIMATIONINFO { cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32, iMinAnimate: 0 };
        SystemParametersInfoW(SPI_GETANIMATION, ai.cbSize, Some(&mut ai as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok() && ai.iMinAnimate != 0
    }
}

fn set_windows_animation(on: bool) {
    unsafe {
        let mut ai = ANIMATIONINFO { cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32, iMinAnimate: on as i32 };
        let _ = SystemParametersInfoW(SPI_SETANIMATION, ai.cbSize, Some(&mut ai as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}

/// Gives Windows its own animation back (when the effect is turned off, and on quitting).
pub fn release_windows_animation() {
    if HELD.swap(false, Ordering::Relaxed) || held_marker().exists() {
        set_windows_animation(true);
        let _ = std::fs::remove_file(held_marker());
    }
}

/// Written while the dock manages Windows' own animation (it was on in the user's settings), so a
/// later run can put it back on even if this one had it switched off for a moment and never got
/// to put it back.
fn held_marker() -> std::path::PathBuf {
    std::env::temp_dir().join("HarborDock").join("windows-animation-held")
}

/// Makes the effect window ahead of time, so it's ready the first time a window minimizes.
pub fn prepare(engine: &Rc<Engine>) {
    LAMP.with(|l| {
        let mut l = l.borrow_mut();
        if l.is_none() {
            *l = Lamp::new(engine);
        }
    });
}

/// The window waiting under the backdrop comes back (if it hasn't yet), and new pictures of
/// it start counting from now.
fn bring_back_now() {
    let w = LAMP.with(|l| {
        let mut l = l.try_borrow_mut().ok()?;
        let lamp = l.as_mut()?;
        let w = lamp.early.take()?;
        if let Some(live) = lamp.live.as_mut() {
            live.5 = Some(Instant::now());
        }
        Some(w)
    });
    if let Some(w) = w {
        restore_now(w);
    }
}

/// Timers on the effect window: when the effect ends, the real window takes over (for a
/// restore), then a moment later, once it has drawn, the effect is put away.
pub fn on_timer(hwnd: HWND, id: usize) {
    unsafe {
        let _ = KillTimer(hwnd, id);
    }
    if id == TIMER_UNSHOW {
        LAMP.with(|l| {
            if let Some(lamp) = l.try_borrow().ok().as_ref().and_then(|l| l.as_ref()) {
                if lamp.standby.as_ref().is_some_and(|s| !unsafe { IsIconic(HWND(s.target as *mut _)) }.as_bool()) {
                    unsafe {
                        let _ = SetLayeredWindowAttributes(lamp.hwnd, COLORREF(0), 0, LWA_ALPHA);
                    }
                }
            }
        });
        return;
    }
    if id == TIMER_MINIMIZE {
        // Its cover is up: the window can go now.
        let w = LAMP.with(|l| l.try_borrow_mut().ok().and_then(|mut l| l.as_mut().and_then(|lamp| lamp.defer_min.take())));
        if let Some(w) = w {
            unsafe {
                let _ = ShowWindow(w, SW_MINIMIZE);
            }
        }
        return;
    }
    if id == TIMER_EARLY {
        // The backdrop is on the screen: the window comes back under it now.
        bring_back_now();
        unsafe {
            SetTimer(hwnd, TIMER_FRESH, 30, None);
        }
        return;
    }
    if id == TIMER_FRESH {
        let again = LAMP.with(|l| {
            let l = l.try_borrow().ok()?;
            let lamp = l.as_ref()?;
            let (target, picture, w, h, win, since) = lamp.live.as_ref()?;
            let since = (*since)?;
            // The window as it is now, drawn over the picture the strips (and the last sharp
            // frame) show. A picture of another size (the window changed size) can't go there.
            // A window coming back maximized that still draws itself at its old size: keep the
            // picture from when it went until it looks like that again.
            if let Some(snap) = snapshot::get(*target).filter(|s| s.taken >= since && s.w == *w && s.h == *h) {
                let usable = match &lamp.maxed_look {
                    Some(look) => lamp.settled.get() || looks_like(look, &snap),
                    None => true,
                };
                if usable {
                    lamp.settled.set(true);
                    let _ = lamp.gfx.draw_pixels(picture, &lamp.shaped(&snap, *win), *w, *h);
                }
            }
            let again = since.elapsed().as_millis() < FRESH_FOR_MS || (lamp.maxed_look.is_some() && !lamp.settled.get());
            if again {
                crate::request_window_snapshot(*target);
            }
            Some(again)
        });
        if again == Some(true) {
            unsafe {
                SetTimer(hwnd, TIMER_FRESH, 70, None);
            }
        }
        return;
    }
    if id == TIMER_DONE {
        // A window brought back early is already in place, drawn, under the backdrop and the
        // effect's last frame (a picture of it as it is now). The backdrop and the effect's
        // shadow go at once (the window has its own), and the last frame fades over the window.
        // (Fading the backdrop too would let what's behind show through halfway.)
        if covering() {
            bring_back_now();
            // A window coming back maximized may still be drawing itself at its un-maximized
            // size (browsers do, for a moment): the last frame (how it looked when it went)
            // stays over it until it has drawn itself as it should, for a while at most.
            let wait = LAMP.with(|l| {
                let l = l.try_borrow().ok()?;
                let lamp = l.as_ref()?;
                let look = lamp.maxed_look.as_ref()?;
                if lamp.settled.get() {
                    return None;
                }
                let started = lamp.settle_wait.get().unwrap_or_else(Instant::now);
                lamp.settle_wait.set(Some(started));
                if started.elapsed().as_millis() >= SETTLE_MAX_MS {
                    log(&format!("restore: window not drawn at its full size after {:?}, handing over anyway", started.elapsed()));
                    return None;
                }
                let (target, picture, w, h, win, since) = lamp.live.as_ref()?;
                let since = (*since).unwrap_or(started);
                if let Some(snap) = snapshot::get(*target).filter(|s| s.taken >= since && s.w == *w && s.h == *h && looks_like(look, s)) {
                    lamp.settled.set(true);
                    let _ = lamp.gfx.draw_pixels(picture, &lamp.shaped(&snap, *win), *w, *h);
                    log(&format!("restore: window drawn at its full size after waiting {:?}", started.elapsed()));
                    return None;
                }
                crate::request_window_snapshot(*target);
                Some(())
            });
            if wait.is_some() {
                unsafe {
                    SetTimer(hwnd, TIMER_DONE, 40, None);
                }
                return;
            }
            LAMP.with(|l| {
                let Ok(l) = l.try_borrow() else { return };
                let Some(lamp) = l.as_ref() else { return };
                lamp.show_sharp();
                if let Some(s) = lamp.shade.borrow().as_ref() {
                    let _ = s.StopAnimation(&HSTRING::from("Opacity"));
                    let _ = s.SetOpacity(0.0);
                }
                // Made see-through in the same graphics update as the effect's shadow goes (the
                // windows share one compositor), so the window's own shadow shows in the very
                // frame the effect's leaves; hiding the window itself would land a frame apart.
                if let Some((_, g)) = &lamp.backdrop {
                    let _ = g.root.StopAnimation(&HSTRING::from("Opacity"));
                    let _ = g.root.SetOpacity(0.0);
                }
                if let Ok(fade) = lamp.gfx.compositor.CreateScalarKeyFrameAnimation() {
                    let _ = fade.InsertKeyFrame(0.0, 1.0);
                    let _ = fade.InsertKeyFrame(1.0, 0.0);
                    let _ = fade.SetDuration(ms(handoff_ms()));
                    let _ = lamp.gfx.root.StartAnimation(&HSTRING::from("Opacity"), &fade);
                }
            });
            unsafe {
                let _ = KillTimer(hwnd, TIMER_FRESH);
                SetTimer(hwnd, TIMER_HIDE, handoff_ms() + 40, None);
            }
            return;
        }
        let pending = LAMP.with(|l| l.try_borrow_mut().ok().and_then(|mut l| l.as_mut().and_then(|lamp| lamp.pending.take())));
        let restored = pending.is_some();
        if let Some(w) = pending {
            // The window draws its own shadow again: put the effect's away at once.
            LAMP.with(|l| {
                let Ok(l) = l.try_borrow() else { return };
                let Some(lamp) = l.as_ref() else { return };
                lamp.show_sharp();
                if let Some(s) = lamp.shade.borrow().as_ref() {
                    let _ = s.StopAnimation(&HSTRING::from("Opacity"));
                    let _ = s.SetOpacity(0.0);
                }
            });
            restore_now(w);
            // The real window is in place under the effect's last frame: fade that out over it,
            // so the hand-over is a soft cross-fade, not a jump.
            LAMP.with(|l| {
                if let Ok(l) = l.try_borrow() {
                    if let Some(lamp) = l.as_ref() {
                        let c = &lamp.gfx.compositor;
                        if let Ok(fade) = c.CreateScalarKeyFrameAnimation() {
                            let _ = fade.InsertKeyFrame(0.0, 1.0);
                            let _ = fade.InsertKeyFrame(hold_ms() as f32 / (hold_ms() + handoff_ms()) as f32, 1.0);
                            let _ = fade.InsertKeyFrame(1.0, 0.0);
                            let _ = fade.SetDuration(ms(hold_ms() + handoff_ms()));
                            let _ = lamp.gfx.root.StartAnimation(&HSTRING::from("Opacity"), &fade);
                        }
                    }
                }
            });
        }
        unsafe {
            SetTimer(hwnd, TIMER_HIDE, if restored { hold_ms() + handoff_ms() + 40 } else { 20 }, None);
        }
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    LAMP.with(|l| {
        if let Ok(mut l) = l.try_borrow_mut() {
            if let Some(lamp) = l.as_mut() {
                let _ = lamp.gfx.root.Children().map(|k| k.RemoveAll());
                lamp.drop_backdrop();
                // The effect is over: let go of its pictures (the waiting cover keeps its own).
                if lamp.pending.is_none() && lamp.queued.is_none() && lamp.early.is_none() {
                    lamp.live = None;
                    lamp.maxed_look = None;
                    *lamp.sharp.borrow_mut() = None;
                    *lamp.shade.borrow_mut() = None;
                }
            }
        }
    });
    // The window now in front (the one just brought back, or the next one after a minimize):
    // a fresh picture of it now, so its minimize cover is ready straight away.
    crate::snap_soon();
}

impl Lamp {
    fn new(engine: &Rc<Engine>) -> Option<Lamp> {
        let (hwnd, gfx) = Self::make_window(engine)?;
        Some(Lamp {
            hwnd,
            gfx,
            last: None,
            pending: None,
            queued: None,
            shade: RefCell::new(None),
            sharp: RefCell::new(None),
            shadow_made: RefCell::new(None),
            backdrop: None,
            early: None,
            live: None,
            standby: None,
            defer_min: None,
            maxed_look: None,
            settled: Cell::new(false),
            settle_wait: Cell::new(None),
        })
    }

    /// The effect window itself (hidden), with its graphics.
    fn make_window(engine: &Rc<Engine>) -> Option<(HWND, Gfx)> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                w!("HarborDockLamp"),
                w!("Not Another Dock minimize effect"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                HINSTANCE(instance.0),
                None,
            )
            .ok()?;
            let no_round = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as *const _, 4);
            // No fade when it's shown: it must cover the window the moment that disappears.
            let off = BOOL(1);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &off as *const _ as *const _, 4);
            let gfx = Gfx::new(engine, hwnd).ok()?;
            // Layered and see-through to the mouse: it can wait over a window, invisible (see
            // `stand_by`), and be made visible in an instant.
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            LAMP_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
            Some((hwnd, gfx))
        }
    }

    /// Playing something (not just a cover waiting, invisible).
    fn busy(&self) -> bool {
        (unsafe { IsWindowVisible(self.hwnd) }.as_bool() && self.standby.is_none()) || self.queued.is_some() || self.pending.is_some() || self.early.is_some() || self.live.is_some()
    }

    /// Puts a waiting cover away, and makes the effect window visible again for what comes next.
    ///
    /// The effect window is swapped for a new one. The old one has the cover on the screen
    /// (invisible), and moved somewhere else for the next effect it would show that picture
    /// there for a screen refresh, until its new content arrives: a copy of the window that was
    /// in front, out of place, as another window starts coming back.
    fn clear_standby(&mut self) {
        STANDBY_TARGET.store(0, Ordering::Relaxed);
        if self.standby.take().is_some() {
            *self.shade.borrow_mut() = None;
            match Self::make_window(&self.gfx.engine()) {
                Some((hwnd, gfx)) => {
                    let old = std::mem::replace(&mut self.hwnd, hwnd);
                    drop(std::mem::replace(&mut self.gfx, gfx));
                    unsafe {
                        let _ = DestroyWindow(old);
                    }
                }
                None => {
                    unsafe {
                        let _ = ShowWindow(self.hwnd, SW_HIDE);
                    }
                    let _ = self.gfx.root.Children().map(|k| k.RemoveAll());
                }
            }
        }
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
    }

    /// `target` is minimizing from `place` into `icon`: if the cover waiting is for just that,
    /// show it (the strips follow, as after `cover`). Otherwise leaves it for `start` to clear.
    fn take_standby(&mut self, target: HWND, place: RECT, icon: RECT) -> bool {
        let fits = self.standby.as_ref().is_some_and(|s| s.target == target.0 as isize && s.place == place && s.icon == icon && snapshot::freshness(target, &s.snap).as_millis() < 5000);
        if !fits {
            log(&match self.standby.as_ref() {
                None => "minimize: no cover waiting".to_string(),
                Some(s) => format!(
                    "minimize: cover waiting doesn't fit (same window {}, place {}, icon {}, picture {:?} old)",
                    s.target == target.0 as isize,
                    s.place == place,
                    s.icon == icon,
                    s.snap.taken.elapsed()
                ),
            });
            return false;
        }
        let Some(s) = self.standby.take() else { return false };
        STANDBY_TARGET.store(0, Ordering::Relaxed);
        log(&format!("minimize: cover built {:?} ago", s.made.elapsed()));
        unsafe {
            let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), 255, LWA_ALPHA);
            // Above everything but the docks (other windows may have come up over it since).
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        under_docks(self.hwnd);
        self.last = Some((target.0 as isize, true, Instant::now()));
        self.queued = Some((s.snap, s.win, s.icon, s.picture));
        unsafe { PostMessageW(self.hwnd, WM_APP_LAMP_BUILD, WPARAM(0), LPARAM(0)).is_ok() }
    }

    /// The window that hides a window coming back from the dock: a still picture of what was
    /// behind it, just under the dock. Made the first time it's needed.
    fn backdrop(&mut self, engine: &Rc<Engine>) -> Option<&(HWND, Gfx)> {
        if self.backdrop.is_none() {
            unsafe {
                let instance = GetModuleHandleW(None).ok()?;
                // Layered and a hair short of opaque: apps that stop drawing while something
                // covers them (browsers do) don't count it as covering, so they draw themselves
                // fresh for their picture.
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                    w!("HarborDockLamp"),
                    w!("Not Another Dock restore cover"),
                    WS_POPUP,
                    0,
                    0,
                    10,
                    10,
                    None,
                    None,
                    HINSTANCE(instance.0),
                    None,
                )
                .ok()?;
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 254, LWA_ALPHA);
                let no_round = DWMWCP_DONOTROUND;
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as *const _, 4);
                let off = BOOL(1);
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &off as *const _ as *const _, 4);
                let gfx = Gfx::new(engine, hwnd).ok()?;
                self.backdrop = Some((hwnd, gfx));
            }
        }
        self.backdrop.as_ref()
    }

    /// Puts the backdrop away, and stops refreshing the picture.
    ///
    /// The backdrop window goes for good: each restore gets a new one. One that was hidden and
    /// shown again comes back with its last picture on it (from the restore before, stretched
    /// to its new size), and keeps it until something in it changes: the end of the effect.
    /// That showed an old picture of the screen while the window poured out: windows that
    /// were there vanished, or ones long gone came back.
    fn drop_backdrop(&mut self) {
        self.live = None;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_EARLY);
            let _ = KillTimer(self.hwnd, TIMER_FRESH);
        }
        if let Some((hwnd, gfx)) = self.backdrop.take() {
            drop(gfx);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    /// A restore has just started pouring out of the icon: cover the spot where the window will
    /// be with what's there now (`behind`, a picture of `area`), bring the real window back under
    /// that cover straight away, and keep taking new pictures of it for the effect. So the window
    /// that pours out is the window as it is now, and it has the keyboard from the click on.
    /// The dock's glass (`glass`) stays a hole: the dock is above the cover and draws itself.
    fn bring_back_early(&mut self, engine: &Rc<Engine>, behind: snapshot::Snap, area: RECT, dock: HWND, glass: RECT) -> bool {
        if self.pending.is_none() {
            return false;
        }
        let (w, h) = (behind.w as usize, behind.h as usize);
        if w as i32 != area.right - area.left || h as i32 != area.bottom - area.top {
            return false;
        }
        let mut px = behind.pixels;
        let (x0, x1) = ((glass.left - area.left).clamp(0, w as i32) as usize, (glass.right - area.left).clamp(0, w as i32) as usize);
        let (y0, y1) = ((glass.top - area.top).clamp(0, h as i32) as usize, (glass.bottom - area.top).clamp(0, h as i32) as usize);
        for y in y0..y1 {
            px[(y * w + x0) * 4..(y * w + x1) * 4].fill(0);
        }
        let (lamp, t0) = (self.hwnd.0 as isize, Instant::now());
        let Some((bd, gfx)) = self.backdrop(engine) else { return false };
        let bd = *bd;
        let shown = (|| -> Result<()> {
            let picture = gfx.image_surface(&px, w as u32, h as u32)?;
            let brush = gfx.compositor.CreateSurfaceBrushWithSurface(&picture)?;
            let sprite = gfx.compositor.CreateSpriteVisual()?;
            sprite.SetBrush(&brush)?;
            sprite.SetSize(v2(w as f32, h as f32))?;
            let kids = gfx.root.Children()?;
            kids.RemoveAll()?;
            let _ = gfx.root.StopAnimation(&HSTRING::from("Opacity"));
            gfx.root.SetOpacity(1.0)?;
            kids.InsertAtTop(&sprite)?;
            Ok(())
        })();
        if shown.is_err() {
            return false;
        }
        unsafe {
            let _ = SetWindowPos(bd, HWND_TOPMOST, area.left, area.top, w as i32, h as i32, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            // Under the dock and the effect (which sits just under the dock), so the dock stays
            // live and the window pours out over the cover; over everything else.
            let _ = SetWindowPos(bd, dock, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
            let _ = SetWindowPos(bd, HWND(lamp as *mut _), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        }
        // The window comes back under the cover only once the cover is on the screen: once the
        // graphics have taken it (then a screen refresh more). A fixed wait wasn't always enough:
        // with the graphics card busy (a big browser window), the window showed by itself for a
        // moment, then vanished under the cover as that arrived late, then poured out.
        let waiting = gfx.compositor.RequestCommitAsync().and_then(|op| {
            op.SetCompleted(&windows::Foundation::AsyncActionCompletedHandler::new(move |_, _| {
                unsafe {
                    let _ = PostMessageW(HWND(lamp as *mut _), WM_APP_LAMP_COMMITTED, WPARAM(t0.elapsed().as_millis() as usize), LPARAM(0));
                }
                Ok(())
            }))
        });
        if waiting.is_err() {
            unsafe {
                SetTimer(HWND(lamp as *mut _), TIMER_EARLY, 34, None);
            }
        }
        self.early = self.pending.take();
        true
    }

    /// A restore's end: its last frame, exactly over the window and pixel for pixel, is what the
    /// window takes over from, even when the timer fires a moment before the effect has drawn
    /// that frame (the effect starts a frame or two after it was set up).
    fn show_sharp(&self) {
        if let Some(s) = self.sharp.borrow().as_ref() {
            let _ = s.StopAnimation(&HSTRING::from("Opacity"));
            let _ = s.SetOpacity(1.0);
        }
    }

    /// The window's picture as the effect shows it: with Windows 11's rounded corners cut in
    /// (smooth-edged) when the window has them, and the thin border line Windows draws along its
    /// edge (a picture of the window doesn't have it: without it, the line would pop in the
    /// moment the window itself takes over).
    fn shaped(&self, snap: &snapshot::Snap, win: RECT) -> Vec<u8> {
        let mut px = snap.pixels.clone();
        if !Self::framed(win) {
            return px;
        }
        let (w, h) = (snap.w as usize, snap.h as usize);
        if w < 4 || h < 4 {
            return px;
        }
        let border = snap.no_border;
        // A pixel of the window: `keep` of it there at all (cut away at a rounded corner), and
        // `line` of that the see-through border instead of the window (premultiplied).
        let paint = |px: &mut [u8], i: usize, line: f32, keep: f32| {
            let inner = (keep - line).max(0.0);
            for c in 0..3 {
                let v = snap.pixels[i + c] as f32;
                px[i + c] = (v * inner + BORDER_GREY * BORDER_ALPHA * line).round().clamp(0.0, 255.0) as u8;
            }
            px[i + 3] = (snap.pixels[i + 3] as f32 * inner + 255.0 * BORDER_ALPHA * line).round().clamp(0.0, 255.0) as u8;
        };
        if border {
            for x in 0..w {
                for y in [0, h - 1] {
                    paint(&mut px, (y * w + x) * 4, 1.0, 1.0);
                }
            }
            for y in 1..h - 1 {
                for x in [0, w - 1] {
                    paint(&mut px, (y * w + x) * 4, 1.0, 1.0);
                }
            }
        }
        let r = (8.0 * self.scale()).round().min(w.min(h) as f32 / 2.0);
        let n = r.ceil() as usize;
        for dy in 0..n.min(h) {
            for dx in 0..n.min(w) {
                // How far this pixel's middle is inside the corner's circle.
                let (fx, fy) = (r - (dx as f32 + 0.5), r - (dy as f32 + 0.5));
                if fx <= 0.0 || fy <= 0.0 {
                    continue;
                }
                let depth = r - (fx * fx + fy * fy).sqrt();
                let keep = (depth + 0.5).clamp(0.0, 1.0);
                // The border follows the curve: the outermost pixel's width inside it.
                let line = if border { ((depth + 0.5).min(1.0) - (depth - 0.5).max(0.0)).clamp(0.0, 1.0) } else { 0.0 };
                if keep >= 1.0 && line <= 0.0 {
                    continue;
                }
                for (x, y) in [(dx, dy), (w - 1 - dx, dy), (dx, h - 1 - dy), (w - 1 - dx, h - 1 - dy)] {
                    paint(&mut px, (y * w + x) * 4, line, keep);
                }
            }
        }
        px
    }

    /// A window with Windows 11's frame (rounded corners and a drop shadow): not one that
    /// fills its display's work area (maximized), which has neither.
    fn framed(win: RECT) -> bool {
        unsafe {
            let mon = MonitorFromRect(&win, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                return true;
            }
            let wa = mi.rcWork;
            !(win.left <= wa.left && win.top <= wa.top && win.right >= wa.right && win.bottom >= wa.bottom)
        }
    }

    fn scale(&self) -> f32 {
        unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0
    }

    /// The window's drop shadow as a picture, the one Windows gives it (none for a maximized
    /// window): `m` larger than the window on every side, to be shown `off` lower than the
    /// window. Drawn at half size (it's all blur) and stretched. Returns the picture, its size
    /// in pixels, `m` and `off`.
    fn shadow_picture(&self, win: RECT, ww: f32, wh: f32, dark: bool) -> Result<Option<Shadow>> {
        if !Self::framed(win) {
            return Ok(None);
        }
        let s = self.scale();
        let key = (ww.round() as i32, wh.round() as i32, dark, s.to_bits());
        if let Some((k, made)) = self.shadow_made.borrow().as_ref() {
            if *k == key {
                return Ok(Some(made.clone()));
            }
        }
        let t0 = Instant::now();
        let (near, far) = if dark { SHADOW_DARK } else { SHADOW_LIGHT };
        // How far the shadow reaches above the window and below it (three blurs out, it's gone).
        let above = (3.0 * SHADOW_NEAR_BLUR - SHADOW_INSET) * s;
        let below = (SHADOW_FAR_DROP + 3.0 * SHADOW_FAR_BLUR - SHADOW_INSET) * s;
        let (m, off) = (((above + below) / 2.0).ceil(), ((below - above) / 2.0).round());
        // (Any coarser and stretching it back up darkens it next to the window's sides.)
        let down = 2.0;
        let (w, h) = (((ww + 2.0 * m) / down).ceil() as usize, ((wh + 2.0 * m) / down).ceil() as usize);
        // Where the window is in the picture, and the boxes a little inside its edges. (The
        // picture is stretched to exactly its full size: each of its pixels is a hair under
        // `down` wide.)
        let (left, top) = (m, m - off);
        let inset = SHADOW_INSET * s;
        let (step_x, step_y) = ((ww + 2.0 * m) / w as f32, (wh + 2.0 * m) / h as f32);
        let (bl, br) = (left + inset, (left + ww - inset).max(left + inset + 1.0));
        let (bt, bb) = (top + inset, (top + wh - inset).max(top + inset + 1.0));
        let drop = SHADOW_FAR_DROP * s;
        // How dark a box's shadow is at a distance from it (negative: inside): it fades with the
        // distance from the box, so round its corners too, as Windows' does (a blurred box's
        // corners would come out much lighter). Looked up, in quarter pixels.
        let table = |blur: f32, dark: f32| -> (Vec<f32>, f32) {
            let reach = 4.0 * blur * s;
            let k = 1.0 / (blur * s * std::f32::consts::SQRT_2);
            ((0..=(8.0 * reach) as usize).map(|i| dark * 0.5 * (1.0 - erf((i as f32 / 4.0 - reach) * k))).collect(), reach)
        };
        let ((near_t, near_r), (far_t, far_r)) = (table(SHADOW_NEAR_BLUR, near), table(SHADOW_FAR_BLUR, far));
        let at = |t: &[f32], reach: f32, dist: f32| -> f32 {
            // (A float turned into a whole number stops at 0: no check needed below it.)
            let i = ((dist + reach) * 4.0 + 0.5) as usize;
            if i < t.len() { t[i] } else { 0.0 }
        };
        // Distance from a point to a box, `dx`/`dy` how far it is past the box's nearer edges.
        let dist = |dx: f32, dy: f32| -> f32 {
            if dy <= 0.0 {
                dx.max(dy)
            } else if dx <= 0.0 {
                dy
            } else {
                (dx * dx + dy * dy).sqrt()
            }
        };
        // The shadow is the same on the left and the right: work out the left half only.
        let half = w.div_ceil(2);
        let past_x: Vec<f32> = (0..half).map(|i| { let x = (i as f32 + 0.5) * step_x; (bl - x).max(x - br) }).collect();
        // Black, premultiplied: only the alpha is set. The two boxes lie over each other.
        let mut px = vec![0u8; w * h * 4];
        for y in 0..h {
            let fy = (y as f32 + 0.5) * step_y;
            let (near_dy, far_dy) = ((bt - fy).max(fy - bb), (bt + drop - fy).max(fy - bb - drop));
            let row = &mut px[y * w * 4..(y + 1) * w * 4];
            for (x, &dx) in past_x.iter().enumerate() {
                let a = 1.0 - (1.0 - at(&near_t, near_r, dist(dx, near_dy))) * (1.0 - at(&far_t, far_r, dist(dx, far_dy)));
                let v = (a * 255.0 + 0.5) as u8;
                row[x * 4 + 3] = v;
                row[(w - 1 - x) * 4 + 3] = v;
            }
        }
        let picture = self.gfx.image_surface(&px, w as u32, h as u32)?;
        log(&format!("shadow {w}x{h} drawn in {:?}", t0.elapsed()));
        let made = (picture, w as u32, h as u32, m, off);
        *self.shadow_made.borrow_mut() = Some((key, made.clone()));
        Ok(Some(made))
    }

    /// Cuts `picture` (`pw` by `ph` pixels) into `n` strips across and sends each along its own
    /// path between the boxes `from` and `to` (x, y, width, height): the genie. Strips are
    /// `overlap` pixels taller than their share, so no seams show between them.
    #[allow(clippy::too_many_arguments)]
    fn strips(&self, kids: &VisualCollection, picture: &CompositionDrawingSurface, pw: u32, ph: u32, n: usize, from: (f32, f32, f32, f32), to: (f32, f32, f32, f32), path: &Path, linear: &LinearEasingFunction, overlap: f32) -> Result<()> {
        let c = &self.gfx.compositor;
        let ((fx, fy, fw, fh), (tx, ty, tw, th)) = (from, to);
        let (fcx, tcx) = (fx + fw / 2.0, tx + tw / 2.0);
        // The progress at each key frame, worked out once for all the strips.
        let progress: Vec<f32> = (0..=STEPS).map(|s| s as f32 / STEPS as f32).map(|t| match (genie(), path.minimizing) {
            (true, true) => ease(t),
            (true, false) => restore_path(t),
            // Plain shrink: quick to start, gentle to land, both ways.
            (false, true) => scale_ease(t),
            (false, false) => 1.0 - scale_ease(t),
        }).collect();
        let genie = genie();
        for i in 0..n {
            // This strip's rows of the picture: the shared picture, shifted up so they show.
            // Each strip keeps its rows' own size and is only scaled, which is cheap for the
            // graphics card: nothing is redrawn while the effect plays.
            let r0 = (i * ph as usize) / n;
            let r1 = (((i + 1) * ph as usize) / n).max(r0 + 1).min(ph as usize);
            let rows = (r1 - r0) as f32;
            let brush = c.CreateSurfaceBrushWithSurface(picture)?;
            brush.SetStretch(CompositionStretch::None)?;
            brush.SetHorizontalAlignmentRatio(0.0)?;
            brush.SetVerticalAlignmentRatio(0.0)?;
            brush.SetOffset(v2(0.0, -(r0 as f32)))?;
            let strip = c.CreateSpriteVisual()?;
            strip.SetBrush(&brush)?;
            // Soft edges: the funnel's sides come out smooth, not stepped.
            strip.SetBorderMode(CompositionBorderMode::Soft)?;

            // The bottom strip has none below it to overlap: taller, it would stick out a pixel
            // past the window's bottom edge.
            let overlap = if i + 1 == n { 0.0 } else { overlap };
            // Exactly where its own rows of the picture belong in the boxes (strips can hold a
            // row more or less than their neighbours): the strips together are the picture, not
            // a slightly shifted copy of it.
            let (ys, ye) = (fy + r0 as f32 * fh / ph as f32, ty + r0 as f32 * th / ph as f32);
            let (hs, he) = (rows * fh / ph as f32, rows * th / ph as f32);
            // Where the strip is and how wide, at progress p (0 = window, 1 = inside the icon),
            // and how many rows of the picture it shows: the overlap is more of the picture
            // below its own rows (the next strip's first ones), not its rows stretched taller,
            // which would leave the whole picture slightly soft.
            let at = |p: f32| -> (windows::Foundation::Numerics::Vector3, windows::Foundation::Numerics::Vector3, windows::Foundation::Numerics::Vector2) {
                // (Plain shrink: no bending, every strip moves as one picture into the icon.)
                let (bend, slide) = if genie { ((p / BEND).clamp(0.0, 1.0), ((p - BEND) / (1.0 - BEND)).clamp(0.0, 1.0)) } else { (0.0, p) };
                let y = ys + (ye - ys) * slide;
                let h = hs + (he - hs) * slide;
                // How close the strip is to the icon, shaped into a genie funnel: the top part
                // stays square, then the sides curve in (S-shaped) to the icon's width.
                let f = ((y + h / 2.0 - path.wy) / path.span).clamp(0.0, 1.0);
                let g = ((f - NECK_FROM) / (1.0 - NECK_FROM)).clamp(0.0, 1.0);
                let k = if genie { bend * g * g * g * (g * (g * 6.0 - 15.0) + 10.0) } else { p };
                let w = fw + (tw - fw) * k;
                let cx = fcx + (tcx - fcx) * k;
                let shown = rows + (overlap * rows / h.max(0.05)).min(rows);
                (v3(cx - w / 2.0, y, 0.0), v3(w / pw as f32, h / rows, 1.0), v2(pw as f32, shown))
            };
            let offset = c.CreateVector3KeyFrameAnimation()?;
            let size = c.CreateVector3KeyFrameAnimation()?;
            let extent = c.CreateVector2KeyFrameAnimation()?;
            for s in 0..=STEPS {
                let t = s as f32 / STEPS as f32;
                let (o, z, e) = at(progress[s]);
                offset.InsertKeyFrameWithEasingFunction(t, o, linear)?;
                size.InsertKeyFrameWithEasingFunction(t, z, linear)?;
                extent.InsertKeyFrameWithEasingFunction(t, e, linear)?;
            }
            let (o, z, e) = at(if path.minimizing { 0.0 } else { 1.0 });
            strip.SetOffset(o)?;
            strip.SetSize(e)?;
            strip.SetScale(z)?;
            for (prop, anim) in [("Offset", offset.cast::<CompositionAnimation>()?), ("Scale", size.cast::<CompositionAnimation>()?), ("Size", extent.cast::<CompositionAnimation>()?)] {
                anim.cast::<KeyFrameAnimation>()?.SetDuration(ms(duration_ms()))?;
                strip.StartAnimation(&HSTRING::from(prop), &anim)?;
            }
            kids.InsertAtTop(&strip)?;
        }
        Ok(())
    }

    /// The window's picture for the graphics card, with Windows 11's rounded corners cut into
    /// it (smooth-edged) when the window has them: every part of the effect, the still cover,
    /// the bending strips and the last sharp frame, then has the same corners.
    fn picture(&self, snap: &snapshot::Snap, win: RECT) -> Result<CompositionDrawingSurface> {
        self.gfx.image_surface(&self.shaped(snap, win), snap.w, snap.h)
    }

    /// The window's picture at the window's place.
    fn framed_picture(&self, picture: &CompositionDrawingSurface, x: f32, y: f32, w: f32, h: f32) -> Result<SpriteVisual> {
        let c = &self.gfx.compositor;
        let brush = c.CreateSurfaceBrushWithSurface(picture)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        let sprite = c.CreateSpriteVisual()?;
        sprite.SetBrush(&brush)?;
        sprite.SetOffset(v3(x, y, 0.0))?;
        sprite.SetSize(v2(w, h))?;
        Ok(sprite)
    }

    /// Shows the window's picture, still, exactly where the window was (the first frame of a
    /// minimize, up before the window itself disappears). Returns the picture for the strips.
    fn cover(&self, snap: &snapshot::Snap, win: RECT, icon: RECT) -> Result<CompositionDrawingSurface> {
        let (bx, by, bw, bh) = bounds(win, icon);
        let kids = self.gfx.root.Children()?;
        kids.RemoveAll()?;
        // A hand-over fade from an earlier restore may still be running.
        let _ = self.gfx.root.StopAnimation(&HSTRING::from("Opacity"));
        self.gfx.root.SetOpacity(1.0)?;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_DONE);
            let _ = KillTimer(self.hwnd, TIMER_HIDE);
        }
        let picture = self.picture(snap, win)?;
        let (x, y, w, h) = ((win.left - bx) as f32, (win.top - by) as f32, (win.right - win.left) as f32, (win.bottom - win.top) as f32);
        let shadow_box = self.gfx.compositor.CreateContainerVisual()?;
        kids.InsertAtTop(&shadow_box)?;
        if let Some((spic, _, _, m, off)) = self.shadow_picture(win, w, h, snap.dark)? {
            shadow_box.Children()?.InsertAtTop(&self.framed_picture(&spic, x - m, y - m + off, w + 2.0 * m, h + 2.0 * m)?)?;
        }
        *self.shade.borrow_mut() = Some(shadow_box);
        *self.sharp.borrow_mut() = None;
        kids.InsertAtTop(&self.framed_picture(&picture, x, y, w, h)?)?;
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, bx, by, bw, bh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        under_docks(self.hwnd);
        Ok(picture)
    }

    fn run(&self, snap: &snapshot::Snap, win: RECT, icon: RECT, minimizing: bool, picture: Option<CompositionDrawingSurface>) -> Result<CompositionDrawingSurface> {
        let c = &self.gfx.compositor;
        // The effect window covers the window and the icon.
        let (bx, by, bw, bh) = bounds(win, icon);
        let (wx, wy, ww, wh) = ((win.left - bx) as f32, (win.top - by) as f32, (win.right - win.left) as f32, (win.bottom - win.top) as f32);
        let (ix, iy, iw, ih) = ((icon.left - bx) as f32, (icon.top - by) as f32, (icon.right - icon.left) as f32, (icon.bottom - icon.top) as f32);
        // How far the funnel reaches: from the window's top down to the icon's top.
        let span = (iy - wy).max(1.0);

        let kids = self.gfx.root.Children()?;
        kids.RemoveAll()?;
        let linear = c.CreateLinearEasingFunction()?;
        // The plain shrink fades into the icon over its last quarter (and out of it, restoring):
        // all of it at once, so rows the strips overlap don't show as bands.
        let _ = self.gfx.root.StopAnimation(&HSTRING::from("Opacity"));
        self.gfx.root.SetOpacity(1.0)?;
        if !genie() {
            let fade = c.CreateScalarKeyFrameAnimation()?;
            for s in 0..=STEPS {
                let t = s as f32 / STEPS as f32;
                let p = if minimizing { scale_ease(t) } else { 1.0 - scale_ease(t) };
                fade.InsertKeyFrameWithEasingFunction(t, (1.0 - (p - 0.75) / 0.25).clamp(0.0, 1.0), &linear)?;
            }
            fade.SetDuration(ms(duration_ms()))?;
            self.gfx.root.SetOpacity(if minimizing { 1.0 } else { 0.0 })?;
            self.gfx.root.StartAnimation(&HSTRING::from("Opacity"), &fade)?;
        }
        // The picture goes to the graphics card once; each strip shows its own rows of it.
        let picture = match picture {
            Some(p) => p,
            None => self.picture(snap, win)?,
        };
        let path = Path { wy, span, minimizing };
        // The window's shadow, in strips of its own that take the same paths as the window's:
        // it bends and shrinks into the icon with the window, and grows back out with it.
        let shadow_box = c.CreateContainerVisual()?;
        kids.InsertAtTop(&shadow_box)?;
        if let Some((spic, sw, sh, m, off)) = self.shadow_picture(win, ww, wh, snap.dark)? {
            let (kw, kh) = (iw / ww, ih / wh);
            let from = (wx - m, wy - m + off, ww + 2.0 * m, wh + 2.0 * m);
            let to = (ix - m * kw, iy + (off - m) * kh, (ww + 2.0 * m) * kw, (wh + 2.0 * m) * kh);
            let n = ((from.3 / 12.0) as usize).clamp(16, 96).min(sh as usize).max(1);
            self.strips(&shadow_box.Children()?, &spic, sw, sh, n, from, to, &path, &linear, 0.0)?;
        }
        *self.shade.borrow_mut() = Some(shadow_box);
        let n = ((wh / STRIP_PX) as usize).clamp(24, MAX_STRIPS).min(snap.h as usize).max(1);
        self.strips(&kids, &picture, snap.w, snap.h, n, (wx, wy, ww, wh), (ix, iy, iw, ih), &path, &linear, 1.0)?;
        if !minimizing {
            // The strips overlap a pixel and sit at in-between positions (no seams while they
            // move), which leaves the opened-out window slightly soft. On the very last frame a
            // single picture, exactly over the window and pixel for pixel, takes their place,
            // so the hand-over to the window itself is sharp to sharp.
            let sharp = self.framed_picture(&picture, wx, wy, ww, wh)?;
            sharp.SetOpacity(0.0)?;
            let show = c.CreateScalarKeyFrameAnimation()?;
            show.InsertKeyFrame(0.0, 0.0)?;
            show.InsertKeyFrameWithEasingFunction(0.985, 0.0, &linear)?;
            show.InsertKeyFrameWithEasingFunction(1.0, 1.0, &linear)?;
            show.SetDuration(ms(duration_ms()))?;
            sharp.StartAnimation(&HSTRING::from("Opacity"), &show)?;
            kids.InsertAtTop(&sharp)?;
            *self.sharp.borrow_mut() = Some(sharp);
        } else {
            *self.sharp.borrow_mut() = None;
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, bx, by, bw, bh, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
        under_docks(self.hwnd);
        // The restore cover stays under the effect.
        if let Some((bd, _)) = self.backdrop.as_ref() {
            unsafe {
                let _ = SetWindowPos(*bd, self.hwnd, 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
            }
        }
        // Fade the last bit as it disappears into the icon (or appears out of it).
        let fade = c.CreateScalarKeyFrameAnimation()?;
        if minimizing {
            fade.InsertKeyFrame(0.0, 1.0)?;
            fade.InsertKeyFrame(0.85, 1.0)?;
            fade.InsertKeyFrame(1.0, 0.0)?;
        } else {
            fade.InsertKeyFrame(0.0, 0.0)?;
            fade.InsertKeyFrame(0.08, 1.0)?;
            fade.InsertKeyFrame(1.0, 1.0)?;
        }
        fade.SetDuration(ms(duration_ms()))?;
        self.gfx.root.StartAnimation(&HSTRING::from("Opacity"), &fade)?;
        unsafe {
            SetTimer(self.hwnd, TIMER_DONE, duration_ms() + 30, None);
        }
        Ok(picture)
    }
}

/// Where the effect window goes: over both the window and its icon.
fn bounds(win: RECT, icon: RECT) -> (i32, i32, i32, i32) {
    // With room around the window for its shadow.
    let m = shadow_reach(win);
    let bx = win.left.min(icon.left) - m;
    let by = win.top.min(icon.top) - m;
    (bx, by, win.right.max(icon.right) + m - bx, win.bottom.max(icon.bottom) + m - by)
}

/// Where a minimized window will reappear.
fn restored_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(hwnd, &mut wp).ok()?;
        let mon = MonitorFromRect(&wp.rcNormalPosition, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        if wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0 {
            return Some(mi.rcWork);
        }
        // The saved position is relative to the work area, not the screen.
        let (dx, dy) = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
        let r = wp.rcNormalPosition;
        Some(RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy })
    }
}

/// With HARBOR_LAMP_LOG set, notes how long the effect took to start (in %TEMP%).
pub fn log(line: &str) {
    if logging() {
        crate::tray::append_capped(&std::env::temp_dir().join("harbor-lamp.log"), line, true);
    }
}

/// HARBOR_LAMP_LOG is set (read once): worth putting a log line together.
pub fn logging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("HARBOR_LAMP_LOG").is_some())
}

// ---------------------------------------------------------------- maximize / un-maximize

thread_local! {
    /// Each window's last visible rectangle and whether it was maximized or minimized, to tell
    /// a maximize or un-maximize from any other move.
    static PLACES: RefCell<std::collections::HashMap<isize, (RECT, bool, bool)>> = RefCell::new(std::collections::HashMap::new());
}

fn frame_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut r = RECT::default();
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            GetWindowRect(hwnd, &mut r).ok()?;
        }
        Some(r)
    }
}

/// A window moved or resized: true if it has just been maximized or un-maximized (its look
/// changed: the caller takes a fresh picture of it, for its minimize).
///
/// The dock plays no effect for it: Windows' own zoom does.
pub fn on_moved(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let Some(now) = frame_rect(hwnd) else { return false };
        let (zoomed, iconic) = (IsZoomed(hwnd).as_bool(), IsIconic(hwnd).as_bool());
        let before = PLACES.with(|p| p.borrow_mut().insert(hwnd.0 as isize, (now, zoomed, iconic)));
        let Some((_, was_zoomed, was_iconic)) = before else { return false };
        // Only a switch between maximized and normal (minimizing and restoring are the lamp's).
        !iconic && !was_iconic && zoomed != was_zoomed
    }
}

/// Forgets windows that are gone.
pub fn forget_gone() {
    PLACES.with(|p| p.borrow_mut().retain(|k, _| unsafe { IsWindow(HWND(*k as *mut _)) }.as_bool()));
}
