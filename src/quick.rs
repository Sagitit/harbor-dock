//! The dock's own Quick Settings: a glass panel that rises out of the dock above the network,
//! sound and battery icons, with Wi-Fi, Bluetooth and mute switches, brightness and volume
//! sliders, and the battery.
//!
//! Wi-Fi and Bluetooth are switched with Windows' radio controls, brightness is set on the
//! monitor itself (DDC/CI; the slider only shows when the monitor answers). Those can take a
//! moment, so they run on a helper thread and the panel redraws when they're done.

use crate::diagnostics::{self, BrightnessError, BrightnessEvent, BrightnessScope, Operation, Outcome};
use crate::gfx::{Engine, Gfx, v2};
use crate::power::ConfiguredMode;
use crate::tiles::Tile;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Graphics::SizeInt32;
use windows::UI::Color;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

// Layout, in DIPs.
const W: f32 = 360.0;
const SIDE: f32 = 16.0;
const TILE_Y: f32 = 16.0;
const TILE_H: f32 = 48.0;
const TILE_GAP: f32 = 12.0;
const LABEL_H: f32 = 24.0;
/// One row of tiles with their names.
const PITCH: f32 = TILE_H + LABEL_H + 8.0;
/// The "Add" title over the tiles you can add, while editing.
const ADD_H: f32 = 28.0;
const SLIDER_H: f32 = 48.0;
const FOOT_H: f32 = 48.0;
const RADIUS: f32 = 8.0;

fn panel_scale(dpi: f32, width: i32, height: i32, content_height: f32) -> f32 {
    dpi.min(width as f32 / W).min(height as f32 / content_height)
}

const TIMER_HIDE: usize = 1;
const TIMER_POLL: usize = 2;
/// Each step of the change into (or out of) choosing tiles.
const TIMER_EDIT: usize = 3;
/// How long that change takes (ms).
fn edit_ms() -> f32 {
    crate::motion::msf(320.0, crate::motion::Kind::Popup)
}
const WM_MOUSELEAVE: u32 = 0x02A3;
/// The helper thread finished something: redraw.
const WM_APP_LIVE: u32 = WM_APP + 1;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Slider {
    /// The brightness of a display (which one: its handle, so a drag stays on that display
    /// even if the list of displays changes meanwhile).
    Brightness(isize),
    Volume,
    Mic,
}

/// What on_click asks the window to do: choose the speakers, or the microphone.
const SPEAKERS: &str = "#speakers";
const MICS: &str = "#mics";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    /// One of your tiles (index into the ones shown).
    Tile(usize),
    /// While editing: a tile you could add.
    Spare(usize),
    /// The pencil: edit the tiles (or finish editing).
    Edit,
    Icon(Slider),
    Track(Slider),
    /// The arrow by the volume (or microphone) slider: choose the speakers (or microphone).
    Devices(Slider),
    Battery,
    Settings,
    /// The power button: Lock, Sleep, Sign out, Restart, Shut down.
    Power,
}

/// What the helper thread found out.
#[derive(Clone, Default)]
struct Live {
    /// Radio on/off; None when there's no such radio (or Windows won't say).
    wifi: Option<bool>,
    bluetooth: Option<bool>,
    /// How you're online: the Wi-Fi network's name, or "Ethernet" for a cable.
    network: String,
    /// The Bluetooth devices connected now (their names).
    paired: Vec<String>,
    /// The displays whose brightness can be set (left to right): which, and how bright 0..1.
    brightness: Vec<(isize, f32)>,
}

static LIVE: Mutex<Live> = Mutex::new(Live { wifi: None, bluetooth: None, network: String::new(), paired: Vec::new(), brightness: Vec::new() });
static PANEL: AtomicIsize = AtomicIsize::new(0);
/// Brightness waiting to be sent to the displays: which display, how bright.
static BRIGHT_WANT: Mutex<Vec<(isize, f32)>> = Mutex::new(Vec::new());
static BRIGHT_BUSY: AtomicBool = AtomicBool::new(false);
/// Counts the openings of Quick Settings: a slow reading from an earlier one is thrown away.
static OPENING: AtomicUsize = AtomicUsize::new(0);

fn live() -> Live {
    LIVE.lock().map(|l| l.clone()).unwrap_or_default()
}

fn tell_panel() {
    let h = PANEL.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), WM_APP_LIVE, WPARAM(0), LPARAM(0));
        }
    }
}

/// On the helper thread: Windows' radios, as (Wi-Fi, Bluetooth).
fn read_radios() -> (Option<bool>, Option<bool>) {
    use windows::Devices::Radios::*;
    let mut out = (None, None);
    let Ok(list) = Radio::GetRadiosAsync().and_then(|a| a.get()) else { return out };
    for r in list {
        let on = r.State().map(|s| s == RadioState::On).ok();
        match r.Kind() {
            Ok(k) if k == RadioKind::WiFi => out.0 = out.0.or(on),
            Ok(k) if k == RadioKind::Bluetooth => out.1 = out.1.or(on),
            _ => {}
        }
    }
    out
}

fn read_network() -> String {
    use windows::Networking::Connectivity::NetworkInformation;
    let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else { return String::new() };
    if p.IsWlanConnectionProfile().unwrap_or(false) {
        return p.ProfileName().map(|n| n.to_string()).unwrap_or_default();
    }
    // Online through a cable (IANA type 6 is Ethernet).
    match p.NetworkAdapter().and_then(|a| a.IanaInterfaceType()) {
        Ok(6) => "Ethernet".into(),
        _ => String::new(),
    }
}

/// The names of the Bluetooth devices connected now (classic and low-energy).
fn read_paired() -> Vec<String> {
    use windows::Devices::Bluetooth::{BluetoothConnectionStatus, BluetoothDevice, BluetoothLEDevice};
    use windows::Devices::Enumeration::DeviceInformation;
    let mut names: Vec<String> = Vec::new();
    let selectors = [
        BluetoothDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected),
        BluetoothLEDevice::GetDeviceSelectorFromConnectionStatus(BluetoothConnectionStatus::Connected),
    ];
    for sel in selectors.into_iter().flatten() {
        if let Ok(list) = DeviceInformation::FindAllAsyncAqsFilter(&sel).and_then(|a| a.get()) {
            for d in list {
                if let Ok(n) = d.Name() {
                    let n = n.to_string();
                    if !n.is_empty() && !names.contains(&n) {
                        names.push(n);
                    }
                }
            }
        }
    }
    names
}

/// A tile's name, kept short enough to fit under it.
fn short(name: &str) -> String {
    const MAX: usize = 15;
    if name.chars().count() <= MAX { name.into() } else { format!("{}…", name.chars().take(MAX - 1).collect::<String>().trim_end()) }
}

/// Runs `f` with the monitor's DDC/CI handles.
fn with_monitor<R>(hmon: isize, f: impl FnOnce(HANDLE) -> R) -> std::result::Result<R, BrightnessError> {
    use windows::Win32::Devices::Display::*;
    unsafe {
        let hmon = HMONITOR(hmon as *mut _);
        let mut n = 0u32;
        GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut n).map_err(|e| BrightnessError::MonitorCount(e.code().0 as u32))?;
        if n == 0 {
            return Err(BrightnessError::NoPhysicalMonitor);
        }
        let mut mons = vec![PHYSICAL_MONITOR::default(); n as usize];
        GetPhysicalMonitorsFromHMONITOR(hmon, &mut mons).map_err(|e| BrightnessError::MonitorHandles(e.code().0 as u32))?;
        let r = f(mons[0].hPhysicalMonitor);
        let _ = DestroyPhysicalMonitors(&mons);
        Ok(r)
    }
}

fn read_brightness(hmon: isize) -> std::result::Result<f32, BrightnessError> {
    use windows::Win32::Devices::Display::*;
    with_monitor(hmon, |h| unsafe {
        let (mut lo, mut cur, mut hi) = (0u32, 0u32, 0u32);
        if GetMonitorBrightness(h, &mut lo, &mut cur, &mut hi) == 0 {
            return Err(BrightnessError::Read(GetLastError().0));
        }
        if hi <= lo || !(lo..=hi).contains(&cur) {
            return Err(BrightnessError::InvalidRange);
        }
        Ok((cur - lo) as f32 / (hi - lo) as f32)
    })?
}

/// The displays, left to right.
fn all_displays() -> Vec<isize> {
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC};
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, r: *mut RECT, list: LPARAM) -> BOOL {
        let list = unsafe { &mut *(list.0 as *mut Vec<(i32, isize)>) };
        list.push((unsafe { (*r).left }, h.0 as isize));
        TRUE
    }
    let mut list: Vec<(i32, isize)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut list as *mut _ as isize));
    }
    list.sort_by_key(|d| d.0);
    list.into_iter().map(|d| d.1).collect()
}

/// Reads everything again on the helper thread, then redraws the panel. `displays`: the
/// ones whose brightness to read.
fn refresh_async(displays: Vec<isize>, scope: BrightnessScope) {
    let opening = OPENING.load(Ordering::Relaxed);
    let probe = diagnostics::begin_brightness(scope, displays.len());
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let (wifi, bluetooth) = read_radios();
        let network = read_network();
        let paired = read_paired();
        if let Ok(mut l) = LIVE.lock() {
            l.wifi = wifi;
            l.bluetooth = bluetooth;
            l.network = network;
            l.paired = paired;
        }
        tell_panel();
        // The monitors are slowest to answer (and only some can).
        let brightness: Vec<(isize, f32)> = displays.into_iter().enumerate().filter_map(|(i, h)| {
            let display = i + 1;
            diagnostics::record_brightness(probe, BrightnessEvent::Reading(display));
            let result = read_brightness(h);
            diagnostics::record_brightness(probe, BrightnessEvent::Result { display, error: result.as_ref().err().copied() });
            result.ok().map(|level| (h, level))
        }).collect();
        let sliders = brightness.len();
        // Only for the opening that asked (the settings, or the screens, may differ now).
        let applied = if let Ok(mut l) = LIVE.lock() && OPENING.load(Ordering::Relaxed) == opening {
            l.brightness = brightness;
            true
        } else {
            false
        };
        diagnostics::record_brightness(probe, BrightnessEvent::Finished { sliders, applied });
        tell_panel();
    });
}

