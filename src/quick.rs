//! The dock's own Quick Settings: a glass panel that rises out of the dock above the network,
//! sound and battery icons, with Wi-Fi, Bluetooth and mute switches, brightness and volume
//! sliders, and the battery.
//!
//! Wi-Fi and Bluetooth are switched with Windows' radio controls, brightness is set on the
//! monitor itself (DDC/CI; the slider only shows when the monitor answers). Those can take a
//! moment, so they run on a helper thread and the panel redraws when they're done.

use crate::gfx::{Engine, Gfx, v2};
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
const TILE_GAP: f32 = 12.0;
const LABEL_H: f32 = 24.0;
/// The "Add" title over the tiles you can add, while editing.
const ADD_H: f32 = 28.0;
const FOOT_H: f32 = 48.0;
const RADIUS: f32 = 8.0;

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
    /// Now Playing (Apple look): 0 the art (opens the player), 1 back, 2 play/pause, 3 next.
    Media(u8),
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
    /// HDR on/off; None when no screen can do it.
    hdr: Option<bool>,
}

static LIVE: Mutex<Live> = Mutex::new(Live { wifi: None, bluetooth: None, network: String::new(), paired: Vec::new(), brightness: Vec::new(), hdr: None });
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
fn with_monitor<R>(hmon: isize, f: impl FnOnce(HANDLE) -> Option<R>) -> Option<R> {
    use windows::Win32::Devices::Display::*;
    unsafe {
        let hmon = HMONITOR(hmon as *mut _);
        let mut n = 0u32;
        GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &mut n).ok()?;
        if n == 0 {
            return None;
        }
        let mut mons = vec![PHYSICAL_MONITOR::default(); n as usize];
        GetPhysicalMonitorsFromHMONITOR(hmon, &mut mons).ok()?;
        let r = f(mons[0].hPhysicalMonitor);
        let _ = DestroyPhysicalMonitors(&mons);
        r
    }
}

fn read_brightness(hmon: isize) -> Option<f32> {
    use windows::Win32::Devices::Display::*;
    with_monitor(hmon, |h| unsafe {
        let (mut lo, mut cur, mut hi) = (0u32, 0u32, 0u32);
        if GetMonitorBrightness(h, &mut lo, &mut cur, &mut hi) == 0 || hi <= lo {
            return None;
        }
        Some((cur - lo) as f32 / (hi - lo) as f32)
    })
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
fn refresh_async(displays: Vec<isize>) {
    let opening = OPENING.load(Ordering::Relaxed);
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let (wifi, bluetooth) = read_radios();
        let network = read_network();
        let paired = read_paired();
        let hdr = crate::tiles::hdr();
        if let Ok(mut l) = LIVE.lock() {
            l.wifi = wifi;
            l.bluetooth = bluetooth;
            l.network = network;
            l.paired = paired;
            l.hdr = hdr;
        }
        tell_panel();
        // The monitors are slowest to answer (and only some can).
        let brightness: Vec<(isize, f32)> = displays.into_iter().filter_map(|h| Some((h, read_brightness(h)?))).collect();
        if let Ok(mut l) = LIVE.lock() {
            // Only for the opening that asked (the settings, or the screens, may differ now).
            if OPENING.load(Ordering::Relaxed) == opening {
                l.brightness = brightness;
            }
        }
        tell_panel();
    });
}

/// Turns Wi-Fi (`wifi`) or Bluetooth on or off.
fn switch_radio(wifi: bool, on: bool) {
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
            with_monitor(hmon, |h| unsafe {
                let (mut lo, mut cur, mut hi) = (0u32, 0u32, 0u32);
                if GetMonitorBrightness(h, &mut lo, &mut cur, &mut hi) != 0 && hi > lo {
                    let v = lo + ((hi - lo) as f32 * level).round() as u32;
                    SetMonitorBrightness(h, v);
                }
                Some(())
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
    /// Sizes for the buttons and sliders (Windows, or Apple cards), read when it opens.
    look: crate::look::QsLook,
    /// The Apple look's cards, laid out (see [`bento`]).
    bento: Bento,
    /// The microphone's level and whether it's muted (None: no microphone).
    mic: Option<(f32, bool)>,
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
        OPENING.fetch_add(1, Ordering::Relaxed);
        c.opts = Opts::load();
        c.look = crate::look::qs_look(&crate::config::Config::load().0);
        c.mic = crate::audio::mic();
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
        refresh_async(c.displays());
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
            look: crate::look::qs_look(&crate::config::Config::default()),
            bento: Bento::default(),
            mic: None,
        })
    }
}

impl Quick {
    /// The tiles you could add (while editing).
    fn spares(&self) -> Vec<crate::tiles::Tile> {
        crate::tiles::ALL.iter().copied().filter(|t| !self.tiles.contains(t)).collect()
    }

    /// Drawn as Apple's bento of cards (not while choosing tiles, which keeps the grid).
    fn bento_on(&self) -> bool {
        self.look.cards && !self.editing && self.edit_anim.is_none()
    }

    fn rows(n: usize) -> f32 {
        n.div_ceil(3) as f32
    }

    /// Where the "Add" section starts (while editing).
    fn spares_y(&self) -> f32 {
        TILE_Y + Self::rows(self.tiles.len()) * self.look.pitch
    }

    /// How tall the "Add" section is, fully open.
    fn add_h(&self) -> f32 {
        ADD_H + Self::rows(self.spares().len()) * self.look.pitch
    }

    fn sliders_y(&self) -> f32 {
        self.spares_y() + self.add_h() * self.add_open + 4.0
    }

    fn height(&self) -> f32 {
        if self.bento_on() {
            return self.bento.h;
        }
        self.foot_y() + FOOT_H
    }

    fn foot_y(&self) -> f32 {
        self.sliders_y() + self.look.slider_h * self.sliders.len() as f32 + 8.0
    }