/// Turns Wi-Fi (`wifi`) or Bluetooth on or off.
fn switch_radio(wifi: bool, on: bool) {
    let activity = diagnostics::begin_activity(if wifi { Operation::Wifi } else { Operation::Bluetooth });
    if let Ok(mut l) = LIVE.lock() {
        // Show it switched straight away; the real state follows.
        if wifi { l.wifi = Some(on) } else { l.bluetooth = Some(on) }
    }
    std::thread::spawn(move || {
        use windows::Devices::Radios::*;
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let want = if wifi { RadioKind::WiFi } else { RadioKind::Bluetooth };
        let _ = Radio::RequestAccessAsync().and_then(|a| a.get());
        if let Ok(list) = Radio::GetRadiosAsync().and_then(|a| a.get()) {
            for r in list {
                if r.Kind().is_ok_and(|k| k == want) {
                    let _ = r.SetStateAsync(if on { RadioState::On } else { RadioState::Off }).and_then(|a| a.get());
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        // Read everything first: the panel paints from the same lock, so hold it only to store.
        let (w, b) = read_radios();
        let confirmed = if wifi { w } else { b };
        diagnostics::finish_activity(activity, confirmed.map_or(Outcome::Unavailable, |state| Outcome::result(state == on)));
        let (network, paired) = (read_network(), read_paired());
        if let Ok(mut l) = LIVE.lock() {
            l.wifi = w;
            l.bluetooth = b;
            l.network = network;
            l.paired = paired;
        }
        tell_panel();
    });
}

/// Asks a monitor for a brightness; while they're busy, only the latest wish for each is kept.
fn set_brightness(hmon: isize, level: f32) {
    if let Ok(mut l) = LIVE.lock() {
        if let Some(b) = l.brightness.iter_mut().find(|b| b.0 == hmon) {
            b.1 = level;
        }
    }
    if let Ok(mut w) = BRIGHT_WANT.lock() {
        w.retain(|b| b.0 != hmon);
        w.push((hmon, level));
    }
    if BRIGHT_BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        use windows::Win32::Devices::Display::*;
        loop {
            let next = BRIGHT_WANT.lock().ok().and_then(|mut w| (!w.is_empty()).then(|| w.remove(0)));
            let Some((hmon, level)) = next else { break };
            let _ = with_monitor(hmon, |h| unsafe {
                let (mut lo, mut cur, mut hi) = (0u32, 0u32, 0u32);
                if GetMonitorBrightness(h, &mut lo, &mut cur, &mut hi) != 0 && hi > lo {
                    let v = lo + ((hi - lo) as f32 * level).round() as u32;
                    SetMonitorBrightness(h, v);
                }
            });
            // Nothing left: stop, but look once more after saying so (a wish that came just
            // then saw this worker busy and left it to us).
            if BRIGHT_WANT.lock().map_or(true, |w| w.is_empty()) {
                BRIGHT_BUSY.store(false, Ordering::Release);
                if BRIGHT_WANT.lock().map_or(true, |w| w.is_empty()) || BRIGHT_BUSY.swap(true, Ordering::AcqRel) {
                    break;
                }
            }
        }
    });
}

struct Quick {
    hwnd: HWND,
    gfx: Gfx,
    panel: ContainerVisual,
    /// The panel's contents, and their picture.
    content: SpriteVisual,
    brush: CompositionSurfaceBrush,
    surface: CompositionDrawingSurface,
    /// Its smooth rounded corners and outline.
    round: crate::gfx::Rounded,
    /// Where the window and panel are, and the panel growing out of the island.
    stage: crate::morph::Stage,
    /// The icons clicked, as their highlight on screen: the panel grows out of it.
    from: RECT,
    /// How round the shape it grows from is (pixels).
    from_r: f32,
    dwrite: IDWriteFactory,
    hover: Option<Hit>,
    /// The slider being dragged.
    sliding: Option<Slider>,
    tracking: bool,
    zone: RECT,
    dock_top: i32,
    monitor: isize,
    s: f32,
    fitted: bool,
    /// Sliders laid out (brightness only when the monitor answers).
    sliders: Vec<Slider>,
    /// Last sound level drawn (to notice changes made elsewhere).
    volume: Option<(f32, bool)>,
    /// Your tiles, in order.
    tiles: Vec<crate::tiles::Tile>,
    /// Choosing which tiles to show.
    editing: bool,
    /// How far it is drawn into choosing tiles (0: not, 1: fully), which follows `editing`.
    edit_t: f32,
    /// Changing into or out of choosing tiles: since when, and from where.
    edit_anim: Option<(std::time::Instant, f32)>,
    /// How much of the "Add" section the picture is laid out with (all of it while changing).
    add_open: f32,
    /// Cuts the picture's top part off above the sliders while the panel changes size.
    cut: InsetClip,
    /// The picture's bottom part (sliders and footer), on the panel's bottom while it changes.
    lower: SpriteVisual,
    open: bool,
    /// The power menu is up over it (it stays open meanwhile).
    menu_up: bool,
    /// Redraws once per frame of the screen while something moves.
    frames: crate::frames::FrameClock,
    /// Tiles gliding to new places (added, taken away or moved): where each started (window
    /// pixels, in the new layout), and since when.
    moves: Vec<(crate::tiles::Tile, D2D_RECT_F)>,
    move_anim: Option<std::time::Instant>,
    /// The panel is changing height with them (its picture is held by the bottom meanwhile).
    move_grows: bool,
    /// Where the "Add" heading started from as they glide (window pixels, new layout).
    add_from: Option<f32>,
    /// A tile held down while choosing tiles: dragged, it moves to where it's dropped.
    drag: Option<Drag>,
    /// What it shows (from Settings, read as it opens).
    opts: Opts,
    /// The microphone's level and whether it's muted (None: no microphone).
    mic: Option<(f32, bool)>,
    power_mode: Option<ConfiguredMode>,
    /// None when no active screen supports HDR.
    hdr: Option<bool>,
}

/// What Quick Settings shows (from Settings).
#[derive(Clone, Copy, PartialEq)]
struct Opts {
    brightness: bool,
    brightness_all: bool,
    volume: bool,
    mic: bool,
    devices: bool,
    battery: bool,
}

impl Opts {
    fn load() -> Opts {
        let c = crate::config::Config::load().0;
        Opts { brightness: c.qs_brightness, brightness_all: c.qs_brightness_all, volume: c.qs_volume, mic: c.qs_mic, devices: c.qs_devices, battery: c.qs_battery }
    }

    fn brightness_scope(self) -> BrightnessScope {
        match (self.brightness, self.brightness_all) {
            (false, _) => BrightnessScope::Disabled,
            (true, true) => BrightnessScope::AllDisplays,
            (true, false) => BrightnessScope::CurrentDisplay,
        }
    }
}

/// A tile being dragged to a new place.
#[derive(Clone, Copy)]
struct Drag {
    tile: crate::tiles::Tile,
    /// Where the mouse went down, and where on the tile.
    down: (f32, f32),
    grab: (f32, f32),
    /// Where the mouse is now.
    at: (f32, f32),
    /// It has moved far enough to be a drag (not a click).
    started: bool,
}

/// A tile gliding to its new place takes this long (ms).
fn tile_ms() -> f32 {
    crate::motion::msf(260.0, crate::motion::Kind::Popup)
}

fn lerp_rect(a: D2D_RECT_F, b: D2D_RECT_F, t: f32) -> D2D_RECT_F {
    let l = |x: f32, y: f32| x + (y - x) * t;
    D2D_RECT_F { left: l(a.left, b.left), top: l(a.top, b.top), right: l(a.right, b.right), bottom: l(a.bottom, b.bottom) }
}

/// Posted once per frame of the screen while something moves.
const WM_APP_FRAME: u32 = WM_APP + 2;

thread_local! {
    static WIN: RefCell<Option<Quick>> = const { RefCell::new(None) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
}

fn with<R>(f: impl FnOnce(&mut Quick) -> R) -> Option<R> {
    WIN.with(|w| {
        let mut b = w.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

pub fn is_open() -> bool {
    WIN.with(|w| w.try_borrow().ok().is_some_and(|w| w.as_ref().is_some_and(|c| c.open)))
}

/// Where the open panel is on screen (None while closed).
pub fn open_at() -> Option<RECT> {
    WIN.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().filter(|c| c.open).map(|c| c.stage.panel())))
}

/// The network / sound / battery icons were clicked. The panel grows out of `from`, their
/// highlight on screen (corners `from_r` pixels round).
pub fn toggle(engine: &Rc<Engine>, zone: RECT, dock_top: i32, from: RECT, from_r: f32) {
    if is_open() {
        close();
    } else {
        open(engine, zone, dock_top, from, from_r);
    }
}

pub fn close() {
    let hwnd = with(|c| {
        if !c.open {
            return None;
        }
        c.open = false;
        c.sliding = None;
        // A change into or out of choosing tiles stops where it is (its picture stays whole
        // while it fades); opening again puts it right.
        if c.edit_anim.take().is_some() {
            unsafe {
                let _ = KillTimer(c.hwnd, TIMER_EDIT);
            }
        }
        // Tiles on the move stop where they're going; one being dragged is dropped in place.
        if c.drag.take().is_some_and(|d| d.started) {
            crate::tiles::save(&c.tiles);
        }
        c.finish_moves();
        c.frames.stop();
        c.stage.grow(c.hwnd, &c.gfx.compositor, &c.glass(), false);
        Some(c.hwnd)
    })
    .flatten();
    if let Some(h) = hwnd {
        unsafe {
            // A slider or tile held when it closed (say, by Esc) lets go of the mouse.
            if GetCapture() == h {
                let _ = ReleaseCapture();
            }
            let _ = KillTimer(h, TIMER_POLL);
            SetTimer(h, TIMER_HIDE, crate::morph::close_ms() + 10, None);
        }
    }
    hook(false);
    // The dock's system icons stop being lit.
    crate::tray::changed();
}

fn open(engine: &Rc<Engine>, zone: RECT, dock_top: i32, from: RECT, from_r: f32) {
    if WIN.with(|w| w.borrow().is_none()) {
        let Some(c) = create(engine) else { return };
        PANEL.store(c.hwnd.0 as isize, Ordering::Relaxed);
        WIN.with(|w| *w.borrow_mut() = Some(c));
    }
    let hwnd = with(|c| {
        c.zone = zone;
        c.from = from;
        c.from_r = from_r;
        c.dock_top = dock_top;
        c.monitor = unsafe { MonitorFromRect(&zone, MONITOR_DEFAULTTONEAREST) }.0 as isize;
        c.hover = None;
        c.sliding = None;
        c.open = true;
        c.volume = crate::status::volume();
        c.power_mode = ConfiguredMode::read();
        c.hdr = crate::tiles::hdr();
        diagnostics::record_operation(Operation::QuickSettings, Outcome::Succeeded);
        diagnostics::record_operation(Operation::PowerMode, Outcome::availability(c.power_mode.is_some()));
        diagnostics::record_operation(Operation::Hdr, match c.hdr {
            Some(true) => Outcome::Enabled,
            Some(false) => Outcome::Disabled,
            None => Outcome::Unavailable,
        });
        diagnostics::record_operation(Operation::AudioOutput, Outcome::availability(c.volume.is_some()));
        OPENING.fetch_add(1, Ordering::Relaxed);
        c.opts = Opts::load();
        c.mic = crate::audio::mic();
        diagnostics::record_operation(Operation::Microphone, Outcome::availability(c.mic.is_some()));
        // Only the displays it shows now (the setting, or the screens, may have changed).
        let shown = c.displays();
        if let Ok(mut l) = LIVE.lock() {
            l.brightness.retain(|b| shown.contains(&b.0));
        }
        c.tiles = crate::tiles::chosen();
        c.editing = false;
        c.drag = None;
        c.finish_moves();
        c.finish_edit();
        c.edit_t = 0.0;
        c.add_open = 0.0;
        c.layout();
        c.draw();
        unsafe {
            let _ = KillTimer(c.hwnd, TIMER_HIDE);
            SetTimer(c.hwnd, TIMER_POLL, 1000, None);
        }
        c.stage.grow(c.hwnd, &c.gfx.compositor, &c.glass(), true);
        refresh_async(shown, c.opts.brightness_scope());
        c.hwnd
    });
    let Some(hwnd) = hwnd else { return };
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    hook(true);
}

fn create(engine: &Rc<Engine>) -> Option<Quick> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockQuickSettings"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
            w!("HarborDockQuickSettings"),
            w!("Quick settings"),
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
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
        let no_round = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as *const _, 4);
        let gfx = Gfx::new(engine, hwnd).ok()?;
        let c = gfx.compositor.clone();
        let panel = c.CreateContainerVisual().ok()?;
        let (dark, _) = crate::settings::theme();
        if let Ok(backdrop) = c.CreateHostBackdropBrush() {
            let blur = c.CreateSpriteVisual().ok()?;
            let _ = blur.SetBrush(&backdrop);
            let _ = blur.SetRelativeSizeAdjustment(v2(1.0, 1.0));
            panel.Children().ok()?.InsertAtTop(&blur).ok()?;
        }
        let tint = crate::gfx::panel_tint(dark);
        let fill = c.CreateSpriteVisual().ok()?;
        let _ = fill.SetBrush(&c.CreateColorBrushWithColor(tint).ok()?);
        let _ = fill.SetRelativeSizeAdjustment(v2(1.0, 1.0));
        panel.Children().ok()?.InsertAtTop(&fill).ok()?;
        let surface = gfx.new_surface(1.0, 1.0).ok()?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface).ok()?;
        let _ = brush.SetStretch(CompositionStretch::None);
        let _ = brush.SetHorizontalAlignmentRatio(0.0);
        let _ = brush.SetVerticalAlignmentRatio(0.0);
        let sprite = c.CreateSpriteVisual().ok()?;
        let _ = sprite.SetBrush(&brush);
        let _ = sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0));
        // While the panel changes size for choosing tiles, the top of the picture rides on the
        // panel's top (cut off above the sliders) and its bottom, the sliders and footer, on
        // the panel's bottom: the compositor moves them every frame the screen shows.
        let cut = c.CreateInsetClip().ok()?;
        let _ = sprite.SetClip(&cut);
        panel.Children().ok()?.InsertAtTop(&sprite).ok()?;
        let lower_brush = c.CreateSurfaceBrushWithSurface(&surface).ok()?;
        let _ = lower_brush.SetStretch(CompositionStretch::None);
        let _ = lower_brush.SetHorizontalAlignmentRatio(0.0);
        let _ = lower_brush.SetVerticalAlignmentRatio(1.0);
        let lower = c.CreateSpriteVisual().ok()?;
        let _ = lower.SetBrush(&lower_brush);
        let _ = lower.SetIsVisible(false);
        if let Ok(ex) = c.CreateExpressionAnimationWithExpression(&HSTRING::from("Vector3(0, p.Size.Y - this.Target.Size.Y, 0)")) {
            let _ = ex.SetReferenceParameter(&HSTRING::from("p"), &panel);
            let _ = lower.StartAnimation(&HSTRING::from("Offset"), &ex);
        }
        // It fades with the rest of the contents.
        if let Ok(ex) = c.CreateExpressionAnimationWithExpression(&HSTRING::from("s.Opacity")) {
            let _ = ex.SetReferenceParameter(&HSTRING::from("s"), &sprite);
            let _ = lower.StartAnimation(&HSTRING::from("Opacity"), &ex);
        }
        panel.Children().ok()?.InsertAtTop(&lower).ok()?;
        gfx.root.Children().ok()?.InsertAtTop(&panel).ok()?;
        let stage = crate::morph::Stage::new(&c).ok()?;
        let dwrite = gfx.dwrite();
        Some(Quick {
            hwnd,
            gfx,
            round: crate::gfx::Rounded::new(&panel),
            panel,
            content: sprite,
            brush,
            cut,
            lower,
            surface,
            stage,
            from: RECT::default(),
            from_r: 0.0,
            dwrite,
            hover: None,
            sliding: None,
            tracking: false,
            zone: RECT::default(),
            dock_top: 0,
            monitor: 0,
            s: 1.0,
            fitted: false,
            sliders: Vec::new(),
            volume: None,
            tiles: Vec::new(),
            editing: false,
            edit_t: 0.0,
            edit_anim: None,
            add_open: 0.0,
            open: false,
            menu_up: false,
            frames: crate::frames::FrameClock::new(),
            moves: Vec::new(),
            move_anim: None,
            move_grows: false,
            add_from: None,
            drag: None,
            opts: Opts { brightness: true, brightness_all: true, volume: true, mic: true, devices: true, battery: true },
            mic: None,
            power_mode: None,
            hdr: None,
        })
    }
}

impl Quick {
    fn tile_available(&self, tile: Tile) -> bool {
        tile != Tile::Hdr || self.hdr.is_some()
    }

    /// Keep the saved index when a capability hides a tile, so an edit targets the right one.
    fn visible_tiles(&self) -> impl Iterator<Item = (usize, Tile)> + '_ {
        self.tiles.iter().copied().enumerate().filter(|&(_, tile)| self.tile_available(tile))
    }

    /// The tiles you could add (while editing).
    fn spares(&self) -> Vec<Tile> {
        crate::tiles::ALL.iter().copied().filter(|&tile| self.tile_available(tile) && !self.tiles.contains(&tile)).collect()
    }

    fn rows(n: usize) -> f32 {
        n.div_ceil(3) as f32
    }

    /// Where the "Add" section starts (while editing).
    fn spares_y(&self) -> f32 {
        TILE_Y + Self::rows(self.visible_tiles().count()) * PITCH
    }

    /// How tall the "Add" section is, fully open.
    fn add_h(&self) -> f32 {
        ADD_H + Self::rows(self.spares().len()) * PITCH
    }

    fn sliders_y(&self) -> f32 {
        self.spares_y() + self.add_h() * self.add_open + 4.0
    }

    fn height(&self) -> f32 {
        self.foot_y() + FOOT_H
    }

    fn foot_y(&self) -> f32 {
        self.sliders_y() + SLIDER_H * self.sliders.len() as f32 + 8.0
    }

    /// The layers that move as it opens and closes.
    fn glass(&self) -> crate::morph::Glass<'_> {
        crate::morph::Glass { panel: &self.panel, content: &self.content, brush: &self.brush, round: &self.round }
    }

    /// The displays whose brightness it shows: every one, or the one it opens on (none if
    /// brightness is turned off in Settings).
    fn displays(&self) -> Vec<isize> {
        match self.opts.brightness_scope() {
            BrightnessScope::Disabled => Vec::new(),
            BrightnessScope::AllDisplays => all_displays(),
            BrightnessScope::CurrentDisplay => vec![self.monitor],
        }
    }

    /// The sliders it shows: brightness for each display that allows it, volume, microphone.
    fn wanted_sliders(&self) -> Vec<Slider> {
        let shown = self.displays();
        let mut v: Vec<Slider> = live().brightness.iter().filter(|b| shown.contains(&b.0)).map(|b| Slider::Brightness(b.0)).collect();
        if self.opts.volume {
            v.push(Slider::Volume);
        }
        if self.opts.mic && self.mic.is_some() {
            v.push(Slider::Mic);
        }
        v
    }

    /// Centred above the icons it belongs to, bottom just above the dock, in a window that also
    /// holds the island it grows from (and room for brightness sliders, which can turn up just
    /// after it opens). Returns true if the window moved.
    fn layout(&mut self) -> bool {
        self.sliders = self.wanted_sliders();
        let have = self.sliders.iter().filter(|s| matches!(s, Slider::Brightness(_))).count();
        let may_come = self.displays().len().saturating_sub(have);
        unsafe {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(MonitorFromRect(&self.zone, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
                return false;
            }
            let screen = mi.rcMonitor;
            let probe = WindowFromPoint(POINT { x: (self.zone.left + self.zone.right) / 2, y: (self.zone.top + self.zone.bottom) / 2 });
            let dpi = GetDpiForWindow(probe).max(96) as f32 / 96.0;
            let margin = (8.0 * dpi).round() as i32;
            let bottom = (self.dock_top.min(screen.bottom) - (10.0 * dpi).round() as i32).max(screen.top + 1);
            let width = (screen.right - screen.left - 2 * margin).max(1);
            let height = (bottom - screen.top - margin).max(1);
            self.s = panel_scale(dpi, width, height, self.height());
            self.fitted = self.s < dpi;
            let s = self.s;
            let (w, h) = ((W * s).round().max(1.0) as i32, (self.height() * s).round().max(1.0) as i32);
            let centre = (self.zone.left + self.zone.right) / 2;
            let x = crate::gfx::fit(centre - w / 2, screen.left + margin, screen.right - w - margin);
            let panel = RECT { left: x, top: bottom - h, right: x + w, bottom };
            let spare = (SLIDER_H * may_come as f32 * s).round() as i32;
            // And room for the "Add" section to open in without moving the window.
            let adding = (self.add_h() * (1.0 - self.add_open) * s).round() as i32;
            let room = RECT { top: panel.top - spare - adding, ..panel };
            let moved = self.stage.place(self.hwnd, self.from, self.from_r, panel, room, s);
            let _ = self.surface.Resize(SizeInt32 { Width: w, Height: h });
            let (dark, _) = crate::settings::theme();
            let edge = if dark { Color { A: 40, R: 255, G: 255, B: 255 } } else { Color { A: 30, R: 0, G: 0, B: 0 } };
            let _ = self.round.fit(&self.gfx, &self.panel, RADIUS * s, s.max(1.0).round(), edge);
            moved
        }
    }

    /// The panel changed size (a slider came or went, or tiles are being chosen): still
    /// growing, it grows on to the new size from where it is; otherwise it's put there,
    /// keeping its bottom. (A change into or out of choosing tiles is finished first.)
    fn reshape(&mut self) {
        self.finish_edit();
        self.finish_moves();
        let moved = self.layout();
        if self.stage.moving() && !moved {
            self.stage.grow(self.hwnd, &self.gfx.compositor, &self.glass(), true);
        } else {
            self.stage.rest(&self.glass());
        }
    }

    fn relayout(&mut self) {
        self.reshape();
        self.draw();
    }

    /// Into (or out of) choosing tiles. The panel grows (or shrinks) at the top on the
    /// compositor, at the screen's own frame rate: your tiles ride up on its top and the
    /// "Add" section opens below them (or closes) above the sliders, which stay put. Meanwhile
    /// the small touches are redrawn: the "Add" tiles fade, the badges pop and the pencil
    /// turns into a tick.
    fn toggle_editing(&mut self) {
        self.finish_edit();
        if self.drag.take().is_some_and(|d| d.started) {
            crate::tiles::save(&self.tiles);
        }
        self.finish_moves();
        let old = self.stage.panel();
        self.editing = !self.editing;
        self.hover = None;
        self.edit_anim = Some((std::time::Instant::now(), self.edit_t));
        // Laid out with the whole "Add" section while it changes: the panel at its tallest.
        self.add_open = 1.0;
        self.layout();
        // The slide assumes both sizes use the same scale. On short screens, fit the finished panel directly.
        if self.fitted {
            self.relayout();
            return;
        }
        let tall = self.stage.panel();
        let s = self.s;
        let short = ((self.height() - self.add_h()) * s).round() as i32;
        let to = if self.editing { tall } else { RECT { top: tall.bottom - short, ..tall } };
        // The sliders and footer: the picture's bottom part.
        let lower = ((self.height() - (self.sliders_y() - 4.0)) * s).round();
        let _ = self.lower.SetSize(v2((tall.right - tall.left) as f32, lower));
        let _ = self.lower.SetIsVisible(true);
        let _ = self.cut.SetBottomInset(lower);
        self.stage.set_panel(to);
        self.stage.clip_to(self.hwnd, tall);
        self.stage.slide(&self.gfx.compositor, &self.glass(), old, edit_ms() as u32);
        // Its small touches are redrawn every frame the screen shows.
        self.frames.start(self.hwnd, WM_APP_FRAME);
        self.draw();
    }

    /// A frame of the screen while something moves.
    fn on_frame(&mut self) {
        if self.edit_anim.is_some() {
            self.edit_step();
        }
        if let Some(since) = self.move_anim {
            if since.elapsed().as_secs_f32() * 1000.0 >= tile_ms() {
                self.finish_moves();
                if self.open {
                    self.stage.rest(&self.glass());
                }
            }
            self.draw();
        }
        if self.edit_anim.is_none() && self.move_anim.is_none() {
            self.frames.stop();
        }
    }

    /// Where each tile is drawn now (window pixels), gliding or not, with whether it's one you
    /// could add.
    /// How far tiles have glided to their new places (0 to 1, eased: quick to start, a soft landing).
    fn moved(&self) -> f32 {
        let t = self.move_anim.map_or(1.0, |since| (since.elapsed().as_secs_f32() * 1000.0 / tile_ms()).min(1.0));
        1.0 - (1.0 - t).powi(3)
    }

    /// Where the "Add" heading is drawn now (window pixels), gliding with the tiles.
    fn add_y(&self) -> f32 {
        let to = self.spares_y() * self.s;
        self.add_from.map_or(to, |from| from + (to - from) * self.moved())
    }

    fn tile_rects(&self) -> Vec<(crate::tiles::Tile, D2D_RECT_F, bool)> {
        let eased = self.moved();
        let mut all: Vec<(Tile, D2D_RECT_F, bool)> = self.visible_tiles().map(|(i, tile)| (tile, self.rect(Hit::Tile(i)), false)).collect();
        if self.editing {
            all.extend(self.spares().into_iter().enumerate().map(|(i, tile)| (tile, self.rect(Hit::Spare(i)), true)));
        }
        for (tile, r, _) in all.iter_mut() {
            if let Some((_, from)) = self.moves.iter().find(|(m, _)| m == tile) {
                *r = lerp_rect(*from, *r, eased);
            }
        }
        all
    }

    /// Changes the tiles (`change`), and has every tile glide from where it is to its new
    /// place. If the panel changes height with them, it grows or shrinks at its top on the
    /// compositor, its picture held by the bottom so the sliders stay put.
    fn move_tiles(&mut self, change: impl FnOnce(&mut Quick)) {
        let before = self.tile_rects();
        let add_before = self.add_y();
        let (old_h, old_panel, old_scale) = (self.height(), self.stage.panel(), self.s);
        self.finish_moves();
        change(self);
        self.layout();
        let s = self.s;
        if s != old_scale {
            self.stage.rest(&self.glass());
            self.draw();
            return;
        }
        // The new picture is held by its bottom: the old places, moved by the change in height.
        let dy = ((self.height() - old_h) * s).round();
        let now = self.tile_rects();
        self.moves = now
            .iter()
            .filter_map(|(tile, to, _)| {
                let (_, from, _) = before.iter().find(|(b, _, _)| b == tile)?;
                let from = D2D_RECT_F { top: from.top + dy, bottom: from.bottom + dy, ..*from };
                (from != *to).then_some((*tile, from))
            })
            .collect();
        self.add_from = Some(add_before + dy);
        self.move_grows = dy != 0.0;
        if self.move_grows {
            let _ = self.brush.SetVerticalAlignmentRatio(1.0);
            self.stage.slide(&self.gfx.compositor, &self.glass(), old_panel, tile_ms() as u32);
        }
        self.move_anim = Some(std::time::Instant::now());
        self.frames.start(self.hwnd, WM_APP_FRAME);
        self.draw();
    }

    /// Tiles on the move are put where they're going (the caller draws).
    fn finish_moves(&mut self) {
        self.moves.clear();
        self.move_anim = None;
        self.add_from = None;
        if std::mem::take(&mut self.move_grows) {
            let _ = self.brush.SetVerticalAlignmentRatio(0.0);
        }
    }

    /// Where among your tiles a tile dragged to `r` would go: the nearest place.
    fn drop_index(&self, r: D2D_RECT_F) -> usize {
        let c = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        self.visible_tiles().map(|(i, _)| i)
            .min_by(|&a, &b| {
                let d = |i: usize| {
                    let q = self.rect(Hit::Tile(i));
                    let (x, y) = ((q.left + q.right) / 2.0 - c.0, (q.top + q.bottom) / 2.0 - c.1);
                    x * x + y * y
                };
                d(a).total_cmp(&d(b))
            })
            .unwrap_or(0)
    }

    /// The dragged tile's rectangle, where the mouse has it.
    fn drag_rect(&self, d: &Drag) -> D2D_RECT_F {
        let (w, h) = (self.tile_w() * self.s, TILE_H * self.s);
        let (l, t) = (d.at.0 - d.grab.0, d.at.1 - d.grab.1);
        D2D_RECT_F { left: l, top: t, right: l + w, bottom: t + h }
    }

    /// The mouse moved while a tile is held: past a few pixels it's a drag, and the tiles
    /// make room where it would land.
    fn drag_to(&mut self, x: f32, y: f32) {
        let Some(mut d) = self.drag else { return };
        d.at = (x, y);
        if !d.started && ((x - d.down.0).powi(2) + (y - d.down.1).powi(2)).sqrt() > 6.0 * self.s {
            d.started = true;
            self.hover = None;
        }
        self.drag = Some(d);
        if !d.started {
            return;
        }
        let Some(from) = self.tiles.iter().position(|&t| t == d.tile) else { return };
        let to = self.drop_index(self.drag_rect(&d));
        if to != from {
            self.move_tiles(|q| {
                let t = q.tiles.remove(from);
                q.tiles.insert(to, t);
            });
        } else {
            self.draw();
        }
    }

    /// The held tile is let go. Returns true if it was dragged (so it's not a click): it glides
    /// from where it was dropped into its place, and the new order is kept.
    fn drop_tile(&mut self) -> bool {
        let Some(d) = self.drag.take() else { return false };
        if !d.started {
            return false;
        }
        let dropped = self.drag_rect(&d);
        crate::tiles::save(&self.tiles);
        self.move_tiles(|_| {});
        // (Nothing moved, so the change above glides nothing: this one tile glides home.)
        self.moves.retain(|(t, _)| *t != d.tile);
        self.moves.push((d.tile, dropped));
        self.draw();
        true
    }

    /// A step of [`Quick::toggle_editing`]'s change: its small touches, redrawn.
    fn edit_step(&mut self) {
        let Some((since, from)) = self.edit_anim else { return };
        let to = if self.editing { 1.0 } else { 0.0 };
        let t = (since.elapsed().as_secs_f32() * 1000.0 / edit_ms()).min(1.0);
        // Quick to start, gentle to land (like the glass's curve).
        let eased = 1.0 - (1.0 - t).powi(3);
        self.edit_t = from + (to - from) * eased;
        if t >= 1.0 {
            self.relayout();
        } else {
            self.draw();
        }
    }

    /// Ends a change into or out of choosing tiles (if one is under way): laid out as chosen,
    /// with the picture whole again. The caller lays it out and draws it.
    fn finish_edit(&mut self) {
        if self.edit_anim.take().is_some() {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_EDIT);
            }
        }
        self.add_open = if self.editing { 1.0 } else { 0.0 };
        self.edit_t = self.add_open;
        let _ = self.lower.SetIsVisible(false);
        let _ = self.cut.SetBottomInset(0.0);
    }

    // ---- geometry (window pixels)

    fn tile_w(&self) -> f32 {
        (W - SIDE * 2.0 - TILE_GAP * 2.0) / 3.0
    }

    fn rect(&self, hit: Hit) -> D2D_RECT_F {
        let s = self.s;
        let r = |l: f32, t: f32, w: f32, h: f32| D2D_RECT_F { left: l * s, top: t * s, right: (l + w) * s, bottom: (t + h) * s };
        let sy = self.sliders_y();
        let row = |sl: Slider| sy + SLIDER_H * self.sliders.iter().position(|&x| x == sl).unwrap_or(0) as f32;
        let cell = |i: usize, top: f32| r(SIDE + (i % 3) as f32 * (self.tile_w() + TILE_GAP), top + (i / 3) as f32 * PITCH, self.tile_w(), TILE_H);
        match hit {
            Hit::Tile(i) => cell(self.visible_tiles().take_while(|&(index, _)| index < i).count(), TILE_Y),
            Hit::Spare(i) => cell(i, self.spares_y() + ADD_H),
            Hit::Edit => r(W - SIDE - 116.0, self.foot_y() + 6.0, 36.0, 36.0),
            Hit::Icon(sl) => r(SIDE - 4.0, row(sl) + 6.0, 36.0, 36.0),
            Hit::Track(sl) => r(SIDE + 40.0, row(sl) + 6.0, W - SIDE * 2.0 - 40.0 - 44.0 - self.arrow_room(), 36.0),
            Hit::Devices(sl) => r(W - SIDE - 28.0, row(sl) + 6.0, 28.0, 36.0),
            Hit::Battery => r(SIDE - 4.0, self.foot_y() + 6.0, 120.0, 36.0),
            Hit::Settings => r(W - SIDE - 76.0, self.foot_y() + 6.0, 36.0, 36.0),
            Hit::Power => r(W - SIDE - 36.0, self.foot_y() + 6.0, 36.0, 36.0),
        }
    }

    /// Whether a slider has the arrow for choosing the device (speakers or microphone).
    fn devices_for(&self, sl: Slider) -> bool {
        self.opts.devices && matches!(sl, Slider::Volume | Slider::Mic)
    }

    /// Room kept at the right of every slider for the arrows, so the sliders all line up.
    fn arrow_room(&self) -> f32 {
        if self.sliders.iter().any(|&sl| self.devices_for(sl)) { 30.0 } else { 0.0 }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        // Nothing is where it's laid out while the panel changes size for choosing tiles (a
        // third of a second), while tiles glide to new places, or while it closes: no clicking what's
        // hidden or moving (a click on a gliding tile could take away the one under it).
        if self.edit_anim.is_some() || self.move_anim.is_some() || !self.open {
            return None;
        }
        let inside = |r: D2D_RECT_F| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        let mut all: Vec<Hit> = self.visible_tiles().map(|(i, _)| Hit::Tile(i)).collect();
        if self.editing {
            all.extend((0..self.spares().len()).map(Hit::Spare));
        }
        all.push(Hit::Edit);
        all.push(Hit::Settings);
        all.push(Hit::Power);
        if self.opts.battery && crate::status::battery_now().is_some() {
            all.push(Hit::Battery);
        }
        for &sl in &self.sliders {
            all.push(Hit::Icon(sl));
            all.push(Hit::Track(sl));
            if self.devices_for(sl) {
                all.push(Hit::Devices(sl));
            }
        }
        all.into_iter().find(|&h| inside(self.rect(h)))
    }

    fn value(&self, sl: Slider) -> f32 {
        match sl {
            Slider::Volume => self.volume.map_or(0.0, |(v, _)| v),
            Slider::Brightness(h) => live().brightness.iter().find(|b| b.0 == h).map_or(0.0, |b| b.1),
            Slider::Mic => self.mic.map_or(0.0, |(v, _)| v),
        }
    }

    /// The level the mouse at x points to on a slider's track.
    fn level_at(&self, sl: Slider, x: f32) -> f32 {
        let r = self.rect(Hit::Track(sl));
        let pad = 10.0 * self.s;
        ((x - r.left - pad) / (r.right - r.left - pad * 2.0)).clamp(0.0, 1.0)
    }

    fn set(&mut self, sl: Slider, level: f32) {
        match sl {
            Slider::Volume => {
                crate::status::set_volume(level);
                self.volume = crate::status::volume();
            }
            Slider::Brightness(h) => {
                if live().brightness.iter().any(|b| b.0 == h) {
                    set_brightness(h, level);
                }
            }
            Slider::Mic => {
                crate::audio::set_mic(level);
                self.mic = crate::audio::mic();
            }
        }
        self.draw();
    }

    fn draw(&self) {
        let _ = self.paint();
    }

    fn paint(&self) -> Result<()> {
        let s = self.s;
        let (dark, accent) = crate::settings::theme();
        let ink = if dark { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) };
        let l = live();
        let muted = self.volume.is_some_and(|(_, m)| m);
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let result = (|| -> Result<()> {
                let brush = |a: f32| ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: ink.0, g: ink.1, b: ink.2, a }, None);
                let accent_b = ctx.CreateSolidColorBrush(&accent, None)?;
                let on_accent = ctx.CreateSolidColorBrush(&if dark { D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 } } else { D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 } }, None)?;
                let text = |txt: &str, r: D2D_RECT_F, size: f32, align: DWRITE_TEXT_ALIGNMENT, b: &ID2D1Brush, font: PCWSTR| -> Result<()> {
                    let fmt = self.dwrite.CreateTextFormat(font, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * s, w!("en-us"))?;
                    fmt.SetTextAlignment(align)?;
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                    let _ = fmt.SetTrimming(&trim, None);
                    let wide: Vec<u16> = txt.encode_utf16().collect();
                    ctx.DrawText(&wide, &fmt, &r, b, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    Ok(())
                };
                let ui = w!("Segoe UI Variable Text");
                let icons = w!("Segoe Fluent Icons");
                let hover_fill = brush(if dark { 0.08 } else { 0.05 })?;

                // Drawn see-through (`k`: 0 to 1) as a whole: what's fading in or out.
                let faded = |k: f32, draw: &mut dyn FnMut() -> Result<()>| -> Result<()> {
                    if k >= 0.999 {
                        return draw();
                    }
                    let mut layer = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: D2D_RECT_F { left: -1.0e7, top: -1.0e7, right: 1.0e7, bottom: 1.0e7 },
                        geometricMask: std::mem::ManuallyDrop::new(None),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: Matrix3x2::identity(),
                        opacity: k.max(0.0),
                        opacityBrush: std::mem::ManuallyDrop::new(None),
                        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                    };
                    ctx.PushLayer(&layer, None::<&ID2D1Layer>);
                    std::mem::ManuallyDrop::drop(&mut layer.geometricMask);
                    std::mem::ManuallyDrop::drop(&mut layer.opacityBrush);
                    let done = draw();
                    ctx.PopLayer();
                    done
                };
                // How far into choosing tiles, and the badges' pop (a little past full size,
                // then back).
                let et = self.edit_t.clamp(0.0, 1.0);
                let pop = et * (1.0 + 0.6 * (std::f32::consts::PI * et).sin());
                // The "Add" section shows only as far as it has opened (not over the sliders).
                let opened = D2D_RECT_F { left: 0.0, top: self.spares_y() * s, right: W * s, bottom: (self.spares_y() + self.add_h() * self.add_open) * s };
                // (Only while it opens or closes: once open, tiles glide in and out of it.)
                let clipped = self.edit_anim.is_some();
                let in_add = |draw: &mut dyn FnMut() -> Result<()>| -> Result<()> {
                    if !clipped {
                        return faded(et, draw);
                    }
                    ctx.PushAxisAlignedClip(&opened, D2D1_ANTIALIAS_MODE_ALIASED);
                    let done = faded(et, draw);
                    ctx.PopAxisAlignedClip();
                    done
                };

                // Your tiles, then (while choosing) the ones you could add, fading in.
                let mut cells: Vec<(Hit, Tile)> = self.visible_tiles().map(|(i, tile)| (Hit::Tile(i), tile)).collect();
                if et > 0.0 {
                    let spares = self.spares();
                    cells.extend(spares.iter().enumerate().map(|(i, &t)| (Hit::Spare(i), t)));
                    let ay = self.add_y();
                    in_add(&mut || {
                        ctx.FillRectangle(&D2D_RECT_F { left: SIDE * s, top: ay + 4.0 * s, right: (W - SIDE) * s, bottom: ay + 4.0 * s + 1.0 }, &brush(0.1)?);
                        let title = if spares.is_empty() { "All tiles are shown" } else { "Add" };
                        text(title, D2D_RECT_F { left: SIDE * s, top: ay + 6.0 * s, right: (W - SIDE) * s, bottom: ay + ADD_H * s }, 12.0, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.6)?.cast()?, ui)
                    })?;
                }
                // Where each tile is now (gliding to a new place, or held by the mouse: that one
                // is drawn last, over the others, lifted a little with a shadow).
                let rects = self.tile_rects();
                let dragged = self.drag.filter(|d| d.started);
                cells.sort_by_key(|(_, t)| dragged.is_some_and(|d| d.tile == *t));
                for (hit, tile) in cells {
                    let spare = matches!(hit, Hit::Spare(_));
                    let lifted = dragged.filter(|d| d.tile == tile);
                    let r = match lifted {
                        Some(d) => {
                            let r = self.drag_rect(&d);
                            let (gx, gy) = ((r.right - r.left) * 0.03, (r.bottom - r.top) * 0.03);
                            D2D_RECT_F { left: r.left - gx, top: r.top - gy, right: r.right + gx, bottom: r.bottom + gy }
                        }
                        None => rects.iter().find(|x| x.0 == tile).map_or_else(|| self.rect(hit), |x| x.1),
                    };
                    if lifted.is_some() {
                        let sh = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: r.left, top: r.top + 4.0 * s, right: r.right, bottom: r.bottom + 4.0 * s }, radiusX: 5.0 * s, radiusY: 5.0 * s };
                        ctx.FillRoundedRectangle(&sh, &ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.28 }, None)?);
                        // Solid underneath, so the tiles it passes over don't show through.
                        let base = if dark { D2D1_COLOR_F { r: 0.17, g: 0.17, b: 0.18, a: 0.97 } } else { D2D1_COLOR_F { r: 0.95, g: 0.95, b: 0.96, a: 0.97 } };
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 4.0 * s, radiusY: 4.0 * s }, &ctx.CreateSolidColorBrush(&base, None)?);
                    }
                    let shown = |draw: &mut dyn FnMut() -> Result<()>| -> Result<()> { if spare { in_add(draw) } else { draw() } };
                    shown(&mut || {
                    let power_mode = if tile == Tile::PowerMode { self.power_mode.map(|p| p.mode) } else { None };
                    let (glyph, label, state): (Option<&str>, String, Option<bool>) = match tile {
                        Tile::Wifi => {
                            let name = if l.network == "Ethernet" || (l.wifi == Some(true) && !l.network.is_empty()) { short(&l.network) } else { "Wi-Fi".into() };
                            (tile.glyph(), name, l.wifi)
                        }
                        Tile::Bluetooth => {
                            let name = match (l.bluetooth, l.paired.as_slice()) {
                                (Some(true), [one]) => short(one),
                                (Some(true), [first, rest @ ..]) if !rest.is_empty() => format!("{} +{}", short(first), rest.len()),
                                _ => tile.label().into(),
                            };
                            (tile.glyph(), name, l.bluetooth)
                        }
                        Tile::Mute => (Some(if muted { "\u{E74F}" } else { "\u{E767}" }), if muted { "Muted".into() } else { "Mute".into() }, self.volume.map(|(_, m)| m)),
                        Tile::Hdr => (None, tile.label().into(), self.hdr),
                        Tile::PowerMode => (tile.glyph(), tile.label().into(), power_mode.map(|_| true)),
                        Tile::DarkMode => (tile.glyph(), tile.label().into(), Some(crate::tiles::dark_mode())),
                        _ => (tile.glyph(), tile.label().into(), Some(false)),
                    };
                    let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: 4.0 * s, radiusY: 4.0 * s };
                    // A tile that's on loses its colour while you choose tiles.
                    let lit = if state == Some(true) { 1.0 - et } else { 0.0 };
                    let on = lit > 0.5;
                    let state = if et > 0.5 { Some(false) } else { state };
                    let hovered = self.hover == Some(hit);
                    if lit < 1.0 {
                        ctx.FillRoundedRectangle(&rr, &brush(if hovered && lit == 0.0 { 0.12 } else { 0.06 })?);
                        let edge = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: r.left + 0.5, top: r.top + 0.5, right: r.right - 0.5, bottom: r.bottom - 0.5 }, ..rr };
                        ctx.DrawRoundedRectangle(&edge, &brush(0.08)?, 1.0, None);
                    }
                    if lit > 0.0 {
                        let fill = if let Some(mode) = power_mode {
                            let (r, g, b) = mode.color();
                            ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }, None)?
                        } else {
                            accent_b.clone()
                        };
                        fill.SetOpacity(lit);
                        ctx.FillRoundedRectangle(&rr, &fill);
                        fill.SetOpacity(1.0);
                        if hovered {
                            ctx.FillRoundedRectangle(&rr, &brush(0.12)?);
                        }
                    }
                    let gb: ID2D1Brush = if on && power_mode.is_some() {
                        ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?.cast()?
                    } else if on {
                        on_accent.cast()?
                    } else {
                        brush(if state.is_none() || spare { 0.45 } else { 0.9 })?.cast()?
                    };
                    match (glyph, power_mode.filter(|_| !self.editing && !spare)) {
                        (Some(g), Some(mode)) => {
                            text(g, D2D_RECT_F { bottom: r.top + 27.0 * s, ..r }, 15.0, DWRITE_TEXT_ALIGNMENT_CENTER, &gb, icons)?;
                            text(mode.short_label(), D2D_RECT_F { top: r.top + 24.0 * s, ..r }, 11.0, DWRITE_TEXT_ALIGNMENT_CENTER, &gb, ui)?;
                        }
                        (Some(g), None) => text(g, r, 16.0, DWRITE_TEXT_ALIGNMENT_CENTER, &gb, icons)?,
                        // HDR has no icon: the word itself, small and bold.
                        (None, _) => {
                            let fmt = self.dwrite.CreateTextFormat(ui, None, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 12.0 * s, w!("en-us"))?;
                            fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                            let wide: Vec<u16> = "HDR".encode_utf16().collect();
                            ctx.DrawText(&wide, &fmt, &r, &gb, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                        }
                    }
                    if pop > 0.05 {
                        // A small badge, popping in: − to take the tile away, + to add it.
                        let c = D2D_POINT_2F { x: r.right - 2.0 * s, y: r.top + 2.0 * s };
                        let rad = 9.0 * s * pop;
                        let dot = D2D1_ELLIPSE { point: c, radiusX: rad, radiusY: rad };
                        ctx.FillEllipse(&dot, &accent_b);
                        let br = D2D_RECT_F { left: c.x - rad, top: c.y - rad, right: c.x + rad, bottom: c.y + rad };
                        text(if spare { "\u{E710}" } else { "\u{E738}" }, br, 9.0 * pop, DWRITE_TEXT_ALIGNMENT_CENTER, &on_accent.cast()?, icons)?;
                    }
                    let lr = D2D_RECT_F { left: r.left - 4.0 * s, top: r.bottom + 2.0 * s, right: r.right + 4.0 * s, bottom: r.bottom + LABEL_H * s };
                    text(&label, lr, 12.0, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(if spare { 0.6 } else { 0.9 })?.cast()?, ui)
                    })?;
                }

                // Sliders.
                for &sl in &self.sliders {
                    let icon_r = self.rect(Hit::Icon(sl));
                    if self.hover == Some(Hit::Icon(sl)) {
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: icon_r, radiusX: 4.0 * s, radiusY: 4.0 * s }, &hover_fill);
                    }
                    let v = self.value(sl);
                    let glyph = match sl {
                        Slider::Brightness(_) => "\u{E706}",
                        Slider::Mic if self.mic.is_some_and(|(_, m)| m) => "\u{EC54}",
                        Slider::Mic => "\u{E720}",
                        Slider::Volume if muted || v <= 0.001 => "\u{E74F}",
                        Slider::Volume if v < 0.34 => "\u{E993}",
                        Slider::Volume if v < 0.67 => "\u{E994}",
                        Slider::Volume => "\u{E995}",
                    };
                    text(glyph, icon_r, 16.0, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.9)?.cast()?, icons)?;
                    // With more than one display, a small number says which one (left to right).
                    if let Slider::Brightness(_) = sl {
                        let screens: Vec<Slider> = self.sliders.iter().copied().filter(|x| matches!(x, Slider::Brightness(_))).collect();
                        let i = screens.iter().position(|&x| x == sl).unwrap_or(0);
                        if screens.len() > 1 {
                            let br = D2D_RECT_F { left: icon_r.right - 13.0 * s, top: icon_r.bottom - 15.0 * s, right: icon_r.right + 1.0 * s, bottom: icon_r.bottom - 3.0 * s };
                            text(&format!("{}", i + 1), br, 9.0, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.9)?.cast()?, ui)?;
                        }
                    }
                    let tr = self.rect(Hit::Track(sl));
                    let pad = 10.0 * s;
                    let (x0, x1) = (tr.left + pad, tr.right - pad);
                    let cy = (tr.top + tr.bottom) / 2.0;
                    let xv = x0 + (x1 - x0) * v;
                    let line = |a: f32, b: f32, br: &ID2D1Brush| {
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: a, top: cy - 2.0 * s, right: b, bottom: cy + 2.0 * s }, radiusX: 2.0 * s, radiusY: 2.0 * s }, br);
                    };
                    line(x0, x1, &brush(if dark { 0.35 } else { 0.3 })?.cast()?);
                    let dim = (sl == Slider::Volume && muted) || (sl == Slider::Mic && self.mic.is_some_and(|(_, m)| m));
                    if dim {
                        line(x0, xv, &brush(0.55)?.cast()?);
                    } else {
                        line(x0, xv, &accent_b.cast()?);
                    }
                    // The thumb: a ring with an accent dot, bigger while hovered or dragged.
                    let active = self.sliding == Some(sl) || self.hover == Some(Hit::Track(sl));
                    let ring = D2D1_ELLIPSE { point: D2D_POINT_2F { x: xv, y: cy }, radiusX: 10.0 * s, radiusY: 10.0 * s };
                    let ring_b = ctx.CreateSolidColorBrush(&if dark { D2D1_COLOR_F { r: 0.27, g: 0.27, b: 0.27, a: 1.0 } } else { D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 } }, None)?;
                    ctx.FillEllipse(&ring, &ring_b);
                    let dot_r = if active { 7.0 } else { 5.0 } * s;
                    let dot = D2D1_ELLIPSE { point: D2D_POINT_2F { x: xv, y: cy }, radiusX: dot_r, radiusY: dot_r };
                    if dim {
                        ctx.FillEllipse(&dot, &brush(0.55)?);
                    } else {
                        ctx.FillEllipse(&dot, &accent_b);
                    }
                    let end = W - SIDE - self.arrow_room();
                    let pr = D2D_RECT_F { left: tr.right, top: tr.top, right: end * s, bottom: tr.bottom };
                    text(&format!("{}", (v * 100.0).round()), pr, 12.0, DWRITE_TEXT_ALIGNMENT_TRAILING, &brush(0.8)?.cast()?, ui)?;
                    if self.devices_for(sl) {
                        let dr = self.rect(Hit::Devices(sl));
                        if self.hover == Some(Hit::Devices(sl)) {
                            ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: dr, radiusX: 4.0 * s, radiusY: 4.0 * s }, &hover_fill);
                        }
                        text("\u{E76C}", dr, 12.0, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.9)?.cast()?, icons)?;
                    }
                }

                // Footer: battery, editing the tiles, settings and power actions.
                let fy = self.foot_y() * s;
                let footer = D2D_RECT_F { left: 0.0, top: fy, right: W * s, bottom: self.height() * s };
                ctx.FillRectangle(&footer, &brush(if dark { 0.04 } else { 0.03 })?);
                ctx.FillRectangle(&D2D_RECT_F { left: 0.0, top: fy, right: W * s, bottom: fy + 1.0 }, &brush(0.08)?);
                if let Some((pct, plugged)) = crate::status::battery_now().filter(|_| self.opts.battery) {
                    let br = self.rect(Hit::Battery);
                    if self.hover == Some(Hit::Battery) {
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: br, radiusX: 4.0 * s, radiusY: 4.0 * s }, &hover_fill);
                    }
                    let step = ((pct as u32 + 5) / 10).min(10);
                    let glyph = char::from_u32(if plugged { 0xEBAB } else { 0xEBA0 } + step).unwrap_or('\u{EBA0}').to_string();
                    text(&glyph, D2D_RECT_F { right: br.left + 32.0 * s, ..br }, 16.0, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.9)?.cast()?, icons)?;
                    text(&format!("{pct}%"), D2D_RECT_F { left: br.left + 34.0 * s, ..br }, 12.0, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.9)?.cast()?, ui)?;
                }
                let er = self.rect(Hit::Edit);
                if self.hover == Some(Hit::Edit) {
                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: er, radiusX: 4.0 * s, radiusY: 4.0 * s }, &hover_fill);
                }
                // The pencil turns and shrinks away as the tick turns and grows in (and back).
                let (cx, cy) = ((er.left + er.right) / 2.0, (er.top + er.bottom) / 2.0);
                let turned = |k: f32, angle: f32| {
                    let size = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: cx * (1.0 - k), M32: cy * (1.0 - k) };
                    ctx.SetTransform(&(size * Matrix3x2::rotation(angle, cx, cy) * Matrix3x2::translation(off.x as f32, off.y as f32)));
                };
                // They overlap a little in the middle, so the button is never empty.
                let pencil = (1.0 - et * 1.6).max(0.0);
                let tick = ((et - 0.375) * 1.6).clamp(0.0, 1.0);
                if pencil > 0.0 {
                    turned(0.5 + 0.5 * pencil, -90.0 * (1.0 - pencil));
                    faded(pencil, &mut || text("\u{E70F}", er, 16.0, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.9)?.cast()?, icons))?;
                }
                if tick > 0.0 {
                    turned(0.5 + 0.5 * tick, 90.0 * (1.0 - tick));
                    faded(tick, &mut || text("\u{E73E}", er, 16.0, DWRITE_TEXT_ALIGNMENT_CENTER, &accent_b.cast()?, icons))?;
                }
                ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
                let gr = self.rect(Hit::Settings);
                if self.hover == Some(Hit::Settings) {
                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: gr, radiusX: 4.0 * s, radiusY: 4.0 * s }, &hover_fill);
                }
                text("\u{E713}", gr, 16.0, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.9)?.cast()?, icons)?;
                let pr = self.rect(Hit::Power);
                if self.hover == Some(Hit::Power) {
                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: pr, radiusX: 4.0 * s, radiusY: 4.0 * s }, &hover_fill);
                }
                text("\u{E7E8}", pr, 16.0, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.9)?.cast()?, icons)?;
                Ok(())
            })();
            drawing.end()?;
            result
        }
    }

    fn on_move(&mut self, x: f32, y: f32) {
        if let Some(sl) = self.sliding {
            let v = self.level_at(sl, x);
            self.set(sl, v);
            return;
        }
        if self.drag.is_some() {
            self.drag_to(x, y);
            return;
        }
        if !self.tracking {
            self.tracking = true;
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            self.draw();
        }
    }

    fn on_down(&mut self, x: f32, y: f32) {
        match self.hit(x, y) {
            Some(Hit::Track(sl)) => {
                self.sliding = Some(sl);
                unsafe {
                    let _ = SetCapture(self.hwnd);
                }
                let v = self.level_at(sl, x);
                self.set(sl, v);
            }
            // Choosing tiles: a tile held down can be dragged to another place.
            Some(Hit::Tile(i)) if self.editing => {
                let Some(&tile) = self.tiles.get(i) else { return };
                let r = self.rect(Hit::Tile(i));
                self.drag = Some(Drag { tile, down: (x, y), grab: (x - r.left, y - r.top), at: (x, y), started: false });
                unsafe {
                    let _ = SetCapture(self.hwnd);
                }
            }
            _ => {}
        }
    }

    /// A click; returns a Windows page to open, if any.
    fn on_click(&mut self, x: f32, y: f32, right: bool) -> Option<&'static str> {
        let l = live();
        match self.hit(x, y)? {
            Hit::Edit => {
                self.toggle_editing();
                return None;
            }
            // Editing: a click takes a tile away, or adds one.
            // (The tiles glide to their new places.)
            Hit::Tile(i) if self.editing => {
                self.hover = None;
                self.move_tiles(|q| {
                    q.tiles.remove(i);
                    crate::tiles::save(&q.tiles);
                });
                return None;
            }
            Hit::Spare(i) => {
                self.hover = None;
                self.move_tiles(|q| {
                    if let Some(t) = q.spares().get(i).copied() {
                        q.tiles.push(t);
                        crate::tiles::save(&q.tiles);
                    }
                });
                return None;
            }
            // Right-click a tile for its settings page.
            Hit::Tile(i) if right => return self.tiles.get(i).map(|t| t.page()),
            Hit::Tile(i) => match self.tiles.get(i).copied()? {
                Tile::Wifi => match l.wifi {
                    Some(on) => switch_radio(true, !on),
                    None => return Some(Tile::Wifi.page()),
                },
                Tile::Bluetooth => match l.bluetooth {
                    Some(on) => switch_radio(false, !on),
                    None => return Some(Tile::Bluetooth.page()),
                },
                Tile::Mute => {
                    let muted = self.volume.is_some_and(|(_, m)| m);
                    crate::status::set_mute(!muted);
                    self.volume = crate::status::volume();
                }
                Tile::Hdr => match self.hdr {
                    Some(on) => {
                        self.hdr = Some(!on);
                        crate::tiles::set_hdr(!on);
                        // The screen blinks while it switches; read back what really happened.
                        refresh_async(self.displays(), self.opts.brightness_scope());
                    }
                    None => return Some(Tile::Hdr.page()),
                },
                Tile::DarkMode => crate::tiles::set_dark_mode(!crate::tiles::dark_mode()),
                Tile::PowerMode => return Some(POWER_MODE),
                other => return Some(other.page()),
            },
            Hit::Icon(Slider::Volume) => {
                let muted = self.volume.is_some_and(|(_, m)| m);
                crate::status::set_mute(!muted);
                self.volume = crate::status::volume();
            }
            Hit::Icon(Slider::Mic) => {
                let muted = self.mic.is_some_and(|(_, m)| m);
                crate::audio::set_mic_mute(!muted);
                self.mic = crate::audio::mic();
            }
            Hit::Icon(Slider::Brightness(_)) => return Some("ms-settings:display"),
            Hit::Devices(Slider::Mic) => return Some(MICS),
            Hit::Devices(_) => return Some(SPEAKERS),
            Hit::Battery => return Some("ms-settings:batterysaver"),
            Hit::Settings => return Some("ms-settings:"),
            Hit::Power => return Some(POWER),
            Hit::Track(_) => {}
        }
        self.draw();
        None
    }

    fn on_wheel(&mut self, x: f32, y: f32, up: bool) {
        // Not while the panel changes size for choosing tiles: what's under the mouse isn't
        // known then, and a guess could change the wrong level. Nor while it closes.
        if self.edit_anim.is_some() || !self.open {
            return;
        }
        let sl = match self.hit(x, y) {
            Some(Hit::Track(sl) | Hit::Icon(sl)) => sl,
            _ if self.sliders.contains(&Slider::Volume) => Slider::Volume,
            _ => return,
        };
        let v = (self.value(sl) + if up { 0.02 } else { -0.02 }).clamp(0.0, 1.0);
        self.set(sl, v);
    }
}