    /// The layers that move as it opens and closes.
    fn glass(&self) -> crate::morph::Glass<'_> {
        crate::morph::Glass { panel: &self.panel, content: &self.content, brush: &self.brush, round: &self.round }
    }

    /// The displays whose brightness it shows: every one, or the one it opens on (none if
    /// brightness is turned off in Settings).
    fn displays(&self) -> Vec<isize> {
        match (self.opts.brightness, self.opts.brightness_all) {
            (false, _) => Vec::new(),
            (true, true) => all_displays(),
            (true, false) => vec![self.monitor],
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
        self.bento = bento(&self.tiles, self.sliders.len(), crate::media::current().is_some());
        let have = self.sliders.iter().filter(|s| matches!(s, Slider::Brightness(_))).count();
        let may_come = self.displays().len().saturating_sub(have);
        unsafe {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromRect(&self.zone, MONITOR_DEFAULTTONEAREST), &mut mi);
            let screen = mi.rcMonitor;
            let probe = WindowFromPoint(POINT { x: (self.zone.left + self.zone.right) / 2, y: (self.zone.top + self.zone.bottom) / 2 });
            self.s = GetDpiForWindow(probe).max(96) as f32 / 96.0;
            let s = self.s;
            let (w, h) = ((W * s).round() as i32, (self.height() * s).round() as i32);
            let centre = (self.zone.left + self.zone.right) / 2;
            let x = crate::gfx::fit(centre - w / 2, screen.left + (8.0 * s) as i32, screen.right - w - (8.0 * s) as i32);
            let y = self.dock_top - (10.0 * s) as i32 - h;
            let panel = RECT { left: x, top: y, right: x + w, bottom: y + h };
            let spare = (self.look.slider_h * may_come as f32 * s).round() as i32;
            // And room for the "Add" section to open in without moving the window.
            let adding = (self.add_h() * (1.0 - self.add_open) * s).round() as i32;
            let room = RECT { top: panel.top - spare - adding, ..panel };
            let moved = self.stage.place(self.hwnd, self.from, self.from_r, panel, room, s);
            let _ = self.surface.Resize(SizeInt32 { Width: w, Height: h });
            let (dark, _) = crate::settings::theme();
            let edge = if dark { Color { A: 40, R: 255, G: 255, B: 255 } } else { Color { A: 30, R: 0, G: 0, B: 0 } };
            // Apple: each card its own glass, the gaps clear.
            let (cards, radius) = if self.bento_on() { (self.bento.cards.iter().map(|c| c.px(s)).collect(), BENTO_R) } else { (Vec::new(), RADIUS) };
            self.round.set_cards(cards, &self.brush);
            let _ = self.round.fit(&self.gfx, &self.panel, radius * s, s.max(1.0).round(), edge);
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
        let mut all: Vec<(crate::tiles::Tile, D2D_RECT_F, bool)> = self.tiles.iter().enumerate().map(|(i, &tile)| (tile, self.rect(Hit::Tile(i)), false)).collect();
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
        let (old_h, old_panel) = (self.height(), self.stage.panel());
        self.finish_moves();
        change(self);
        self.layout();
        let s = self.s;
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
        (0..self.tiles.len())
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
        let (w, h) = (self.tile_w() * self.s, self.look.tile_h * self.s);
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
        if self.bento_on() {
            let b = &self.bento;
            let slider = |sl: Slider| self.sliders.iter().position(|&x| x == sl).and_then(|i| b.sliders.get(i)).copied().unwrap_or_default();
            let media = b.media.unwrap_or_default();
            let bx = match hit {
                Hit::Tile(i) => b.tiles.get(i).map_or(Bx::default(), |t| t.0),
                Hit::Spare(_) | Hit::Icon(_) => Bx::default(),
                Hit::Track(sl) => slider(sl).track,
                Hit::Devices(sl) => slider(sl).devices,
                Hit::Media(0) => media.art,
                Hit::Media(1) => media.prev,
                Hit::Media(2) => media.toggle,
                Hit::Media(_) => media.next,
                Hit::Edit => b.foot.edit,
                Hit::Battery => b.foot.battery,
                Hit::Settings => b.foot.settings,
                Hit::Power => b.foot.power,
            };
            return bx.px(s);
        }
        let r = |l: f32, t: f32, w: f32, h: f32| D2D_RECT_F { left: l * s, top: t * s, right: (l + w) * s, bottom: (t + h) * s };
        let sy = self.sliders_y();
        // The 36-pixel controls sit in the middle of their row.
        let pad_y = (self.look.slider_h - 36.0) / 2.0;
        let row = |sl: Slider| sy + self.look.slider_h * self.sliders.iter().position(|&x| x == sl).unwrap_or(0) as f32;
        let cell = |i: usize, top: f32| { let (x, y, w, h) = cell(&self.look, i, top); r(x, y, w, h) };
        match hit {
            Hit::Tile(i) => cell(i, TILE_Y),
            Hit::Spare(i) => cell(i, self.spares_y() + ADD_H),
            Hit::Edit => r(W - SIDE - 116.0, self.foot_y() + 6.0, 36.0, 36.0),
            Hit::Icon(sl) => r(SIDE - 4.0, row(sl) + pad_y, 36.0, 36.0),
            Hit::Track(sl) => r(SIDE + 40.0, row(sl) + pad_y, W - SIDE * 2.0 - 40.0 - 44.0 - self.arrow_room(), 36.0),
            Hit::Devices(sl) => r(W - SIDE - 28.0, row(sl) + pad_y, 28.0, 36.0),
            Hit::Battery => r(SIDE - 4.0, self.foot_y() + 6.0, 120.0, 36.0),
            Hit::Settings => r(W - SIDE - 76.0, self.foot_y() + 6.0, 36.0, 36.0),
            Hit::Power => r(W - SIDE - 36.0, self.foot_y() + 6.0, 36.0, 36.0),
            Hit::Media(_) => r(0.0, 0.0, 0.0, 0.0),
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
        let mut all: Vec<Hit> = (0..self.tiles.len()).map(Hit::Tile).collect();
        if self.editing {
            all.extend((0..self.spares().len()).map(Hit::Spare));
        }
        all.push(Hit::Edit);
        all.push(Hit::Settings);
        all.push(Hit::Power);
        if self.opts.battery && crate::status::battery_now().is_some() {
            all.push(Hit::Battery);
        }
        if self.bento_on() && self.bento.media.is_some() && crate::media::current().is_some() {
            all.extend((0..4).map(Hit::Media));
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
        if self.bento_on() {
            // The bar's fill always covers its icon: half its height at each end.
            let h = r.bottom - r.top;
            return ((x - r.left - h / 2.0) / (r.right - r.left - h).max(1.0)).clamp(0.0, 1.0);
        }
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

    /// Apple's bento (the cards themselves are the glass: see `layout`): the buttons, the
    /// sliders and Now Playing. The footer is drawn with the rest of `paint`.
    fn paint_bento(&self, ctx: &ID2D1DeviceContext, dark: bool, muted: bool) -> Result<()> {
        use crate::tiles::Tile;
        let s = self.s;
        let l = live();
        let ink = if dark { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) };
        let colour = |c: (f32, f32, f32), a: f32| D2D1_COLOR_F { r: c.0, g: c.1, b: c.2, a };
        unsafe {
            let fill = |r: D2D_RECT_F, rad: f32, c: D2D1_COLOR_F| -> Result<()> {
                ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: rad * s, radiusY: rad * s }, &ctx.CreateSolidColorBrush(&c, None)?);
                Ok(())
            };
            let circle = |cx: f32, cy: f32, rad: f32, c: D2D1_COLOR_F| -> Result<()> {
                ctx.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: rad * s, radiusY: rad * s }, &ctx.CreateSolidColorBrush(&c, None)?);
                Ok(())
            };
            let text = |txt: &str, r: D2D_RECT_F, size: f32, bold: bool, align: DWRITE_TEXT_ALIGNMENT, c: D2D1_COLOR_F, font: PCWSTR| -> Result<()> {
                let fmt = self.dwrite.CreateTextFormat(font, None, if bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL }, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * s, w!("en-us"))?;
                fmt.SetTextAlignment(align)?;
                fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                let _ = fmt.SetTrimming(&trim, None);
                let wide: Vec<u16> = txt.encode_utf16().collect();
                ctx.DrawText(&wide, &fmt, &r, &ctx.CreateSolidColorBrush(&c, None)?, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                Ok(())
            };
            let ui = w!("Segoe UI Variable Text");
            let icons = w!("Segoe Fluent Icons");
            // Small grey words (Apple's secondary label).
            let grey = if dark { colour(crate::look::rgb(0x98, 0x98, 0x9F), 1.0) } else { colour(crate::look::rgb(0x6E, 0x6E, 0x73), 1.0) };
            let strong = colour(ink, 0.92);
            let white = colour((1.0, 1.0, 1.0), 1.0);
            let hovered = |h: Hit| self.hover == Some(h);

            // The buttons.
            for (i, &tile) in self.tiles.iter().enumerate() {
                let Some(&(bx, form)) = self.bento.tiles.get(i) else { continue };
                let r = bx.px(s);
                let onoff = |v: Option<bool>| match v {
                    Some(true) => "On".to_string(),
                    Some(false) => "Off".to_string(),
                    None => String::new(),
                };
                let (glyph, name, status, on): (Option<&str>, String, String, bool) = match tile {
                    Tile::Wifi => {
                        let wired = l.network == "Ethernet";
                        let status = if wired {
                            "Connected".into()
                        } else if l.wifi == Some(true) && !l.network.is_empty() {
                            short(&l.network)
                        } else {
                            onoff(l.wifi)
                        };
                        (if wired { Some("\u{E839}") } else { tile.glyph() }, if wired { "Ethernet".into() } else { "Wi-Fi".into() }, status, l.wifi == Some(true) || wired)
                    }
                    Tile::Bluetooth => {
                        let status = match (l.bluetooth, l.paired.as_slice()) {
                            (Some(true), [one]) => short(one),
                            (Some(true), [first, rest @ ..]) if !rest.is_empty() => format!("{} +{}", short(first), rest.len()),
                            (v, _) => onoff(v),
                        };
                        (tile.glyph(), tile.label().into(), status, l.bluetooth == Some(true))
                    }
                    Tile::Mute => (Some(if muted { "\u{E74F}" } else { "\u{E767}" }), "Mute".into(), onoff(self.volume.map(|(_, m)| m)), muted),
                    Tile::Hdr => (None, "HDR".into(), onoff(l.hdr), l.hdr == Some(true)),
                    Tile::DarkMode => {
                        let d = crate::tiles::dark_mode();
                        (tile.glyph(), tile.label().into(), onoff(Some(d)), d)
                    }
                    _ => (tile.glyph(), tile.label().into(), String::new(), false),
                };
                let disc = if on { colour(self.look.on_disc, 1.0) } else { colour(ink, if dark { 0.14 } else { 0.08 }) };
                let gcol = if on { white } else { strong };
                let draw_glyph = |c: D2D_RECT_F| -> Result<()> {
                    match glyph {
                        Some(g) => text(g, c, 14.0, false, DWRITE_TEXT_ALIGNMENT_CENTER, gcol, icons),
                        None => text("HDR", c, 9.0, true, DWRITE_TEXT_ALIGNMENT_CENTER, gcol, ui),
                    }
                };
                match form {
                    Form::Row => {
                        if hovered(Hit::Tile(i)) {
                            fill(r, 12.0, colour(ink, 0.06))?;
                        }
                        let (cx, cy) = (r.left + 24.0 * s, (r.top + r.bottom) / 2.0);
                        circle(cx, cy, 16.0, disc)?;
                        draw_glyph(D2D_RECT_F { left: cx - 16.0 * s, top: cy - 16.0 * s, right: cx + 16.0 * s, bottom: cy + 16.0 * s })?;
                        let tx = r.left + 46.0 * s;
                        if status.is_empty() {
                            text(&name, D2D_RECT_F { left: tx, top: r.top, right: r.right - 4.0 * s, bottom: r.bottom }, 13.0, true, DWRITE_TEXT_ALIGNMENT_LEADING, strong, ui)?;
                        } else {
                            text(&name, D2D_RECT_F { left: tx, top: cy - 17.0 * s, right: r.right - 4.0 * s, bottom: cy }, 13.0, true, DWRITE_TEXT_ALIGNMENT_LEADING, strong, ui)?;
                            text(&status, D2D_RECT_F { left: tx, top: cy, right: r.right - 4.0 * s, bottom: cy + 16.0 * s }, 11.5, false, DWRITE_TEXT_ALIGNMENT_LEADING, grey, ui)?;
                        }
                    }
                    Form::Round => {
                        let (cx, cy) = ((r.left + r.right) / 2.0, r.top + 24.0 * s);
                        let k = if hovered(Hit::Tile(i)) { 17.5 } else { 16.0 };
                        circle(cx, cy, k, disc)?;
                        draw_glyph(D2D_RECT_F { left: cx - 16.0 * s, top: cy - 16.0 * s, right: cx + 16.0 * s, bottom: cy + 16.0 * s })?;
                        text(&name, D2D_RECT_F { left: r.left + 2.0 * s, top: r.top + 42.0 * s, right: r.right - 2.0 * s, bottom: r.top + 56.0 * s }, 11.0, false, DWRITE_TEXT_ALIGNMENT_CENTER, grey, ui)?;
                    }
                }
            }

            // The sliders: a title, and a thick bar with its icon inside.
            let screens = self.sliders.iter().filter(|x| matches!(x, Slider::Brightness(_))).count();
            let mut screen = 0;
            for (i, &sl) in self.sliders.iter().enumerate() {
                let Some(b) = self.bento.sliders.get(i) else { continue };
                let v = self.value(sl);
                let title = match sl {
                    Slider::Brightness(_) => {
                        screen += 1;
                        if screens > 1 { format!("Display {screen}") } else { "Display".into() }
                    }
                    Slider::Volume => "Sound".into(),
                    Slider::Mic => "Microphone".into(),
                };
                text(&title, b.title.px(s), 13.0, true, DWRITE_TEXT_ALIGNMENT_LEADING, strong, ui)?;
                if self.devices_for(sl) {
                    let dr = b.devices.px(s);
                    if hovered(Hit::Devices(sl)) {
                        fill(dr, 8.0, colour(ink, 0.08))?;
                    }
                    text("\u{E76C}", dr, 12.0, false, DWRITE_TEXT_ALIGNMENT_CENTER, strong, icons)?;
                }
                let tr = b.track.px(s);
                let h = tr.bottom - tr.top;
                let dim = (sl == Slider::Volume && muted) || (sl == Slider::Mic && self.mic.is_some_and(|(_, m)| m));
                fill(tr, b.track.h / 2.0, colour(ink, if dark { 0.14 } else { 0.08 }))?;
                // White on dark; near-black on light (white wouldn't show on a light card).
                let (bar, on_bar) = if dark { ((1.0, 1.0, 1.0), (0.07, 0.07, 0.08)) } else { ((0.11, 0.11, 0.12), (1.0, 1.0, 1.0)) };
                let full = D2D_RECT_F { right: tr.left + h + (tr.right - tr.left - h) * v, ..tr };
                fill(full, b.track.h / 2.0, colour(bar, if dim { 0.45 } else if self.sliding == Some(sl) { 1.0 } else { 0.94 }))?;
                let glyph = match sl {
                    Slider::Brightness(_) => "\u{E706}",
                    Slider::Mic if dim => "\u{EC54}",
                    Slider::Mic => "\u{E720}",
                    Slider::Volume if muted || v <= 0.001 => "\u{E74F}",
                    Slider::Volume if v < 0.34 => "\u{E993}",
                    Slider::Volume if v < 0.67 => "\u{E994}",
                    Slider::Volume => "\u{E995}",
                };
                text(glyph, D2D_RECT_F { right: tr.left + h, ..tr }, 12.0, false, DWRITE_TEXT_ALIGNMENT_CENTER, colour(on_bar, 1.0), icons)?;
            }

            // Now Playing.
            if let (Some(m), Some(now)) = (self.bento.media, crate::media::current()) {
                let art = m.art.px(s);
                let mut drawn = false;
                if let Some(a) = now.art.as_ref() {
                    let (px, iw, ih) = (&a.0, a.1, a.2);
                    let props = D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                        dpiX: 96.0,
                        dpiY: 96.0,
                        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                        colorContext: std::mem::ManuallyDrop::new(None),
                    };
                    if let Ok(bmp) = ctx.CreateBitmap(D2D_SIZE_U { width: iw, height: ih }, Some(px.as_ptr() as *const _), iw * 4, &props) {
                        // Cropped to a square from the middle, with rounded corners.
                        let side = iw.min(ih) as f32;
                        let src = D2D_RECT_F { left: (iw as f32 - side) / 2.0, top: (ih as f32 - side) / 2.0, right: (iw as f32 + side) / 2.0, bottom: (ih as f32 + side) / 2.0 };
                        let tile = ctx.CreateBitmapBrush(&bmp, None, None)?;
                        let k = (art.right - art.left) / side;
                        tile.SetTransform(&(Matrix3x2::translation(-src.left, -src.top) * Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: art.left, M32: art.top }));
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: art, radiusX: 9.0 * s, radiusY: 9.0 * s }, &tile);
                        drawn = true;
                    }
                }
                if !drawn {
                    fill(art, 9.0, colour((1.0, 0.37, 0.43), 1.0))?;
                    text("\u{E8D6}", art, 16.0, false, DWRITE_TEXT_ALIGNMENT_CENTER, white, icons)?;
                }
                let tl = art.right + 12.0 * s;
                let tr = m.prev.px(s).left - 6.0 * s;
                let mid = (art.top + art.bottom) / 2.0;
                text(&now.title, D2D_RECT_F { left: tl, top: mid - 18.0 * s, right: tr, bottom: mid }, 13.0, true, DWRITE_TEXT_ALIGNMENT_LEADING, strong, ui)?;
                text(&now.artist, D2D_RECT_F { left: tl, top: mid, right: tr, bottom: mid + 16.0 * s }, 11.5, false, DWRITE_TEXT_ALIGNMENT_LEADING, grey, ui)?;
                for (k, g, can) in [(1u8, "\u{E892}", now.can_prev), (2, if now.playing { "\u{E769}" } else { "\u{E768}" }, now.can_toggle), (3, "\u{E893}", now.can_next)] {
                    let br = self.rect(Hit::Media(k));
                    if hovered(Hit::Media(k)) && can {
                        circle((br.left + br.right) / 2.0, (br.top + br.bottom) / 2.0, 16.0, colour(ink, 0.08))?;
                    }
                    text(g, br, 15.0, false, DWRITE_TEXT_ALIGNMENT_CENTER, colour(ink, if can { 0.92 } else { 0.35 }), icons)?;
                }
            }
        }
        Ok(())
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

                let look = self.look;
                // Your tiles, then (while choosing) the ones you could add, fading in.
                let mut cells: Vec<(Hit, crate::tiles::Tile)> = self.tiles.iter().enumerate().map(|(i, &t)| (Hit::Tile(i), t)).collect();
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
                // (Apple's bento draws its own cards: see `paint_bento`.)
                if self.bento_on() {
                    cells.clear();
                }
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
                        let sh = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: r.left, top: r.top + 4.0 * s, right: r.right, bottom: r.bottom + 4.0 * s }, radiusX: (look.tile_r + 1.0) * s, radiusY: (look.tile_r + 1.0) * s };
                        ctx.FillRoundedRectangle(&sh, &ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.28 }, None)?);
                        // Solid underneath, so the tiles it passes over don't show through.
                        let base = if dark { D2D1_COLOR_F { r: 0.17, g: 0.17, b: 0.18, a: 0.97 } } else { D2D1_COLOR_F { r: 0.95, g: 0.95, b: 0.96, a: 0.97 } };
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: look.tile_r * s, radiusY: look.tile_r * s }, &ctx.CreateSolidColorBrush(&base, None)?);
                    }
                    let shown = |draw: &mut dyn FnMut() -> Result<()>| -> Result<()> { if spare { in_add(draw) } else { draw() } };
                    shown(&mut || {
                    use crate::tiles::Tile;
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
                        Tile::Hdr => (None, tile.label().into(), l.hdr),
                        Tile::DarkMode => (tile.glyph(), tile.label().into(), Some(crate::tiles::dark_mode())),
                        _ => (tile.glyph(), tile.label().into(), Some(false)),
                    };
                    let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: look.tile_r * s, radiusY: look.tile_r * s };
                    // A tile that's on loses its colour while you choose tiles.
                    let lit = if state == Some(true) { 1.0 - et } else { 0.0 };
                    let on = lit > 0.5;
                    let state = if et > 0.5 { Some(false) } else { state };
                    let hovered = self.hover == Some(hit);
                    // Apple: a card with a round icon at the top left (blue when on) and the
                    // name inside, under it.
                    let disc = D2D_RECT_F { left: r.left + 10.0 * s, top: r.top + 8.0 * s, right: r.left + 38.0 * s, bottom: r.top + 36.0 * s };
                    if look.cards {
                        let (cr, cg, cb, ca) = crate::look::card_fill(dark);
                        let k = if hovered { 1.6 } else { 1.0 };
                        ctx.FillRoundedRectangle(&rr, &ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: cr, g: cg, b: cb, a: ca * k }, None)?);
                        let round = D2D1_ELLIPSE { point: D2D_POINT_2F { x: (disc.left + disc.right) / 2.0, y: (disc.top + disc.bottom) / 2.0 }, radiusX: 14.0 * s, radiusY: 14.0 * s };
                        ctx.FillEllipse(&round, &brush(if dark { 0.12 } else { 0.08 })?);
                        if lit > 0.0 {
                            let blue = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: look.on_disc.0, g: look.on_disc.1, b: look.on_disc.2, a: lit }, None)?;
                            ctx.FillEllipse(&round, &blue);
                        }
                    } else if lit < 1.0 {
                        ctx.FillRoundedRectangle(&rr, &brush(if hovered && lit == 0.0 { 0.12 } else { 0.06 })?);
                        let edge = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: r.left + 0.5, top: r.top + 0.5, right: r.right - 0.5, bottom: r.bottom - 0.5 }, ..rr };
                        ctx.DrawRoundedRectangle(&edge, &brush(0.08)?, 1.0, None);
                    }
                    if lit > 0.0 && !look.cards {
                        accent_b.SetOpacity(lit);
                        ctx.FillRoundedRectangle(&rr, &accent_b);
                        accent_b.SetOpacity(1.0);
                        if hovered {
                            ctx.FillRoundedRectangle(&rr, &brush(0.12)?);
                        }
                    }
                    let gb: ID2D1Brush = if on && look.cards { ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?.cast()? } else if on { on_accent.cast()? } else { brush(if state.is_none() || spare { 0.45 } else { 0.9 })?.cast()? };
                    let gr = if look.cards { disc } else { r };
                    match glyph {
                        Some(g) => text(g, gr, if look.cards { 14.0 } else { 16.0 }, DWRITE_TEXT_ALIGNMENT_CENTER, &gb, icons)?,
                        // HDR has no icon: the word itself, small and bold.
                        None => {
                            let fmt = self.dwrite.CreateTextFormat(ui, None, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, if look.cards { 9.0 } else { 12.0 } * s, w!("en-us"))?;
                            fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                            let wide: Vec<u16> = "HDR".encode_utf16().collect();
                            ctx.DrawText(&wide, &fmt, &gr, &gb, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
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
                    let (lr, align) = if look.label_inside {
                        (D2D_RECT_F { left: r.left + 10.0 * s, top: r.bottom - 26.0 * s, right: r.right - 8.0 * s, bottom: r.bottom - 6.0 * s }, DWRITE_TEXT_ALIGNMENT_LEADING)
                    } else {
                        (D2D_RECT_F { left: r.left - 4.0 * s, top: r.bottom + 2.0 * s, right: r.right + 4.0 * s, bottom: r.bottom + LABEL_H * s }, DWRITE_TEXT_ALIGNMENT_CENTER)
                    };
                    text(&label, lr, 12.0, align, &brush(if spare { 0.6 } else { 0.9 })?.cast()?, ui)
                    })?;
                }

                // Sliders.
                let shown_sliders: &[Slider] = if self.bento_on() { &[] } else { &self.sliders };
                for &sl in shown_sliders {
                    let icon_r = self.rect(Hit::Icon(sl));
                    if look.cards {
                        // Apple: each slider on its own wide card.
                        let card = D2D_RECT_F { left: (SIDE - 6.0) * s, top: icon_r.top - 6.0 * s, right: (W - SIDE + 6.0) * s, bottom: icon_r.bottom + 6.0 * s };
                        let (cr, cg, cb, ca) = crate::look::card_fill(dark);
                        let rr = D2D1_ROUNDED_RECT { rect: card, radiusX: look.tile_r * s, radiusY: look.tile_r * s };
                        ctx.FillRoundedRectangle(&rr, &ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: cr, g: cg, b: cb, a: ca }, None)?);
                    }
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
                    // Apple: a thick bar filled in white (dark ink on light), with a round knob.
                    let half = if look.cards { 6.0 } else { 2.0 };
                    let line = |a: f32, b: f32, br: &ID2D1Brush| {
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: a - if look.cards { half * s } else { 0.0 }, top: cy - half * s, right: b + if look.cards { half * s } else { 0.0 }, bottom: cy + half * s }, radiusX: half * s, radiusY: half * s }, br);
                    };
                    let dim = (sl == Slider::Volume && muted) || (sl == Slider::Mic && self.mic.is_some_and(|(_, m)| m));
                    if look.cards {
                        line(x0, x1, &brush(if dark { 0.16 } else { 0.1 })?.cast()?);
                        line(x0, xv, &brush(if dim { 0.4 } else if dark { 0.92 } else { 0.7 })?.cast()?);
                        let knob = D2D1_ELLIPSE { point: D2D_POINT_2F { x: xv, y: cy }, radiusX: 8.0 * s, radiusY: 8.0 * s };
                        ctx.FillEllipse(&knob, &ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?);
                        ctx.DrawEllipse(&knob, &ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.18 }, None)?, 1.0, None);
                    } else {
                        line(x0, x1, &brush(if dark { 0.35 } else { 0.3 })?.cast()?);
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

                // Footer: battery, editing the tiles, all settings, and power.
                let fy = self.foot_y() * s;
                let footer = D2D_RECT_F { left: 0.0, top: fy, right: W * s, bottom: self.height() * s };
                if self.bento_on() {
                    self.paint_bento(&ctx, dark, muted)?;
                } else {
                    ctx.FillRectangle(&footer, &brush(if dark { 0.04 } else { 0.03 })?);
                    ctx.FillRectangle(&D2D_RECT_F { left: 0.0, top: fy, right: W * s, bottom: fy + 1.0 }, &brush(0.08)?);
                }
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
        use crate::tiles::Tile;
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
                Tile::Hdr => match l.hdr {
                    Some(on) => {
                        if let Ok(mut lv) = LIVE.lock() {
                            lv.hdr = Some(!on);
                        }
                        crate::tiles::set_hdr(!on);
                        // The screen blinks while it switches; read back what really happened.
                        refresh_async(self.displays());
                    }
                    None => return Some(Tile::Hdr.page()),
                },
                Tile::DarkMode => crate::tiles::set_dark_mode(!crate::tiles::dark_mode()),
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
            Hit::Media(k) => {
                use crate::media::Button;
                match k {
                    0 => crate::media::open_player(),
                    1 => crate::media::press(Button::Previous),
                    2 => crate::media::press(Button::PlayPause),
                    _ => crate::media::press(Button::Next),
                }
            }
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
            // Anywhere else on a slider's row (its card, in the Apple look) is that slider too.
            _ if self.bento_on() && let Some(i) = self.bento.sliders.iter().position(|b| { let c = b.card.px(self.s); y >= c.top && y < c.bottom }) => self.sliders[i],
            _ if !self.bento_on() && let Some(i) = slider_row(&self.look, self.sliders_y(), self.sliders.len(), y / self.s) => self.sliders[i],
            _ if self.sliders.contains(&Slider::Volume) => Slider::Volume,
            _ => return,
        };
        let v = (self.value(sl) + if up { 0.02 } else { -0.02 }).clamp(0.0, 1.0);
        self.set(sl, v);
    }
}