/// What a click on the power button hands back (not a Windows page).
const POWER: &str = "harbor:power";
const POWER_MODE: &str = "harbor:power-mode";

#[cfg(test)]
mod tile_tests {
    use super::*;
    use crate::power::{Mode, Supply};
    use crate::tiles::Tile;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    #[test]
    fn panel_fits_the_high_dpi_edit_layout_above_the_dock() {
        let scale = panel_scale(1.5, 1200, 923, 648.0);
        assert!((648.0 * scale).round() <= 923.0);
        assert!(scale < 1.5);
        assert_eq!(panel_scale(1.5, 1200, 923, 568.0), 1.5);
    }

    #[test]
    #[ignore = "requires a Windows desktop compositor"]
    fn compact_edit_mode_keeps_the_last_spare_tile_reachable() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let engine = Engine::new().unwrap();
        let mut panel = create(&engine).unwrap();
        let screen = place_test_panel(&mut panel, 365);
        panel.tiles = vec![Tile::Wifi, Tile::Bluetooth, Tile::Mute, Tile::Hdr, Tile::DarkMode, Tile::Snip, Tile::PowerMode];
        panel.hdr = Some(false);
        panel.layout();
        let normal_scale = panel.s;

        panel.toggle_editing();
        assert!(panel.fitted && panel.edit_anim.is_none());
        assert!(panel.stage.panel().top >= screen.top);
        let r = panel.rect(Hit::Spare(panel.spares().len() - 1));
        assert_eq!(panel.hit((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0), Some(Hit::Spare(panel.spares().len() - 1)));
        assert!(r.bottom <= (panel.stage.panel().bottom - panel.stage.panel().top) as f32);
        panel.paint().unwrap();

        panel.toggle_editing();
        assert_eq!(panel.s, normal_scale);
        let _ = unsafe { DestroyWindow(panel.hwnd) };
    }

    fn place_test_panel(panel: &mut Quick, height: i32) -> RECT {
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let monitor = unsafe { MonitorFromRect(&RECT::default(), MONITOR_DEFAULTTONEAREST) };
        assert!(unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool());
        let screen = mi.rcMonitor;
        let x = (screen.left + screen.right) / 2;
        panel.dock_top = (screen.top + height).min(screen.bottom);
        panel.zone = RECT { left: x - 10, top: panel.dock_top, right: x + 10, bottom: panel.dock_top + 20 };
        panel.from = panel.zone;
        panel.open = true;
        screen
    }

    #[test]
    #[ignore = "requires a Windows desktop compositor"]
    fn the_power_mode_tile_draws_and_opens_its_picker() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let engine = Engine::new().unwrap();
        let mut panel = create(&engine).unwrap();
        place_test_panel(&mut panel, 800);
        panel.tiles = vec![Tile::Wifi, Tile::PowerMode, Tile::Mute];
        panel.layout();
        for mode in Mode::ALL {
            panel.power_mode = Some(ConfiguredMode { supply: Supply::PluggedIn, mode });
            panel.paint().unwrap();
        }
        let r = panel.rect(Hit::Tile(1));
        let (x, y) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
        assert_eq!(panel.on_click(x, y, false), Some(POWER_MODE));
        assert_eq!(panel.on_click(x, y, true), Some(Tile::PowerMode.page()));
        assert!(!panel.spares().contains(&Tile::PowerMode));
        panel.tiles.remove(1);
        assert!(panel.spares().contains(&Tile::PowerMode));
        let _ = unsafe { DestroyWindow(panel.hwnd) };
    }

    #[test]
    #[ignore = "requires a Windows desktop compositor"]
    fn hdr_support_controls_the_grid_without_forgetting_the_saved_tile() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let engine = Engine::new().unwrap();
        let mut panel = create(&engine).unwrap();
        panel.open = true;
        panel.tiles = vec![Tile::Wifi, Tile::Hdr, Tile::PowerMode];
        panel.hdr = None;
        assert_eq!(panel.visible_tiles().collect::<Vec<_>>(), [(0, Tile::Wifi), (2, Tile::PowerMode)]);
        let r = panel.rect(Hit::Tile(2));
        assert_eq!(panel.hit((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0), Some(Hit::Tile(2)));
        panel.hdr = Some(false);
        assert!(panel.visible_tiles().any(|(_, tile)| tile == Tile::Hdr));
        panel.tiles.remove(1);
        assert!(panel.spares().contains(&Tile::Hdr));
        panel.hdr = None;
        assert!(!panel.spares().contains(&Tile::Hdr));
        let _ = unsafe { DestroyWindow(panel.hwnd) };
    }
}