/// What a click on the power button hands back (not a Windows page).
const POWER: &str = "harbor:power";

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

// ---- Apple's bento layout: cards of different sizes fitted together, like Control Center.

/// A box (x, y, width, height) in DIPs.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
struct Bx {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Bx {
    fn px(self, s: f32) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x * s, top: self.y * s, right: (self.x + self.w) * s, bottom: (self.y + self.h) * s }
    }
}

/// How a button is drawn in the bento: a row (round icon, name and state beside it) or a round
/// button with its name under it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Form {
    Row,
    Round,
}

#[derive(Clone, Copy, Debug, Default)]
struct SliderBox {
    card: Bx,
    title: Bx,
    /// The thick bar (its icon inside).
    track: Bx,
    devices: Bx,
}

#[derive(Clone, Copy, Debug, Default)]
struct MediaBox {
    card: Bx,
    art: Bx,
    prev: Bx,
    toggle: Bx,
    next: Bx,
}

#[derive(Clone, Copy, Debug, Default)]
struct FootBox {
    card: Bx,
    battery: Bx,
    edit: Bx,
    settings: Bx,
    power: Bx,
}

#[derive(Clone, Debug, Default)]
struct Bento {
    h: f32,
    /// Every card (the glass shows only under these).
    cards: Vec<Bx>,
    /// Each of your buttons, in order: where, and how it's drawn.
    tiles: Vec<(Bx, Form)>,
    sliders: Vec<SliderBox>,
    media: Option<MediaBox>,
    foot: FootBox,
}