fn power_mode_menu() {
    use crate::menu::Entry;
    use crate::power::Mode;
    let Some(current) = ConfiguredMode::read() else {
        close();
        crate::tiles::open_page(Tile::PowerMode.page());
        return;
    };
    let Some((engine, hwnd, button, panel)) = with(|c| {
        let i = c.tiles.iter().position(|&tile| tile == Tile::PowerMode)?;
        let r = c.rect(Hit::Tile(i));
        let p = c.stage.panel();
        let button = RECT { left: p.left + r.left as i32, top: p.top + r.top as i32, right: p.left + r.right as i32, bottom: p.top + r.bottom as i32 };
        Some((c.gfx.engine(), c.hwnd, button, p))
    }).flatten() else { return };
    if crate::menu::just_closed_by_press_in(button) {
        return;
    }
    with(|c| {
        c.menu_up = true;
        c.hover = None;
        c.power_mode = Some(current);
        c.draw();
    });
    let mut entries = vec![Entry::Label(format!("Power mode · {}", current.supply.label()))];
    entries.extend(Mode::ALL.iter().enumerate().map(|(i, &mode)| Entry::tick(i + 1, mode.label(), mode == current.mode)));
    let picked = crate::menu::drop_down(&engine, hwnd, entries, button, 220.0);
    if let Some(mode) = picked.and_then(|id| id.checked_sub(1)).and_then(|i| Mode::ALL.get(i).copied())
        && mode != current.mode {
        let applied = current.supply.set_mode(mode);
        diagnostics::record_operation(Operation::PowerMode, Outcome::result(applied));
        if !applied {
            unsafe {
                MessageBoxW(hwnd, w!("Windows didn't apply that power mode. Check System > Power & battery."), w!("Not Another Dock"), MB_OK | MB_ICONWARNING);
            }
        }
    }
    with(|c| {
        c.menu_up = false;
        c.power_mode = ConfiguredMode::read();
        c.draw();
    });
    let outside = crate::menu::last_press_outside().is_some_and(|p| p.x < panel.left || p.x >= panel.right || p.y < panel.top || p.y >= panel.bottom);
    if picked.is_none() && outside {
        close();
    } else {
        unsafe { let _ = SetForegroundWindow(hwnd); }
        crate::menu::raise_all();
    }
}

/// The power button was clicked: its menu grows out of it, and Sign out, Restart and Shut down
/// ask once more. Quick Settings stays open behind the menu, and goes once something is chosen
/// (or you click away from both).
fn power_menu() {
    use crate::menu::Entry;
    use crate::power::Action;
    let Some((engine, hwnd, button, panel, s)) = with(|c| {
        c.menu_up = true;
        c.hover = None;
        c.draw();
        let r = c.rect(Hit::Power);
        let p = c.stage.panel();
        let button = RECT { left: p.left + r.left as i32, top: p.top + r.top as i32, right: p.left + r.right as i32, bottom: p.top + r.bottom as i32 };
        (c.gfx.engine(), c.hwnd, button, p, c.s)
    }) else {
        return;
    };
    let ask = |entries: Vec<Entry>| {
        crate::menu::grow_from(button);
        // Centred on the button, its bottom just above it (`run` leaves 10 px above `dock_top`).
        crate::menu::run(&engine, hwnd, entries, (button.left + button.right) / 2, button.top + (4.0 * s) as i32)
    };
    // The question comes up where the choice was just clicked: only a fresh click, once it's
    // fully open, answers it (not the second half of a double-click).
    let ask_carefully = |entries: Vec<Entry>| {
        crate::menu::careful();
        ask(entries)
    };
    let picked = ask(Action::ALL.iter().map(|a| Entry::item(a.id(), a.label(), Some(a.glyph()))).collect()).and_then(Action::from_id);
    let go = picked.filter(|a| match a.question() {
        None => true,
        Some(q) => ask_carefully(vec![Entry::Header(q.to_string()), Entry::item(1, a.label(), Some(a.glyph())), Entry::item(2, "Cancel", Some('\u{E711}'))]) == Some(1),
    });
    with(|c| c.menu_up = false);
    if let Some(a) = go {
        close();
        a.run();
        return;
    }
    // Dismissed: by a click away from Quick Settings too, it goes; otherwise it's back in front.
    let inside = |p: POINT| p.x >= panel.left && p.x < panel.right && p.y >= panel.top && p.y < panel.bottom;
    match crate::menu::last_press_outside() {
        Some(p) if !inside(p) => close(),
        _ => unsafe {
            let _ = SetForegroundWindow(hwnd);
            crate::menu::raise_all();
        },
    }
}