/// The gap between cards, a row of cards, and their corners.
const BENTO_GAP: f32 = 10.0;
const BENTO_U: f32 = 60.0;
const BENTO_R: f32 = 18.0;
/// A connection button's row in the tall card.
const BENTO_LINE: f32 = 44.0;

/// Lays out the bento: the connection buttons (Wi-Fi, Bluetooth) as rows on a tall card at the
/// left; the next button on a card of its own; the rest two to a card as round buttons; then a
/// card for each slider, Now Playing (`media`), and the footer.
fn bento(tiles: &[crate::tiles::Tile], sliders: usize, media: bool) -> Bento {
    use crate::tiles::Tile;
    let (g, u) = (BENTO_GAP, BENTO_U);
    let cw = (W - g) / 2.0;
    let mut b = Bento { tiles: vec![(Bx::default(), Form::Round); tiles.len()], ..Default::default() };
    let conn: Vec<usize> = (0..tiles.len()).filter(|&i| matches!(tiles[i], Tile::Wifi | Tile::Bluetooth)).collect();
    let tall = conn.len() >= 2;
    // Places on the grid of half-width cards, row by row; the tall card takes the left of the
    // first two rows.
    let mut slots: Vec<(f32, f32)> = Vec::new();
    let next_slot = |slots: &mut Vec<(f32, f32)>| {
        let i = slots.len();
        let (col, row) = if tall {
            match i {
                0 => (1, 0),
                1 => (1, 1),
                k => ((k - 2) % 2, 2 + (k - 2) / 2),
            }
        } else {
            (i % 2, i / 2)
        };
        let p = (col as f32 * (cw + g), row as f32 * (u + g));
        slots.push(p);
        p
    };
    let mut rest: Vec<usize> = (0..tiles.len()).collect();
    if tall {
        let card = Bx { x: 0.0, y: 0.0, w: cw, h: 2.0 * u + g };
        b.cards.push(card);
        let top = card.y + (card.h - BENTO_LINE * conn.len() as f32) / 2.0;
        for (k, &i) in conn.iter().enumerate() {
            b.tiles[i] = (Bx { x: card.x + 6.0, y: top + k as f32 * BENTO_LINE, w: cw - 12.0, h: BENTO_LINE }, Form::Row);
        }
        rest.retain(|i| !conn.contains(i));
    }
    let mut rows_used = if tall { 2.0 } else { 0.0 };
    let mut k = 0;
    while k < rest.len() {
        let (x, y) = next_slot(&mut slots);
        // A button left on its own at the start of a row: a row on a card across the panel.
        let alone = k == rest.len() - 1 && x == 0.0;
        let card = Bx { x, y, w: if alone { W } else { cw }, h: u };
        b.cards.push(card);
        rows_used = f32::max(rows_used, (y + u + g) / (u + g));
        if k == 0 || alone {
            // The first one (and one left alone): a row on a card of its own.
            b.tiles[rest[k]] = (Bx { x: x + 6.0, y: y + (u - BENTO_LINE) / 2.0, w: card.w - 12.0, h: BENTO_LINE }, Form::Row);
            k += 1;
        } else {
            let half = cw / 2.0;
            for (j, &i) in rest[k..rest.len().min(k + 2)].iter().enumerate() {
                b.tiles[i] = (Bx { x: x + j as f32 * half, y, w: half, h: u }, Form::Round);
            }
            k += 2;
        }
    }
    let mut y = rows_used * (u + g);
    for _ in 0..sliders {
        let card = Bx { x: 0.0, y, w: W, h: 72.0 };
        b.cards.push(card);
        b.sliders.push(SliderBox {
            card,
            title: Bx { x: 14.0, y: y + 8.0, w: W - 70.0, h: 22.0 },
            track: Bx { x: 14.0, y: y + 36.0, w: W - 28.0, h: 26.0 },
            devices: Bx { x: W - 42.0, y: y + 4.0, w: 32.0, h: 30.0 },
        });
        y += card.h + g;
    }
    if media {
        let card = Bx { x: 0.0, y, w: W, h: 64.0 };
        b.cards.push(card);
        let btn = |k: f32| Bx { x: W - 12.0 - 32.0 * (k + 1.0) - 4.0 * k, y: y + 16.0, w: 32.0, h: 32.0 };
        b.media = Some(MediaBox { card, art: Bx { x: 12.0, y: y + 12.0, w: 40.0, h: 40.0 }, prev: btn(2.0), toggle: btn(1.0), next: btn(0.0) });
        y += card.h + g;
    }
    let card = Bx { x: 0.0, y, w: W, h: 48.0 };
    b.cards.push(card);
    let btn = |from_right: f32| Bx { x: W - 6.0 - from_right, y: y + 6.0, w: 36.0, h: 36.0 };
    b.foot = FootBox { card, battery: Bx { x: 6.0, y: y + 6.0, w: 120.0, h: 36.0 }, edit: btn(116.0), settings: btn(76.0), power: btn(36.0) };
    b.h = y + card.h;
    b
}