/// The speakers (or microphones, `mic`) to choose from, the one in use ticked, like Windows'
/// own sound menu; and a way to the sound settings.
fn device_menu(mic: bool) {
    use crate::menu::Entry;
    let sl = if mic { Slider::Mic } else { Slider::Volume };
    let Some((engine, hwnd, button, panel, s)) = with(|c| {
        c.menu_up = true;
        c.hover = None;
        c.draw();
        let r = c.rect(Hit::Devices(sl));
        let p = c.stage.panel();
        let button = RECT { left: p.left + r.left as i32, top: p.top + r.top as i32, right: p.left + r.right as i32, bottom: p.top + r.bottom as i32 };
        (c.gfx.engine(), c.hwnd, button, p, c.s)
    }) else {
        return;
    };
    // The press that just closed this menu (on its own arrow) doesn't open it again: the
    // arrow opens and closes it, and two menus never overlap mid-animation.
    if LAST_DEVICE_MENU.with(|l| l.get()) == Some(mic) && crate::menu::just_closed_by_press_in(button) {
        with(|c| {
            c.menu_up = false;
            c.draw();
        });
        return;
    }
    let list = crate::audio::devices(mic);
    let now = crate::audio::current(mic);
    const SETTINGS: usize = 9999;
    let mut entries = vec![Entry::Label(if mic { "Microphone" } else { "Sound output" }.to_string())];
    if list.is_empty() {
        entries.push(Entry::item(0, if mic { "No microphone found" } else { "No speakers found" }, None).enabled(false));
    }
    for (i, d) in list.iter().enumerate() {
        entries.push(Entry::tick(i + 1, &d.name, now.as_deref() == Some(d.id.as_str())));
    }
    entries.push(Entry::Separator);
    entries.push(Entry::item(SETTINGS, "Sound settings", Some('\u{E713}')));
    crate::menu::grow_from(button);
    LAST_DEVICE_MENU.with(|l| l.set(Some(mic)));
    let picked = crate::menu::run(&engine, hwnd, entries, (button.left + button.right) / 2, button.top + (4.0 * s) as i32);
    with(|c| c.menu_up = false);
    match picked {
        Some(SETTINGS) => {
            close();
            crate::tiles::open_page("ms-settings:sound");
            return;
        }
        Some(i) if i >= 1 => {
            if let Some(d) = list.get(i - 1) {
                crate::audio::choose(&d.id);
            }
            with(|c| {
                c.volume = crate::status::volume();
                c.mic = crate::audio::mic();
                c.draw();
            });
        }
        _ => {}
    }
    // Dismissed by a click away from Quick Settings: it goes too; otherwise it's back in front.
    let inside = |p: POINT| p.x >= panel.left && p.x < panel.right && p.y >= panel.top && p.y < panel.bottom;
    match crate::menu::last_press_outside() {
        Some(p) if picked.is_none() && !inside(p) => close(),
        _ => unsafe {
            let _ = SetForegroundWindow(hwnd);
            crate::menu::raise_all();
        },
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                with(|c| {
                    let (x, y) = c.stage.xy(lp);
                    c.on_move(x, y)
                });
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with(|c| {
                    c.tracking = false;
                    if c.sliding.is_none() {
                        c.hover = None;
                        c.draw();
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                with(|c| {
                    let (x, y) = c.stage.xy(lp);
                    c.on_down(x, y)
                });
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let (x, y) = with(|c| c.stage.xy(lp)).unwrap_or_default();
                let was_sliding = with(|c| c.sliding.take().is_some()).unwrap_or(false);
                if was_sliding {
                    let _ = ReleaseCapture();
                    with(|c| c.draw());
                    return LRESULT(0);
                }
                // A tile held down: dropped where it was dragged, or (not moved) a click.
                if with(|c| c.drag.is_some()).unwrap_or(false) {
                    let dragged = with(|c| c.drop_tile()).unwrap_or(false);
                    let _ = ReleaseCapture();
                    if dragged {
                        return LRESULT(0);
                    }
                }
                match with(|c| c.on_click(x, y, msg == WM_RBUTTONUP)) {
                    Some(Some(POWER)) => power_menu(),
                    Some(Some(POWER_MODE)) => power_mode_menu(),
                    Some(Some(SPEAKERS)) => device_menu(false),
                    Some(Some(MICS)) => device_menu(true),
                    Some(Some(uri)) => {
                        close();
                        crate::tiles::open_page(uri);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
                let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p);
                with(|c| {
                    let (bx, by) = c.stage.base();
                    c.on_wheel(p.x as f32 - bx, p.y as f32 - by, delta > 0)
                });
                LRESULT(0)
            }
            WM_APP_LIVE => {
                // Something arrived from the helper thread; the brightness slider may come or go.
                with(|c| {
                    if !c.open {
                        return;
                    }
                    if c.wanted_sliders() != c.sliders {
                        // A slider held whose display went away: let go of it.
                        if c.sliding.is_some_and(|sl| !c.wanted_sliders().contains(&sl)) {
                            c.sliding = None;
                            let _ = ReleaseCapture();
                        }
                        c.reshape();
                    }
                    c.draw();
                });
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_POLL => {
                // The sound may have been changed elsewhere (keyboard keys, the dock's wheel).
                with(|c| {
                    if c.drag.is_none() && c.sliding.is_none() && !c.menu_up {
                        let hdr = crate::tiles::hdr();
                        if hdr != c.hdr {
                            let visibility_changed = hdr.is_some() != c.hdr.is_some();
                            c.hdr = hdr;
                            if visibility_changed {
                                c.hover = None;
                                c.reshape();
                            }
                            c.draw();
                        }
                    }
                    let mode = ConfiguredMode::read();
                    if mode != c.power_mode {
                        c.power_mode = mode;
                        c.draw();
                    }
                    let v = crate::status::volume();
                    if v != c.volume && c.sliding.is_none() {
                        c.volume = v;
                        c.draw();
                    }
                    // And the microphone (it can be plugged in or out: then its slider comes or goes).
                    if c.opts.mic {
                        let m = crate::audio::mic();
                        if m != c.mic && c.sliding.is_none() {
                            let reshape = m.is_some() != c.mic.is_some();
                            c.mic = m;
                            if reshape {
                                c.reshape();
                            }
                            c.draw();
                        }
                    }
                });
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_EDIT => {
                with(|c| c.edit_step());
                LRESULT(0)
            }
            WM_TIMER if wp.0 == crate::morph::TIMER_START => {
                with(|c| c.stage.start(hwnd, &c.gfx.compositor, &c.glass()));
                LRESULT(0)
            }
            WM_TIMER if wp.0 == crate::morph::TIMER_SETTLE => {
                with(|c| c.stage.settle(hwnd));
                LRESULT(0)
            }
            WM_NCHITTEST => match with(|c| c.stage.hit_test(lp)) {
                Some(Some(r)) => r,
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            },
            WM_TIMER if wp.0 == TIMER_HIDE => {
                let _ = KillTimer(hwnd, TIMER_HIDE);
                if !is_open() {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                with(|c| {
                    c.sliding = None;
                    // Something else took the mouse mid-drag: the tile is dropped where it is.
                    c.drop_tile();
                });
                LRESULT(0)
            }
            WM_APP_FRAME => {
                with(|c| {
                    if c.frames.arrived(hwnd, WM_APP_FRAME, wp.0) {
                        c.on_frame();
                    }
                });
                LRESULT(0)
            }
            WM_ACTIVATE => {
                // Another window came to the front (not its own power menu): it goes.
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE && !with(|c| c.menu_up).unwrap_or(false) {
                    close();
                }
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
                close();
                LRESULT(0)
            }
            WM_CLOSE => {
                close();
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_ACTIVATE as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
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

/// A press outside the panel (and off its icons) closes it.
unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
            let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
            // (Not while its power menu is up: that menu decides.)
            let mine = WIN.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().filter(|c| !c.menu_up).map(|c| (c.zone, c.stage.on_panel(pt)))));
            if let Some((zone, in_panel)) = mine {
                let in_zone = pt.x >= zone.left && pt.x < zone.right && pt.y >= zone.top && pt.y < zone.bottom;
                if !in_zone && !in_panel {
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
    if is_open() {
        close();
    }
}

thread_local! {
    /// Which device menu was open last (true: the microphone's): a press on the *other*
    /// arrow that closed it should still open that one.
    static LAST_DEVICE_MENU: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