/// Which slider row (counted from the top) a height `y` falls in, if any.
fn slider_row(look: &crate::look::QsLook, top: f32, n: usize, y: f32) -> Option<usize> {
    let i = ((y - top) / look.slider_h).floor();
    (y >= top && (i as usize) < n).then_some(i as usize)
}

/// Where button i sits (x, y, width, height) in rows of three from `top`: the same numbers
/// draw it and decide what a click hits.
fn cell(look: &crate::look::QsLook, i: usize, top: f32) -> (f32, f32, f32, f32) {
    let tw = (W - SIDE * 2.0 - TILE_GAP * 2.0) / 3.0;
    (SIDE + (i % 3) as f32 * (tw + TILE_GAP), top + (i / 3) as f32 * look.pitch, tw, look.tile_h)
}

thread_local! {
    /// Which device menu was open last (true: the microphone's): a press on the *other*
    /// arrow that closed it should still open that one.
    static LAST_DEVICE_MENU: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_cells_are_todays() {
        let look = crate::look::qs_look(&crate::config::Config::default());
        let tw = (W - SIDE * 2.0 - TILE_GAP * 2.0) / 3.0;
        assert_eq!(cell(&look, 0, TILE_Y), (SIDE, TILE_Y, tw, 48.0));
        assert_eq!(cell(&look, 4, TILE_Y), (SIDE + tw + TILE_GAP, TILE_Y + 80.0, tw, 48.0));
    }

    use crate::tiles::Tile;

    fn inside(a: Bx, b: Bx) -> bool {
        a.x >= b.x - 0.01 && a.y >= b.y - 0.01 && a.x + a.w <= b.x + b.w + 0.01 && a.y + a.h <= b.y + b.h + 0.01
    }

    fn overlap(a: Bx, b: Bx) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    #[test]
    fn connection_buttons_share_a_tall_card_and_the_next_ones_fill_the_right() {
        let tiles = [Tile::Wifi, Tile::Bluetooth, Tile::Mute, Tile::Hdr, Tile::DarkMode, Tile::Snip];
        let b = bento(&tiles, 2, false);
        let tall = b.cards[0];
        assert_eq!((tall.x, tall.y), (0.0, 0.0));
        assert!(tall.h > 2.0 * BENTO_U);
        assert!(inside(b.tiles[0].0, tall) && inside(b.tiles[1].0, tall));
        assert_eq!((b.tiles[0].1, b.tiles[1].1), (Form::Row, Form::Row));
        // Mute: a card of its own at the top right; HDR and dark mode: round buttons sharing one.
        assert_eq!(b.tiles[2].1, Form::Row);
        assert!(b.tiles[2].0.x > tall.x + tall.w && b.tiles[2].0.y < BENTO_U);
        assert_eq!((b.tiles[3].1, b.tiles[4].1), (Form::Round, Form::Round));
        assert_eq!(b.tiles[3].0.y, b.tiles[4].0.y);
        // Snip: below the tall card.
        assert!(b.tiles[5].0.y >= tall.y + tall.h);
    }

    #[test]
    fn a_lone_last_button_gets_a_full_width_row_card() {
        // Ethernet and Bluetooth (tall card), Mute (row), HDR and Snip (pair): dark mode is alone.
        let tiles = [Tile::Wifi, Tile::Bluetooth, Tile::Mute, Tile::Hdr, Tile::Snip, Tile::DarkMode];
        let b = bento(&tiles, 0, false);
        assert_eq!(b.tiles[5].1, Form::Row);
        let card = *b.cards.iter().find(|c| inside(b.tiles[5].0, **c)).unwrap();
        assert_eq!((card.x, card.w), (0.0, W));
    }

    #[test]
    fn sliders_media_and_footer_are_full_width_cards_below_the_buttons() {
        let b = bento(&[Tile::Wifi, Tile::Mute], 2, true);
        let low = b.tiles.iter().fold(0.0f32, |m, t| m.max(t.0.y + t.0.h));
        for s in &b.sliders {
            assert_eq!((s.card.x, s.card.w), (0.0, W));
            assert!(s.card.y >= low && inside(s.track, s.card) && inside(s.devices, s.card));
        }
        let m = b.media.expect("media card");
        assert_eq!(m.card.w, W);
        assert!(m.card.y > b.sliders[1].card.y);
        assert!(b.foot.card.y > m.card.y);
        assert_eq!(b.h, b.foot.card.y + b.foot.card.h);
    }

    #[test]
    fn every_hit_sits_in_a_card_and_cards_never_overlap() {
        let all: Vec<Tile> = crate::tiles::ALL.to_vec();
        for n in 0..=all.len() {
            for (sliders, media) in [(0, false), (3, true)] {
                let b = bento(&all[..n], sliders, media);
                for (i, a) in b.cards.iter().enumerate() {
                    for c in &b.cards[i + 1..] {
                        assert!(!overlap(*a, *c), "{n} tiles: {a:?} {c:?}");
                    }
                    assert!(a.x >= 0.0 && a.x + a.w <= W + 0.01);
                }
                let in_a_card = |r: Bx| b.cards.iter().any(|c| inside(r, *c));
                assert_eq!(b.tiles.len(), n);
                assert!(b.tiles.iter().all(|t| in_a_card(t.0)));
                assert!(b.sliders.iter().all(|s| in_a_card(s.track) && in_a_card(s.devices)));
                assert!(b.media.iter().all(|m| [m.art, m.prev, m.toggle, m.next].into_iter().all(in_a_card)));
                let f = b.foot;
                assert!([f.battery, f.edit, f.settings, f.power].into_iter().all(in_a_card));
            }
        }
    }

    #[test]
    fn the_wheel_goes_to_the_slider_row_under_the_mouse() {
        let look = crate::look::qs_look(&crate::config::Config { popup_look: "apple".into(), ..Default::default() });
        let top = 200.0;
        assert_eq!(slider_row(&look, top, 3, top + 1.0), Some(0));
        assert_eq!(slider_row(&look, top, 3, top + look.slider_h + 1.0), Some(1));
        assert_eq!(slider_row(&look, top, 3, top - 1.0), None);
        assert_eq!(slider_row(&look, top, 3, top + 3.0 * look.slider_h + 1.0), None);
    }

    #[test]
    fn apple_cells_are_taller_and_pitch_follows() {
        let look = crate::look::qs_look(&crate::config::Config { popup_look: "apple".into(), ..Default::default() });
        let (_, y0, _, h) = cell(&look, 0, TILE_Y);
        let (_, y3, _, _) = cell(&look, 3, TILE_Y);
        assert_eq!(h, look.tile_h);
        assert_eq!(y3 - y0, look.pitch);
        // The next row never overlaps the card above it.
        assert!(look.pitch > look.tile_h);
    }
}
