//! The dock itself: items, layout, magnification, labels, clicks and menus.

use crate::apps::{self, APPS_FOLDER, Target, WinInfo, WindowScanner};
use crate::config::{self, Config, PinnedApp, parse_color};
use crate::filedrop::{Allowed, DropAction, Dropped, Slot};
use crate::gfx::{Gfx, IconShape, IconStyle, color, ms, v2, v3};
use crate::preview::{Preview, PreviewClick};
use std::collections::HashMap;
use std::rc::Rc;
use windows::Foundation::Numerics::Vector3;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub const TIMER_REFRESH: usize = 1;
pub const TIMER_REGION: usize = 2;
pub const TIMER_CONFIG: usize = 3;
pub const TIMER_REBUILD: usize = 4;
pub const TIMER_AUTOHIDE: usize = 5;
/// Controller timer: windows moved or resized; docks re-check whether one is in their way.
pub const TIMER_SMART: usize = 6;
/// Controller timer: hide the Windows taskbar again after Windows showed it.
pub const TIMER_TASKBAR: usize = 7;
/// Dock timer: the mouse has rested on an open app long enough to show its window previews.
pub const TIMER_PREVIEW: usize = 8;
/// Dock timer: the mouse left the dock and the previews; close them unless it came back.
pub const TIMER_PREVIEW_HIDE: usize = 9;
/// Controller timer: take a snapshot of the window in front (for minimized-window previews).
pub const TIMER_SNAP: usize = 10;
/// Dock timer: check the clock, network, sound and battery (once a second).
pub const TIMER_STATUS: usize = 11;
/// Controller timer: OLED care (drift and dim), checked twice a second.
pub const TIMER_OLED: usize = 12;
/// The docks were busy (a menu open) when asked to match the displays: try again shortly.
pub const TIMER_SYNC: usize = 13;
/// Dock timer: the dock's return has waited long enough for the glass's first new picture.
pub const TIMER_REVEAL: usize = 14;
/// Dock timer: the slide away has finished (the glass can stop copying the screen).
pub const TIMER_STOW: usize = 15;
/// Dock timer: the mouse has rested on the clock or a tray icon long enough for its label.
pub const TIMER_TIP: usize = 16;
/// Dock timer: "the mouse left" came while the dock was busy (a slow app starting, a menu): check
/// again rather than lose it (the dock would stay as if the mouse were on it).
pub const TIMER_LEAVE: usize = 17;
/// Dock timer: a widget's list is open (several downloads): show it as it is now (once a second).
pub const TIMER_LIST: usize = 18;
/// Dock timer: look whether the Recycle Bin has gone from empty to full or back.
pub const TIMER_BIN: usize = 19;
/// Sent to a dock: files were recycled or the Recycle Bin was emptied (look at it again).
pub const WM_APP_BIN: u32 = WM_APP + 80;
/// Sent to a dock: a drag left it while it was busy (close the gap now).
pub const WM_APP_DROP_LEAVE: u32 = WM_APP + 81;
/// Dock timer: send again a widget frame that came while the dock was busy.
pub const TIMER_FRAME_RETRY: usize = 20;
/// Dock timer: try again to close the gap of a drag that left while the dock was busy.
pub const TIMER_DROP_LEAVE: usize = 21;
/// Dock timer: return bounced icons to the dock after their animation settles.
pub const TIMER_BOUNCE: usize = 22;
/// The Recycle Bin's picture, as an icon "path": BIN_ICON + "full" or "empty".
const BIN_ICON: &str = "::bin-";

fn bin_icon_key(full: bool) -> String {
    format!("{BIN_ICON}{}", if full { "full" } else { "empty" })
}

/// Steady blur's strength and colour boost, matched to Windows' own blur.
const STEADY_BLUR: f32 = 20.0;
const STEADY_VIVID: f32 = 1.25;
/// Acrylic's blur, stronger than glass.
const ACRYLIC_BLUR: f32 = 30.0;
/// The longest a return waits for the glass's first new picture.
const REVEAL_WAIT_MS: u32 = 80;

/// Sent to the controller window: re-check which displays should have a dock.
pub const WM_APP_SYNC_DOCKS: u32 = WM_APP + 2;
/// Sent to the controller window: tray icons changed.
pub const WM_APP_TRAY: u32 = WM_APP + 3;
/// A widget's parts are moving: drawn again each frame the screen shows until they settle.
pub const WM_APP_WIDGET_FRAME: u32 = WM_APP + 70;
/// The hidden controller window (see main.rs).
pub static CONTROLLER_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

thread_local! {
    /// Where each open window's app icon sits on screen, per dock: kept ready so Windows can be
    /// told at any moment (even mid-click, while a dock is busy) where a window minimizes to.
    static ICON_SPOTS: std::cell::RefCell<HashMap<isize, Vec<(isize, RECT)>>> = std::cell::RefCell::new(HashMap::new());
}

/// The dock icon a window minimizes into, if any dock shows its app.
pub fn icon_spot(hwnd: HWND) -> Option<RECT> {
    ICON_SPOTS.with(|s| s.borrow().values().flatten().find(|(h, _)| *h == hwnd.0 as isize).map(|(_, r)| *r))
}

/// Every dock window (one per display it's on).
pub fn dock_windows() -> Vec<HWND> {
    ICON_SPOTS.with(|s| s.borrow().keys().map(|h| HWND(*h as *mut _)).collect())
}

/// A dock went away: forget its icon spots.
pub fn forget_icon_spots(dock: HWND) {
    ICON_SPOTS.with(|s| s.borrow_mut().remove(&(dock.0 as isize)));
}

pub struct Display {
    pub hmon: HMONITOR,
    pub rect: RECT,
    pub primary: bool,
}

/// All connected displays, numbered left to right (then top to bottom).
pub fn list_displays() -> Vec<Display> {
    unsafe extern "system" fn cb(hmon: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lp.0 as *mut Vec<Display>) };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
            list.push(Display { hmon, rect: mi.rcMonitor, primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0 });
        }
        TRUE
    }
    let mut list: Vec<Display> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    list.sort_by_key(|d| (d.rect.left, d.rect.top));
    list
}

/// Which displays should have a dock, per the "display" setting.
pub fn wanted_displays(cfg: &Config, displays: &[Display]) -> Vec<HMONITOR> {
    let primary = displays.iter().find(|d| d.primary).or(displays.first()).map(|d| d.hmon);
    let setting = cfg.display.trim().to_lowercase();
    match setting.as_str() {
        "all" => displays.iter().map(|d| d.hmon).collect(),
        n => match n.parse::<usize>() {
            Ok(i) if i >= 1 && i <= displays.len() => vec![displays[i - 1].hmon],
            _ => primary.into_iter().collect(),
        },
    }
}


pub struct Item {
    key: String,
    name: String,
    launch: String,
    args: String,
    pin_index: Option<usize>,
    /// The Recycle Bin (at the dock's end), not an app.
    bin: bool,
    windows: Vec<HWND>,
    slot: ContainerVisual,
    sprite: SpriteVisual,
    sprite_rest: Vector3,
    bounce_until: Option<std::time::Instant>,
    bounce_window: Option<BounceWindow>,
    /// The running-app mark: a group of up to three dots or bars (`marks`), one per window.
    dot: ContainerVisual,
    marks: Vec<SpriteVisual>,
    /// How many windows the marks show now.
    mark_count: usize,
    fresh: bool,
    /// Live values the compositor reads every frame (see `bind_item`):
    /// R = resting centre x, C = magnified centre x, S = magnified scale,
    /// Y = top of the icon, Lift = extra scale while dragged, A = appear (0..1).
    props: CompositionPropertySet,
    r: f32,
    y: f32,
    lift: f32,
    appear: f32,
}

#[derive(Default, Clone)]
struct Layout {
    centers: Vec<f32>,
    scales: Vec<f32>,
    sep_x: Option<f32>,
    /// The line before the Recycle Bin.
    bin_sep_x: Option<f32>,
    /// Left edge of the status area (its own glass island, right of the apps).
    status_left: f32,
    left: f32,
    /// Right edge of the apps' plate.
    right: f32,
    /// Right edge of everything, the status island included.
    outer_right: f32,
    /// Each widget's left edge, in the order of `Dock::widgets`.
    widget_left: Vec<f32>,
    /// Left edge of everything (the apps' plate's left edge when there are no widgets left of it).
    outer_left: f32,
}

impl Layout {
    fn plate_edges(&self, joined: bool) -> (f32, f32) {
        if joined { (self.outer_left, self.outer_right) } else { (self.left, self.right) }
    }
}

/// Sizes in physical pixels for the current display scaling.
#[derive(Clone, Copy)]
struct Metrics {
    s: f32,
    base: f32,
    gap: f32,
    pad: f32,
    plate_h: f32,
    mag: f32,
    win_h: f32,
}

pub struct Dock {
    pub hwnd: HWND,
    cfg: Config,
    cfg_text: String,
    gfx: Gfx,
    scale: f32,
    win_w: f32,
    monitor: RECT,
    anims: Option<ImplicitAnimationCollection>,
    /// Fade-only animations for the label (it jumps straight to the icon under the mouse).
    label_anims: Option<ImplicitAnimationCollection>,
    /// Shared live values: H = hover amount (0 rest .. 1 magnified), L/R = resting plate
    /// edges, ML/MR = magnified plate edges, SR/SC = divider x at rest / magnified.
    g: Option<CompositionPropertySet>,
    /// Liquid glass's live copy of the screen behind the dock (only while that theme is on).
    liquid: Option<crate::liquid::Liquid>,
    /// Mica's blurred wallpaper, sized and placed like the display behind the dock window.
    mica: Option<ContainerVisual>,
    /// Acrylic's fine grain, as big as the dock window.
    grain: Option<CompositionSurfaceBrush>,
    h: f32,
    pl: f32,
    pr: f32,
    sr: f32,
    sep_visible: bool,
    plate: Option<ContainerVisual>,
    separator: Option<SpriteVisual>,
    label: Option<SpriteVisual>,
    label_surface: Option<CompositionDrawingSurface>,
    label_for: Option<String>,
    /// The status-area label the mouse is resting on, and since when (it shows after a wait).
    tip_wait: Option<(String, std::time::Instant)>,
    items: Vec<Item>,
    icon_cache: HashMap<String, CompositionDrawingSurface>,
    icon_cache_px: f32,
    /// Icon shape + tile colour the cache was drawn with.
    icon_cache_style: String,
    names: HashMap<String, String>,
    scanner: WindowScanner,
    hovering: bool,
    mouse: (f32, f32),
    layout: Layout,
    rest: Layout,
    hidden: bool,
    /// The last build of its visuals worked (see `usable`).
    built: bool,
    drag: Option<Drag>,
    folder_preview: Option<(usize, CompositionBrush)>,
    open_folder: Option<String>,
    /// Auto-hide: the dock has slid off-screen and only a thin strip at the edge listens for the mouse.
    tucked: bool,
    /// Tucked and the slide away has finished: nobody sees the glass any more.
    stowed: bool,
    /// A return (sliding back up, or showing again after full screen) waiting for the glass's
    /// first new picture: see `finish_reveal`.
    reveal_slide: bool,
    reveal_show: bool,
    /// OLED care: how far along its slow drift the dock is (one step every couple of minutes),
    /// when it last moved, and whether it's dimmed because you're away.
    oled_step: usize,
    oled_moved: std::time::Instant,
    oled_dim: bool,
    /// App windows from the last scan, for smart hide's "is a window in the way?" check.
    app_windows: Vec<HWND>,
    /// The display this dock lives on.
    pub hmon: HMONITOR,
    /// The window-preview popup (made the first time it's needed).
    pub preview: Option<Preview>,
    /// The app the mouse is resting on, waiting for its previews to appear.
    preview_wait: Option<String>,
    /// The app just clicked: no previews for it until the mouse leaves it (they would pop up
    /// over the window that was just minimized or brought back).
    preview_quiet: Option<String>,
    /// Clock, tray icons and network/sound/battery at the right end (when turned on).
    status: Option<StatusArea>,
    /// What's playing, on its own glass left of the apps (None: off, or nothing to show).
    /// The widgets on the dock (now playing, weather…), in order: left side, then right.
    widgets: Vec<crate::widgets::slot::WidgetSlot>,
    /// Numbers for new widget slots' live values.
    slot_seq: u32,
    /// A widget held down, and what the mouse is doing with it.
    widget_held: Option<Held>,
    /// Mouse wheel turned over a widget, short of a notch (touchpads send it in small bits).
    wheel_acc: i32,
    /// Frames in step with the screen while widgets' parts move (see `WM_APP_WIDGET_FRAME`).
    flow_frames: crate::frames::FrameClock,
    /// A widget is held, or gliding back after being let go: the window spans the whole screen
    /// width until then, so it isn't cut off past the dock's ends.
    widget_wide_until: Option<std::time::Instant>,
    sys: crate::status::State,
    /// Something being dragged in from Explorer, the desktop or Start.
    file_drop: Option<FileDrop>,
    /// The line before the Recycle Bin, where its glide has got to, and whether it shows.
    bin_separator: Option<SpriteVisual>,
    sr2: f32,
    sep2_visible: bool,
    /// The Recycle Bin's picture now: full or empty (None: not looked yet).
    bin_full: Option<bool>,
}

/// Something dragged in from outside, over the dock.
#[derive(Clone, Copy, Default)]
struct FileDrop {
    /// The pinned spot it would take (room is made there).
    gap: Option<usize>,
    /// Over the Recycle Bin: it would go there.
    bin: bool,
}

/// A left-button press on an icon. It becomes a drag once the mouse moves a few pixels.
#[derive(Clone, Copy)]
struct Drag {
    item: usize,
    start: (f32, f32),
    pos: (f32, f32),
    active: bool,
    /// Where in the pinned list the icon would land (None = not in the pinned area).
    target: Option<usize>,
    /// The icon under the centre of the drag, to group with on drop.
    group: Option<usize>,
    /// Dragged up and off the dock: dropping it unpins the app.
    remove: bool,
}

impl Dock {
    pub fn new(hwnd: HWND, gfx: Gfx, hmon: HMONITOR) -> Dock {
        let (cfg, cfg_text) = Config::load();
        let mut dock = Dock {
            hwnd,
            cfg,
            cfg_text,
            gfx,
            scale: 1.0,
            win_w: 0.0,
            monitor: RECT::default(),
            anims: None,
            label_anims: None,
            g: None,
            liquid: None,
            mica: None,
            grain: None,
            h: 0.0,
            pl: 0.0,
            pr: 0.0,
            sr: 0.0,
            sep_visible: false,
            plate: None,
            separator: None,
            label: None,
            label_surface: None,
            label_for: None,
            tip_wait: None,
            items: Vec::new(),
            icon_cache: HashMap::new(),
            icon_cache_px: 0.0,
            icon_cache_style: String::new(),
            names: HashMap::new(),
            scanner: WindowScanner::default(),
            hovering: false,
            mouse: (0.0, 0.0),
            layout: Layout::default(),
            rest: Layout::default(),
            hidden: false,
            built: false,
            drag: None,
            folder_preview: None,
            open_folder: None,
            tucked: false,
            stowed: false,
            reveal_slide: false,
            reveal_show: false,
            oled_step: 0,
            oled_moved: std::time::Instant::now(),
            oled_dim: false,
            app_windows: Vec::new(),
            hmon,
            preview: None,
            preview_wait: None,
            preview_quiet: None,
            status: None,
            widgets: Vec::new(),
            slot_seq: 0,
            widget_held: None,
            wheel_acc: 0,
            flow_frames: crate::frames::FrameClock::new(),
            widget_wide_until: None,
            sys: Default::default(),
            file_drop: None,
            bin_separator: None,
            sr2: 0.0,
            sep2_visible: false,
            bin_full: None,
        };
        config::write_help_file();
        dock.rebuild();
        dock
    }

    fn metrics(&self) -> Metrics {
        let s = self.scale;
        let base = (self.cfg.icon_size * s).round();
        let pad = (self.cfg.padding * s).round();
        let mag = self.cfg.magnification;
        let icon_px = (base * mag).ceil();
        let bounce_room = if self.cfg.bounces() {
            icon_px * crate::motion::BOUNCE_HEIGHT + crate::gfx::tile_spill(icon_px, self.cfg.effective_icon_style()) + 2.0 * s
        } else {
            0.0
        };
        Metrics {
            s,
            base,
            gap: (self.cfg.spacing * s).round(),
            pad,
            plate_h: base + pad * 2.0,
            mag,
            win_h: (pad + base * mag + (52.0 * s).max(bounce_room)).ceil(),
        }
    }

    // ---------------------------------------------------------------- setup

    /// Re-reads screen geometry and rebuilds every visual. Used at start-up and after
    /// settings, resolution or scaling changes.
    pub fn rebuild(&mut self) {
        crate::status::SECONDS.store(self.cfg.clock_seconds, std::sync::atomic::Ordering::Relaxed);
        crate::preview::set_title_style(self.cfg.preview_title_size, self.cfg.preview_title_bold);
        self.place_window();
        self.built = match self.build_scene() {
            Ok(()) => true,
            Err(e) => {
                crate::health::log(&format!("the dock couldn't be drawn: {}", e.message()));
                false
            }
        };
        self.refresh();
        unsafe {
            // The Recycle Bin's picture follows it filling and emptying (it's looked at now and then).
            if self.cfg.recycle_bin {
                SetTimer(self.hwnd, TIMER_BIN, 2000, None);
            } else {
                let _ = KillTimer(self.hwnd, TIMER_BIN);
            }
        }
        if self.cfg.auto_hide {
            // Show briefly after start-up or a settings change, then slide away.
            unsafe {
                SetTimer(self.hwnd, TIMER_AUTOHIDE, 1500, None);
            }
        }
    }

    fn place_window(&mut self) {
        unsafe {
            let mut mon = self.hmon;
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(mon, &mut mi).as_bool() {
                // Display went away; fall back to the main one until the docks are re-synced.
                mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
                let _ = GetMonitorInfoW(mon, &mut mi);
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            self.scale = dx as f32 / 96.0;
            self.monitor = mi.rcMonitor;
            let work = mi.rcWork;
            let m = self.metrics();
            let w = work.right - work.left;
            // The window reaches the bottom edge; the gap below the dock is part of it,
            // so in auto-hide mode the mouse can touch the very edge to bring the dock back.
            let h = (m.win_h + self.margin_px()) as i32;
            let y = work.bottom - h;
            self.win_w = w as f32;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, work.left, y, w, h, SWP_NOACTIVATE);
        }
    }

    fn build_scene(&mut self) -> Result<()> {
        let m = self.metrics();
        let c = self.gfx.compositor.clone();
        let root = self.gfx.root.clone();
        root.Children()?.RemoveAll()?;
        // Liquid glass and steady blur capture the screen behind the dock; the other looks
        // use Windows' blur.
        if self.self_blur() {
            if self.liquid.as_ref().is_some_and(|l| l.visible != self.cfg.show_in_recordings) {
                // "Show in recordings" changed: the old copy goes first (it shares the window).
                self.liquid = None;
            }
            if self.liquid.is_none() {
                self.liquid = crate::liquid::Liquid::new(&c, self.hwnd, m.s, self.cfg.show_in_recordings)
                    .inspect_err(|e| crate::health::log(&format!("liquid glass couldn't start: {}", e.message())))
                    .ok();
            }
            let look = self.cfg.glass();
            let (blur, vivid) = if look.liquid {
                (self.cfg.liquid_blur, self.cfg.liquid_vivid)
            } else if look.grain {
                (ACRYLIC_BLUR, STEADY_VIVID)
            } else {
                (STEADY_BLUR, STEADY_VIVID)
            };
            if let Some(l) = self.liquid.as_mut() {
                l.set_look(blur, vivid);
                l.redraw();
            }
        } else {
            self.liquid = None;
        }
        self.mica = if self.cfg.glass().mica { self.make_mica().inspect_err(|e| crate::health::log(&format!("mica couldn't start: {}", e.message()))).ok() } else { None };
        self.grain = if self.cfg.glass().grain { self.make_grain().ok() } else { None };
        self.items.clear();
        self.label_for = None;
        self.hovering = false;
        let icon_px = (m.base * m.mag).ceil();
        // Icons are drawn again when their look changes (the styles follow light or dark mode too).
        let (dark, accent) = crate::settings::icon_theme();
        let accent_key = if matches!(self.cfg.effective_icon_style(), IconStyle::Mono | IconStyle::Material) {
            [accent.r.to_bits(), accent.g.to_bits(), accent.b.to_bits()]
        } else {
            [0; 3]
        };
        let icon_style = format!("{}|{}|{}|{}|{dark}|{accent_key:?}", self.cfg.icon_shape.trim().to_lowercase(), self.cfg.icon_background.trim().to_lowercase(), self.cfg.icon_style.trim().to_lowercase(), self.cfg.icon_tint.trim().to_lowercase());
        if (icon_px - self.icon_cache_px).abs() > 0.5 || icon_style != self.icon_cache_style {
            self.icon_cache.clear();
            self.icon_cache_px = icon_px;
            self.icon_cache_style = icon_style;
        }
        let anims = self.gfx.implicit_animations(self.cfg.dock_ms())?;
        let label_anims = self.gfx.implicit_animations(self.cfg.dock_ms())?;
        for k in ["Offset", "Scale", "Size"] {
            let _ = label_anims.Remove(&HSTRING::from(k));
        }

        // Shared live values. Magnification is evaluated by the compositor every frame from
        // these, so it tracks the mouse exactly instead of restarting an animation per move.
        let g = c.CreatePropertySet()?;
        let mid = self.win_w / 2.0;
        self.status = None;
        self.widgets.clear();
        self.widget_held = None;
        crate::widgets::set_resize_held(false);
        for (k, v) in [("H", 0.0), ("L", mid), ("R", mid), ("ML", 0.0), ("MR", 0.0), ("SR", 0.0), ("SC", 0.0), ("SR2", 0.0), ("SC2", 0.0), ("TL", mid), ("TM", 0.0)] {
            g.InsertScalar(&HSTRING::from(k), v)?;
        }
        self.h = 0.0;
        self.pl = mid;
        self.pr = mid;
        self.sr = 0.0;
        self.sep_visible = false;
        self.sr2 = 0.0;
        self.sep2_visible = false;

        // Dock background ("plate"): blurred backdrop + tint + hairline border, rounded.
        let plate = self.glass()?;
        plate.SetOffset(v3(mid, m.win_h - m.plate_h, 0.0))?;
        plate.SetSize(v2(0.0, m.plate_h))?;
        let left = "(g.L + g.H * g.ML)";
        let right = "(g.R + g.H * g.MR)";
        bind(&c, &plate, "Offset", &format!("Vector3({left}, {}, 0)", m.win_h - m.plate_h), &[("g", &g)])?;
        bind(&c, &plate, "Size", &format!("Vector2({right} - {left}, {})", m.plate_h), &[("g", &g)])?;
        let border_col = self.cfg.glass().border;
        // The whole dock slides down/up as one piece for auto-hide.
        self.tucked = false;
        crate::widgets::set_dock_shown(self.hwnd.0 as isize, !self.hidden);
        if self.stowed {
            self.stowed = false;
            self.sync_liquid();
        }
        root.SetOffset(v3(0.0, 0.0, 0.0))?;
        root.SetImplicitAnimations(&anims)?;
        root.Children()?.InsertAtTop(&plate)?;

        let sep = c.CreateSpriteVisual()?;
        let sep_col = if self.cfg.glass().light { (0, 0, 0, 56) } else { (border_col.0, border_col.1, border_col.2, border_col.3.max(60)) };
        sep.SetBrush(&c.CreateColorBrushWithColor(color(sep_col))?)?;
        let sep_size = v2(m.s.max(1.0).round(), (m.base * 0.62).round());
        sep.SetSize(sep_size)?;
        sep.SetOpacity(0.0)?;
        let sep_y = (m.win_h - m.plate_h / 2.0 - sep_size.Y / 2.0).round();
        bind(&c, &sep, "Offset", &format!("Vector3(g.SR + g.H * g.SC - {}, {sep_y}, 0)", sep_size.X / 2.0), &[("g", &g)])?;
        sep.SetImplicitAnimations(&anims)?;
        root.Children()?.InsertAtTop(&sep)?;
        // The same line before the Recycle Bin.
        let sep2 = c.CreateSpriteVisual()?;
        sep2.SetBrush(&c.CreateColorBrushWithColor(color(sep_col))?)?;
        sep2.SetSize(sep_size)?;
        sep2.SetOpacity(0.0)?;
        bind(&c, &sep2, "Offset", &format!("Vector3(g.SR2 + g.H * g.SC2 - {}, {sep_y}, 0)", sep_size.X / 2.0), &[("g", &g)])?;
        sep2.SetImplicitAnimations(&anims)?;
        root.Children()?.InsertAtTop(&sep2)?;
        self.bin_separator = Some(sep2);

        let label_surface = self.gfx.new_surface(1.0, 1.0)?;
        let label = c.CreateSpriteVisual()?;
        label.SetBrush(&c.CreateSurfaceBrushWithSurface(&label_surface)?)?;
        label.SetOpacity(0.0)?;
        label.SetImplicitAnimations(&label_anims)?;
        if self.cfg.glass().liquid {
            // In liquid glass the name label is a drop of the same glass: it follows the label
            // as it moves and fades, and the label draws only its text on top.
            let drop = self.glass_r((13.0 * m.s).floor())?;
            for (prop, expr) in [("Offset", "l.Offset"), ("Size", "l.Size"), ("Opacity", "l.Opacity")] {
                let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from(expr))?;
                ex.SetReferenceParameter(&HSTRING::from("l"), &label)?;
                drop.StartAnimation(&HSTRING::from(prop), &ex)?;
            }
            root.Children()?.InsertAtTop(&drop)?;
        }
        root.Children()?.InsertAtTop(&label)?;

        self.plate = Some(plate);
        self.separator = Some(sep);
        self.label = Some(label);
        self.label_surface = Some(label_surface);
        self.anims = Some(anims);
        self.label_anims = Some(label_anims);
        self.g = Some(g);
        if self.cfg.status_area {
            let _ = self.make_status();
        }
        self.widgets_changed();
        Ok(())
    }

    /// Vertical positions: (top of a resting icon, running-dot diameter, running-dot top).
    fn rows(&self) -> (f32, f32, f32) {
        let m = self.metrics();
        let dot_d = (4.0 * m.s).round();
        let dot_y = (m.win_h - m.pad / 2.0 - dot_d / 2.0).round().min(m.win_h - dot_d);
        (m.win_h - m.pad - m.base, dot_d, dot_y)
    }

    /// Running apps are marked with a short bar instead of a dot.
    fn indicator_line(&self) -> bool {
        matches!(self.cfg.indicator_style.trim().to_lowercase().as_str(), "line" | "bar")
    }

    /// Running apps aren't marked at all.
    fn indicator_hidden(&self) -> bool {
        matches!(self.cfg.indicator_style.trim().to_lowercase().as_str(), "none" | "off" | "hidden")
    }

    fn icon_surface(&mut self, paths: &[String]) -> Option<CompositionDrawingSurface> {
        let px = self.icon_cache_px;
        for p in paths {
            if let Some(s) = self.icon_cache.get(p) {
                return Some(s.clone());
            }
            // Always the largest picture (256 px), shrunk with care when drawn: asked for an
            // odd size, Windows often stretches up a smaller one, which looks soft magnified.
            let request = if px > 0.0 { 256 } else { 32 };
            let loaded = match p.strip_prefix(BIN_ICON) {
                Some(state) => crate::filedrop::bin_icon(state == "full", request),
                None => apps::load_icon(p, request),
            };
            if let Some(image) = loaded {
                let appearance = crate::gfx::IconAppearance::from_config(&self.cfg);
                if let Ok(s) = appearance.surface(&self.gfx, &image, px) {
                    // Apps come and go all day: don't keep every icon ever seen.
                    if self.icon_cache.len() >= 96 {
                        self.icon_cache.clear();
                    }
                    self.icon_cache.insert(p.clone(), s.clone());
                    return Some(s);
                }
            }
        }
        self.gfx.placeholder_surface(px).ok()
    }

    fn folder_surface(&mut self, paths: &[String]) -> Option<CompositionDrawingSurface> {
        let (dark, accent) = crate::settings::icon_theme();
        let key = format!("folder:{dark}:{}:{}:{}:{paths:?}", accent.r.to_bits(), accent.g.to_bits(), accent.b.to_bits());
        if let Some(surface) = self.icon_cache.get(&key) { return Some(surface.clone()); }
        let pictures: Vec<_> = paths.iter().map(|path| apps::load_icon(path, 256)).collect();
        let appearance = crate::gfx::IconAppearance::from_config(&self.cfg);
        let surface = self.gfx.folder_surface(self.icon_cache_px, &pictures, appearance).ok()?;
        if self.icon_cache.len() >= 96 { self.icon_cache.clear(); }
        self.icon_cache.insert(key, surface.clone());
        Some(surface)
    }

    fn restore_folder_preview(&mut self) {
        if let Some((index, brush)) = self.folder_preview.take() {
            if let Some(item) = self.items.get(index) { let _ = item.sprite.SetBrush(&brush); }
        }
    }

    fn update_folder_preview(&mut self, drag: Drag) {
        if self.folder_preview.as_ref().map(|(i, _)| *i) == drag.group { return; }
        self.restore_folder_preview();
        let Some(target) = drag.group else { return };
        let Some(paths) = self.items.get(target).and_then(|item| item.pin_index)
            .and_then(|i| self.cfg.pinned.get(i))
            .zip(self.items.get(drag.item).and_then(|item| item.pin_index).and_then(|i| self.cfg.pinned.get(i)))
            .map(|(dest, source)| crate::folders::thumbnail_paths(dest, Some(source))) else { return };
        let Some(surface) = self.folder_surface(&paths) else { return };
        let Some(item) = self.items.get(target) else { return };
        if let (Ok(original), Ok(brush)) = (item.sprite.Brush(), self.gfx.compositor.CreateSurfaceBrushWithSurface(&surface)) {
            if item.sprite.SetBrush(&brush).is_ok() { self.folder_preview = Some((target, original)); }
        }
    }

    fn make_item(&mut self, spec: ItemSpec) -> Result<Item> {
        let m = self.metrics();
        let c = self.gfx.compositor.clone();
        let slot = c.CreateContainerVisual()?;
        slot.SetSize(v2(m.base, m.base))?;
        slot.SetCenterPoint(v3(m.base / 2.0, m.base, 0.0))?;
        let sprite = c.CreateSpriteVisual()?;
        sprite.SetSize(v2(m.base, m.base))?;
        let mut sprite_rest = v3(0.0, 0.0, 0.0);
        let folder_paths = spec.pin_index.and_then(|i| self.cfg.pinned.get(i))
            .filter(|p| crate::folders::is_folder(p))
            .map(|p| if self.open_folder.as_ref() == Some(&spec.key) { Vec::new() } else { crate::folders::thumbnail_paths(p, None) });
        let surface = match folder_paths {
            Some(paths) => self.folder_surface(&paths),
            None => self.icon_surface(&spec.icon_paths),
        };
        if let Some(surface) = surface {
            sprite.SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
            // A picture with a margin for its shadows (soft 3D) overhangs the icon's spot by it.
            let px = self.icon_cache_px;
            let size = surface.Size().map(|s| s.Width).unwrap_or(px);
            if px > 0.0 && size > px + 0.5 {
                let k = size / px;
                let over = m.base * (k - 1.0) / 2.0;
                sprite.SetSize(v2(m.base * k, m.base * k))?;
                sprite_rest = v3(-over, -over, 0.0);
            }
        }
        sprite.SetOffset(sprite_rest)?;
        slot.Children()?.InsertAtTop(&sprite)?;
        // The running-app mark: up to three dots (or bars), one per open window, centred under
        // the icon (see `layout_marks`). The group sits at the icon's centre line.
        let dot = c.CreateContainerVisual()?;
        // The usual white dot would vanish on light glass: dark there.
        let mut dot_col = parse_color(&self.cfg.indicator_color, (255, 255, 255, 224));
        if self.cfg.glass().light && dot_col.0 > 200 && dot_col.1 > 200 && dot_col.2 > 200 {
            dot_col = (0, 0, 0, 190);
        }
        let brush = c.CreateColorBrushWithColor(color(dot_col))?;
        let mut marks = Vec::with_capacity(3);
        for _ in 0..3 {
            let mark = c.CreateSpriteVisual()?;
            mark.SetBrush(&brush)?;
            mark.SetOpacity(0.0)?;
            dot.Children()?.InsertAtTop(&mark)?;
            marks.push(mark);
        }
        dot.SetOpacity(0.0)?;
        let label = self.label.clone().ok_or_else(|| Error::from(E_FAIL))?;
        let children = self.gfx.root.Children()?;
        children.InsertBelow(&slot, &label)?;
        children.InsertBelow(&dot, &label)?;

        // Position and size are formulas the compositor evaluates each frame.
        let (icon_y, dot_d, dot_y) = self.rows();
        let g = self.g.clone().ok_or_else(|| Error::from(E_FAIL))?;
        let props = c.CreatePropertySet()?;
        for (k, v) in [("R", self.win_w / 2.0), ("C", 0.0), ("S", 1.0), ("Y", icon_y), ("Lift", 0.0), ("A", 0.0)] {
            props.InsertScalar(&HSTRING::from(k), v)?;
        }
        // C: how far magnifying moves it from its resting centre R (so a change of layout glides, hovered or not).
        let x = "(p.R + g.H * p.C)";
        let k = "(p.A * (1 + g.H * (p.S - 1) + p.Lift))";
        let refs: [(&str, &CompositionPropertySet); 2] = [("p", &props), ("g", &g)];
        bind(&c, &slot, "Offset", &format!("Vector3({x} - {}, p.Y, 0)", m.base / 2.0), &refs)?;
        bind(&c, &slot, "Scale", &format!("Vector3({k}, {k}, 1)"), &refs)?;
        bind(&c, &dot, "Offset", &format!("Vector3({x}, {}, 0)", dot_y + (dot_d / 2.0).round()), &refs)?;
        Ok(Item {
            props,
            r: f32::NAN,
            y: icon_y,
            lift: 0.0,
            appear: 0.0,
            key: spec.key,
            name: spec.name,
            launch: spec.launch,
            args: spec.args,
            pin_index: spec.pin_index,
            bin: spec.bin,
            windows: Vec::new(),
            slot,
            sprite,
            sprite_rest,
            bounce_until: None,
            bounce_window: None,
            dot,
            marks,
            mark_count: 0,
            fresh: true,
        })
    }

    /// Shows `n` open windows under an item: one dot (or bar) per window up to three; with
    /// more, the third one stretches into a dash ("• • ━"), for "and more".
    fn layout_marks(&self, item: &mut Item, n: usize) {
        let n = if self.indicator_hidden() { 0 } else { n };
        if n == item.mark_count {
            return;
        }
        item.mark_count = n;
        let s = self.metrics().s;
        let line = self.indicator_line();
        let d = (4.0 * s).round();
        let shown = n.min(3);
        // Each mark's size: dots are round; bars share a fixed overall length.
        let (h, gap) = if line { ((3.0 * s).round().max(2.0), (3.0 * s).round()) } else { (d, (3.0 * s).round()) };
        let unit = if line {
            match shown {
                1 => (16.0 * s).round(),
                2 => (9.0 * s).round(),
                _ => (7.0 * s).round(),
            }
        } else {
            d
        };
        let widths: Vec<f32> = (0..shown).map(|i| if n > 3 && i == 2 { unit * 2.5 } else { unit }).collect();
        let total = widths.iter().sum::<f32>() + gap * shown.saturating_sub(1) as f32;
        let mut x = -(total / 2.0).round();
        let c = &self.gfx.compositor;
        for (i, mark) in item.marks.iter().enumerate() {
            if i >= shown {
                let _ = mark.SetOpacity(0.0);
                continue;
            }
            let w = widths[i];
            let r = v2(h / 2.0, h / 2.0);
            let _ = mark.SetSize(v2(w, h));
            let _ = mark.SetOffset(v3(x, -(h / 2.0).round(), 0.0));
            if let Ok(clip) = c.CreateRectangleClipWithSidesAndRadius(0.0, 0.0, w, h, r, r, r, r) {
                let _ = mark.SetClip(&clip);
            }
            let _ = mark.SetOpacity(1.0);
            x += w + gap;
        }
    }

    // ---------------------------------------------------------------- app tracking

    /// Re-scans open windows and updates which apps are shown and which are running.
    pub fn refresh(&mut self) {
        if self.drag.is_some() {
            // Don't reshuffle icons under the user's mouse; try again shortly.
            unsafe {
                SetTimer(self.hwnd, TIMER_REFRESH, 300, None);
            }
            return;
        }
        let mut wins = self.scanner.scan();
        self.app_windows = wins.iter().map(|w| w.hwnd).collect();
        crate::snapshot::keep_only(&self.app_windows);
        crate::minanim::forget_gone();
        if self.cfg.only_this_display_apps && self.cfg.display.trim().eq_ignore_ascii_case("all") {
            let me = self.hmon;
            wins.retain(|w| unsafe { MonitorFromWindow(w.hwnd, MONITOR_DEFAULTTONEAREST) } == me);
        }
        let mut specs: Vec<ItemSpec> = self
            .cfg
            .pinned
            .iter()
            .enumerate()
            .map(|(i, p)| ItemSpec::pinned(i, p))
            .collect();
        // The same app pinned twice still needs two distinct icons.
        let mut seen: HashMap<String, usize> = HashMap::new();
        for s in &mut specs {
            let n = seen.entry(s.key.clone()).or_insert(0);
            if *n > 0 {
                s.key = format!("{}#{n}", s.key);
            }
            *n += 1;
        }
        let mut win_lists: Vec<Vec<HWND>> = vec![Vec::new(); specs.len()];
        let mut extra: Vec<(String, WinInfo)> = Vec::new();
        let mut extra_windows: HashMap<String, Vec<HWND>> = HashMap::new();
        for w in &wins {
            if let Some(i) = specs.iter().position(|s| target_matches(&s.target, w)) {
                win_lists[i].push(w.hwnd);
                continue;
            }
            if !self.cfg.show_running_apps {
                continue;
            }
            let key = format!("run:{}", w.aumid.clone().unwrap_or_else(|| w.exe.clone()));
            if !extra_windows.contains_key(&key) {
                extra.push((key.clone(), w.clone()));
            }
            extra_windows.entry(key).or_default().push(w.hwnd);
        }
        // Keep the existing order of running apps; newcomers go to the end.
        let prev_order: Vec<String> = self.items.iter().filter(|i| i.pin_index.is_none()).map(|i| i.key.clone()).collect();
        extra.sort_by_key(|(k, _)| prev_order.iter().position(|p| p == k).unwrap_or(usize::MAX));
        for (key, w) in extra {
            let spec = self.running_spec(key, &w);
            specs.push(spec);
        }
        for (k, list) in extra_windows {
            if let Some(i) = specs.iter().position(|s| s.key == k) {
                if win_lists.len() <= i {
                    win_lists.resize(i + 1, Vec::new());
                }
                win_lists[i] = list;
            }
        }
        let bin_now = self.cfg.recycle_bin.then(|| crate::filedrop::bin_full().unwrap_or(false));
        if let Some(full) = bin_now {
            specs.push(ItemSpec {
                key: "bin".into(),
                name: "Recycle Bin".into(),
                launch: crate::filedrop::BIN_PATH.into(),
                args: String::new(),
                icon_paths: vec![bin_icon_key(full)],
                target: Target::default(),
                pin_index: None,
                bin: true,
            });
        }
        win_lists.resize(specs.len(), Vec::new());

        let mut old: HashMap<String, Item> = self.items.drain(..).map(|i| (i.key.clone(), i)).collect();
        let mut items = Vec::with_capacity(specs.len());
        for (spec, windows) in specs.into_iter().zip(win_lists) {
            let item = match old.remove(&spec.key) {
                Some(mut it) => {
                    if let Some(paths) = spec.pin_index.and_then(|i| self.cfg.pinned.get(i))
                        .filter(|p| crate::folders::is_folder(p))
                        .map(|p| if self.open_folder.as_ref() == Some(&spec.key) { Vec::new() } else { crate::folders::thumbnail_paths(p, None) }) {
                        if let Some(surface) = self.folder_surface(&paths) {
                            if let Ok(brush) = self.gfx.compositor.CreateSurfaceBrushWithSurface(&surface) {
                                let _ = it.sprite.SetBrush(&brush);
                            }
                        }
                    }
                    it.pin_index = spec.pin_index;
                    it.name = spec.name;
                    it
                }
                None => match self.make_item(spec) {
                    Ok(it) => it,
                    Err(_) => continue,
                },
            };
            let mut item = item;
            item.windows = windows;
            let open = item.windows.len();
            self.layout_marks(&mut item, open);
            let _ = item.dot.SetOpacity(if item.windows.is_empty() || self.indicator_hidden() { 0.0 } else { 1.0 });
            items.push(item);
        }
        if let Ok(children) = self.gfx.root.Children() {
            for (_, gone) in old {
                let _ = children.Remove(&gone.slot);
                let _ = children.Remove(&gone.dot);
            }
        }
        self.items = items;
        match bin_now {
            Some(full) => self.show_bin_state(full),
            None => self.bin_full = None,
        }
        self.rest = self.compute(None);
        let mouse = self.hovering.then_some(self.mouse.0);
        self.apply(mouse);
        if self.hovering {
            self.update_label();
            self.set_hover_region();
        } else {
            self.set_rest_region();
        }
        self.update_fullscreen();
        self.update_smart_hide();
        self.sync_preview();
        self.publish_icon_spots();
    }

    /// Records where each open window's icon sits (see icon_spot).
    fn publish_icon_spots(&self) {
        let spots: Vec<(isize, RECT)> = self
            .items
            .iter()
            .flat_map(|it| it.windows.iter())
            .filter_map(|&w| self.icon_rect_for(w).map(|r| (w.0 as isize, r)))
            .collect();
        ICON_SPOTS.with(|s| s.borrow_mut().insert(self.hwnd.0 as isize, spots));
    }

    fn running_spec(&mut self, key: String, w: &WinInfo) -> ItemSpec {
        let shell_path = w.aumid_raw.as_ref().map(|a| format!("{APPS_FOLDER}{a}"));
        let launch = if w.packaged { shell_path.clone().unwrap_or_default() } else { w.exe_raw.clone() };
        let name = self
            .names
            .entry(key.clone())
            .or_insert_with(|| {
                if w.packaged {
                    shell_path.as_deref().and_then(apps::shell_display_name).unwrap_or_else(|| apps::friendly_name(&w.exe_raw))
                } else {
                    apps::friendly_name(&w.exe_raw)
                }
            })
            .clone();
        let mut icon_paths = Vec::new();
        if w.packaged {
            icon_paths.extend(shell_path);
        }
        icon_paths.push(w.exe_raw.clone());
        ItemSpec {
            key,
            name,
            launch,
            args: String::new(),
            icon_paths,
            target: Target { exe: Some(w.exe.clone()), aumid: w.aumid.clone(), exe_name: Some(apps::file_name(&w.exe)) },
            pin_index: None,
            bin: false,
        }
    }

    /// Meant to be on screen, but Windows is hiding ("cloaking") the window: it counts as shown,
    /// yet nothing of it appears.
    pub fn cloaked(&self) -> bool {
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
        let mut cloaked = 0u32;
        unsafe {
            !self.hidden
                && IsWindowVisible(self.hwnd).as_bool()
                && DwmGetWindowAttribute(self.hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok()
                && cloaked != 0
        }
    }

    /// Its visuals were built (it isn't a blank window that Windows wouldn't let it draw in).
    pub fn usable(&self) -> bool {
        self.built
    }

    fn update_fullscreen(&mut self) {
        let hide = self.cfg.hide_in_fullscreen && apps::foreground_is_fullscreen(self.monitor);
        if hide != self.hidden {
            self.hidden = hide;
            // Widgets reading things in the background pause when no dock is showing.
            crate::widgets::set_dock_shown(self.hwnd.0 as isize, !hide && !self.tucked);
            // Liquid glass starts copying the screen again before the dock shows, and the dock
            // waits for its first new picture (see `finish_reveal`).
            self.sync_liquid();
            if hide {
                self.reveal_show = false;
                for item in &mut self.items {
                    item.end_bounce();
                }
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
            } else if self.liquid.as_ref().is_some_and(|l| l.stale()) {
                self.reveal_show = true;
                unsafe {
                    SetTimer(self.hwnd, TIMER_REVEAL, REVEAL_WAIT_MS, None);
                }
            } else {
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                }
            }
        }
    }

    // ---------------------------------------------------------------- layout

    /// The on-screen order: item indices, with `None` for the divider between pinned and
    /// running apps. While dragging, the dragged icon is moved to where it would land.
    fn display_order(&self) -> Vec<Slot> {
        let drag = self.drag.filter(|d| d.active && d.item < self.items.len());
        let mut pinned: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].pin_index.is_some()).collect();
        let mut running: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].pin_index.is_none() && !self.items[i].bin).collect();
        let bin = self.items.iter().position(|it| it.bin);
        if let Some(d) = drag {
            let was_pinned = self.items[d.item].pin_index.is_some();
            match d.target {
                Some(k) if !d.remove => {
                    pinned.retain(|&i| i != d.item);
                    running.retain(|&i| i != d.item);
                    pinned.insert(k.min(pinned.len()), d.item);
                }
                _ if was_pinned && d.group.is_none() => pinned.retain(|&i| i != d.item),
                _ => {}
            }
        }
        let gap = self.file_drop.and_then(|f| f.gap);
        crate::filedrop::arrange(pinned, running, bin, gap)
    }

    /// The dock corners' radius in pixels: at most half the dock's height (a pill).
    fn corner_px(&self, m: &Metrics) -> f32 {
        (self.cfg.corner_radius * m.s).min(m.plate_h / 2.0)
    }

    /// Room at each end of the apps: the padding, or more when the corners are so round that
    /// the first and last icons would poke out of them.
    fn side_pad(&self, m: &Metrics) -> f32 {
        let r = self.corner_px(m);
        // How round the icons' own corners are, as a share of their size.
        let own = match IconShape::from_setting(&self.cfg.icon_shape) {
            IconShape::Circle => 0.5,
            IconShape::Squircle | IconShape::Rounded => 0.225,
            IconShape::Hexagon => 0.25,
            _ => 0.1,
        };
        let ri = own * m.base;
        // The icon's corner circle must sit inside the dock's, with a little air between.
        let dy = r - m.pad - ri;
        if dy <= 0.0 {
            return m.pad;
        }
        let room = (r - ri - 2.0 * m.s).max(0.0);
        let px = r - ri - (room * room - dy * dy).max(0.0).sqrt();
        m.pad.max(px.ceil())
    }

    /// Positions every icon. With a mouse x, icons near it grow (macOS-style) and the
    /// row widens around the cursor so the icon under it stays put.
    fn compute(&self, mouse: Option<f32>) -> Layout {
        let m = self.metrics();
        let sep_w = (m.s * 2.0).round();
        let kinds = self.display_order();
        let n = kinds.len();
        let rest_w: Vec<f32> = kinds.iter().map(|k| if matches!(k, Slot::Item(_) | Slot::Gap) { m.base } else { sep_w }).collect();
        let total_rest = rest_w.iter().sum::<f32>() + m.gap * (n.saturating_sub(1)) as f32;
        // The status area (clock, tray) follows the apps at the right end.
        // The apps stay centred on the screen; the status island sits to their right
        // (shifted left only if it wouldn't fit).
        let extra = self.status_width();
        let pill_gap = crate::widgets::px(self.cfg.pill_spacing, m.s);
        let status_gap = if extra > 0.0 { pill_gap } else { 0.0 };
        let side = self.side_pad(&m);
        // The widgets, on their own glass each side of the apps. Everything stays centred;
        // what doesn't fit slides along, then gets narrower, then is left out (`widgets::fit`).
        let strip_items = |strip: crate::widgets::Strip| -> Vec<crate::widgets::StripItem> {
            self.widgets
                .iter()
                .filter(|w| w.strip == strip)
                .map(|w| crate::widgets::StripItem { id: w.widget.id(), want: w.state.w, min: w.state.w })
                .collect()
        };
        let (placed_l, placed_r, shift) = crate::widgets::fit(
            &strip_items(crate::widgets::Strip::Left),
            &strip_items(crate::widgets::Strip::Right),
            total_rest.max(m.base) + 2.0 * side,
            extra,
            pill_gap,
            self.win_w - 2.0 * m.pad,
        );
        let x0 = ((self.win_w - total_rest.max(m.base)) / 2.0 + shift).round();
        let left_w: f32 = placed_l.iter().map(|p| p.w + pill_gap).sum();
        let right_w: f32 = placed_r.iter().map(|p| p.w + pill_gap).sum();
        let mut rest_start = Vec::with_capacity(n);
        let mut x = 0.0;
        for w in &rest_w {
            rest_start.push(x);
            x += w + m.gap;
        }
        let range = self.cfg.magnify_range * (m.base + m.gap);
        // Past the last app (over the clock and tray) the magnification dies away quickly,
        // so the last icon doesn't grow while you're using the tray.
        let apps_end = x0 + total_rest;
        // (Likewise before the first app, over the widgets there.)
        let mouse_mag = mouse.map(|mx| {
            if (extra > 0.0 || right_w > 0.0) && mx > apps_end {
                mx + 4.0 * (mx - apps_end)
            } else if left_w > 0.0 && mx < x0 {
                mx - 4.0 * (x0 - mx)
            } else {
                mx
            }
        });
        let scales: Vec<f32> = kinds
            .iter()
            .enumerate()
            .map(|(i, k)| match (k, mouse_mag) {
                (Slot::Item(_) | Slot::Gap, Some(mx)) => {
                    let t = ((mx - (x0 + rest_start[i] + m.base / 2.0)).abs() / range).min(1.0);
                    1.0 + (m.mag - 1.0) * (0.5 + 0.5 * (std::f32::consts::PI * t).cos())
                }
                _ => 1.0,
            })
            .collect();
        let mag_w: Vec<f32> = rest_w.iter().zip(&scales).map(|(w, s)| w * s).collect();
        let mut mag_start = Vec::with_capacity(n);
        let mut x = 0.0;
        for w in &mag_w {
            mag_start.push(x);
            x += w + m.gap;
        }
        let total_mag = mag_w.iter().sum::<f32>() + m.gap * (n.saturating_sub(1)) as f32;
        let x0m = match mouse {
            None => x0,
            Some(mx) => {
                let u = mx - x0;
                let mapped = if n == 0 || u <= 0.0 {
                    u
                } else if u >= total_rest {
                    total_mag + (u - total_rest)
                } else {
                    let i = (0..n).rev().find(|&i| rest_start[i] <= u).unwrap_or(0);
                    mag_start[i] + (u - rest_start[i]) * (mag_w[i] + m.gap) / (rest_w[i] + m.gap)
                };
                mx - mapped
            }
        };
        let plate_right = x0m + total_mag.max(m.base) + side;
        // Left widgets grow leftward from the plate, right ones rightward; a widget left out
        // (no room) has no place (NaN).
        let widget_left = self
            .widgets
            .iter()
            .map(|w| {
                let id = w.widget.id();
                match w.strip {
                    crate::widgets::Strip::Left => placed_l.iter().find(|p| p.id == id).map(|p| x0m - side - p.x - p.w),
                    crate::widgets::Strip::Right => placed_r.iter().find(|p| p.id == id).map(|p| plate_right + p.x),
                }
                .unwrap_or(f32::NAN)
            })
            .collect();
        let mut layout = Layout {
            left: x0m - side,
            right: plate_right,
            outer_right: plate_right + right_w + status_gap + extra,
            centers: vec![self.drag.map_or(0.0, |d| d.pos.0); self.items.len()],
            scales: vec![1.0; self.items.len()],
            sep_x: None,
            bin_sep_x: None,
            status_left: plate_right + right_w + status_gap,
            widget_left,
            outer_left: x0m - side - left_w,
        };
        for (i, k) in kinds.iter().enumerate() {
            let center = x0m + mag_start[i] + mag_w[i] / 2.0;
            match k {
                Slot::Item(item) => {
                    layout.centers[*item] = center;
                    layout.scales[*item] = scales[i];
                }
                Slot::Divider => layout.sep_x = Some(center),
                Slot::BinDivider => layout.bin_sep_x = Some(center),
                Slot::Gap => {}
            }
        }
        layout
    }

    /// Feeds the layout to the compositor. Resting positions glide when they change (apps
    /// opening, reordering); magnified positions are written directly on every mouse move and
    /// blended in by the hover amount H, which itself glides once on enter and once on leave.
    fn apply(&mut self, mouse: Option<f32>) {
        let l = self.compute(mouse);
        let rest = if mouse.is_some() { self.compute(None) } else { l.clone() };
        let m = self.metrics();
        let (icon_y, _, _) = self.rows();
        let Some(g) = self.g.clone() else { return };
        let c = self.gfx.compositor.clone();
        // Resizing a widget: everything follows the mouse exactly (see `glide`).
        let dur = self.cfg.dock_ms();
        let anims = self.anims.clone();
        let drag = self.drag.filter(|d| d.active);
        let previewing_folder = self.folder_preview.is_some();
        let bin_target = self.file_drop.is_some_and(|f| f.bin);

        // The magnification swells in and out gently (an even ease, a bit longer than the other
        // animations): coming onto the dock from above or below, straight onto an icon, it
        // would otherwise jump to full size at once.
        if dur > 0 && (self.h - if mouse.is_some() { 1.0 } else { 0.0 }).abs() >= 0.01 {
            let on = mouse.is_some();
            let swell = if on { (dur as f32 * 2.0).clamp(160.0, 900.0) } else { (dur as f32 * 1.6).clamp(140.0, 700.0) } as u32;
            let curve = if on { ((0.3, 0.0), (0.2, 1.0)) } else { ((0.4, 0.0), (0.3, 1.0)) };
            glide_eased(&c, &g, "H", &mut self.h, if on { 1.0 } else { 0.0 }, swell, curve);
        } else {
            glide(&c, &g, "H", &mut self.h, if mouse.is_some() { 1.0 } else { 0.0 }, dur);
        }

        for (i, it) in self.items.iter_mut().enumerate() {
            let p = &it.props;
            if let Some(d) = drag.filter(|d| d.item == i) {
                // The folder preview already contains the dragged icon. Hide the separate
                // ghost so it doesn't obscure the folder artwork under the pointer.
                snap(p, "R", &mut it.r, d.pos.0);
                set(p, "C", 0.0);
                snap(p, "Y", &mut it.y, (d.pos.1 - m.base / 2.0).clamp(0.0, icon_y));
                snap(p, "Lift", &mut it.lift, 0.08);
                let _ = it.slot.SetOpacity(if previewing_folder { 0.0 } else if d.remove { 0.4 } else { 1.0 });
                continue;
            }
            if it.fresh {
                // New icon: appear in place, growing from nothing.
                it.fresh = false;
                snap(p, "R", &mut it.r, rest.centers[i]);
                set(p, "C", l.centers[i] - rest.centers[i]);
                glide(&c, p, "A", &mut it.appear, 1.0, dur);
                if let Some(a) = &anims {
                    let _ = it.slot.SetImplicitAnimations(a);
                    let _ = it.dot.SetImplicitAnimations(a);
                }
            } else {
                glide(&c, p, "R", &mut it.r, rest.centers[i], dur);
            }
            if mouse.is_some() {
                set(p, "C", l.centers[i] - rest.centers[i]);
                set(p, "S", l.scales[i]);
            }
            glide(&c, p, "Y", &mut it.y, icon_y, dur);
            // Files held over the Recycle Bin: it rises a little to take them.
            let lift = if it.bin && bin_target || drag.is_some_and(|d| d.group == Some(i)) { 0.12 } else { 0.0 };
            glide(&c, p, "Lift", &mut it.lift, lift, dur);
        }

        let lines = [
            (self.separator.clone(), l.sep_x, rest.sep_x, "SR", "SC", &mut self.sr, &mut self.sep_visible),
            (self.bin_separator.clone(), l.bin_sep_x, rest.bin_sep_x, "SR2", "SC2", &mut self.sr2, &mut self.sep2_visible),
        ];
        for (sep, at, rest_at, r_name, c_name, sr, visible) in lines {
            let Some(sep) = sep else { continue };
            match (at, rest_at) {
                (Some(x), Some(rx)) => {
                    if *visible {
                        glide(&c, &g, r_name, sr, rx, dur);
                    } else {
                        snap(&g, r_name, sr, rx);
                    }
                    if mouse.is_some() || !*visible {
                        set(&g, c_name, x - rx);
                    }
                    *visible = true;
                    let _ = sep.SetOpacity(1.0);
                }
                _ => {
                    *visible = false;
                    let _ = sep.SetOpacity(0.0);
                }
            }
        }

        let joined = self.cfg.pill_spacing == 0.0;
        // In the joined layout, the section edges and the shared plate settle on the same curve.
        let glide_section = if joined { glide_firm } else { glide };
        for (i, w) in self.widgets.iter_mut().enumerate() {
            let (Some(&rest_l), Some(&mag_l)) = (rest.widget_left.get(i), l.widget_left.get(i)) else { continue };
            // No room for it on the screen: hidden until there is.
            let room = !rest_l.is_nan();
            let moving = matches!(self.widget_held, Some(Held::Move { n, .. }) if n == w.n);
            let _ = w.island.SetIsVisible(room && !(joined && moving));
            let _ = w.sprite.SetIsVisible(room);
            let _ = w.ghost.SetIsVisible(room);
            if !room {
                continue;
            }
            if joined {
                let inner_right = w.strip == crate::widgets::Strip::Left;
                set(&g, &format!("W{}J", w.n), if inner_right { 1.0 } else { 0.0 });
            }
            if w.rest_l.is_nan() {
                snap(&g, &w.left_name(), &mut w.rest_l, rest_l.round());
            } else {
                glide_section(&c, &g, &w.left_name(), &mut w.rest_l, rest_l.round(), dur);
            }
            if mouse.is_some() {
                set(&g, &w.mag_name(), mag_l - rest_l.round());
            }
        }
        self.pin_moving();
        if let Some(st) = self.status.as_mut() {
            if st.tl.is_nan() {
                snap(&g, "TL", &mut st.tl, rest.status_left.round());
            } else {
                glide_section(&c, &g, "TL", &mut st.tl, rest.status_left.round(), dur);
            }
            if mouse.is_some() {
                set(&g, "TM", l.status_left - rest.status_left.round());
            }
        }
        let (left, right) = rest.plate_edges(joined);
        glide_firm(&c, &g, "L", &mut self.pl, left.round(), dur);
        glide_firm(&c, &g, "R", &mut self.pr, right.round(), dur);
        if mouse.is_some() {
            let (mag_left, mag_right) = l.plate_edges(joined);
            set(&g, "ML", mag_left - left.round());
            set(&g, "MR", mag_right - right.round());
        }
        self.layout = l;
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let m = self.metrics();
        let l = &self.layout;
        (0..self.items.len()).find(|&i| {
            let (c, s) = (l.centers[i], l.scales[i]);
            (x - c).abs() <= m.base * s / 2.0 + m.gap / 2.0 && y >= m.win_h - m.pad - m.base * s - m.gap
        })
    }

    fn update_label(&mut self) {
        let Some(label) = self.label.clone() else { return };
        // The previews show the app's windows with their titles, so the name label steps aside.
        let m = self.metrics();
        // A panel or menu opened from the dock (calendar, hidden icons, a tray icon's menu…) is what you're
        // looking at now: no labels behind it.
        let panel_open = crate::calendar::is_open() || crate::overflow::is_open() || crate::quick::is_open() || crate::menu::is_open();
        let busy = matches!(self.widget_held, Some(Held::Move { .. } | Held::Resize { .. }));
        let active = self.hovering && !self.preview_visible() && !panel_open && !busy;
        // (identity, text, centre x, top of what it labels)
        let target = if !active {
            None
        } else if let Some(i) = self.hit(self.mouse.0, self.mouse.1).filter(|_| self.cfg.show_labels) {
            let it = &self.items[i];
            // On one line with the widgets' and clock's labels, unless the icon is magnified above it.
            let icon_top = m.win_h - m.pad - m.base * self.layout.scales[i];
            Some((it.key.clone(), it.name.clone(), self.layout.centers[i], icon_top.min(m.win_h - m.plate_h + 4.0 * m.s)))
        } else if let Some((i, Some(z))) = self.widget_at(self.mouse.0, self.mouse.1) {
            self.widget_tip(i, z).map(|(key, tip, cx)| (key, tip, cx, m.win_h - m.plate_h + 4.0 * m.s))
        } else if let Some(z) = self.status_zone(self.mouse.0, self.mouse.1) {
            let tip = self.zone_tip(z);
            (!tip.is_empty()).then(|| (format!("status:{z}:{tip}"), tip, self.zone_center(z), m.win_h - m.plate_h + 4.0 * m.s))
        } else {
            None
        };
        let Some((key, text, cx, top)) = target else {
            self.tip_wait = None;
            let _ = label.SetOpacity(0.0);
            return;
        };
        // The clock's and tray icons' labels wait until the mouse rests there (once one is
        // showing, moving to the next one shows its label straight away, like the taskbar's).
        if key.starts_with("status:") {
            let showing = self.label_for.as_ref().is_some_and(|k| k.starts_with("status:")) && label.Opacity().unwrap_or(0.0) > 0.01;
            let delay = self.cfg.tip_delay_ms;
            if !showing && delay > 0 {
                // Waiting on the icon, not its text (a volume change mustn't restart the wait).
                let zone = key.splitn(3, ':').take(2).collect::<Vec<_>>().join(":");
                let waited = self.tip_wait.as_ref().filter(|(k, _)| *k == zone).map(|(_, t)| t.elapsed().as_millis() as u32);
                match waited {
                    Some(ms) if ms + 10 >= delay => {}
                    Some(ms) => {
                        unsafe {
                            SetTimer(self.hwnd, TIMER_TIP, delay - ms, None);
                        }
                        return;
                    }
                    None => {
                        self.tip_wait = Some((zone, std::time::Instant::now()));
                        let _ = label.SetOpacity(0.0);
                        unsafe {
                            SetTimer(self.hwnd, TIMER_TIP, delay, None);
                        }
                        return;
                    }
                }
            }
        } else {
            self.tip_wait = None;
        }
        if self.label_for.as_ref() != Some(&key) {
            let first_show = self.label_for.is_none() || label.Opacity().unwrap_or(0.0) < 0.01;
            if let Some(surface) = &self.label_surface {
                if let Ok((w, h)) = self.gfx.draw_label(surface, &text, m.s, self.cfg.glass().liquid) {
                    let _ = label.SetSize(v2(w, h));
                }
            }
            self.label_for = Some(key);
            if first_show {
                // Appear in place rather than sliding in from the previous position.
                let _ = label.SetImplicitAnimations(None::<&ImplicitAnimationCollection>);
                self.position_label(cx, top);
                if let Some(a) = &self.label_anims {
                    let _ = label.SetImplicitAnimations(a);
                }
                let _ = label.SetOpacity(1.0);
                return;
            }
        }
        self.position_label(cx, top);
        let _ = label.SetOpacity(1.0);
    }

    /// The wait for a status-area label is over.
    pub fn on_tip_timer(&mut self) {
        self.update_label();
    }

    /// Puts the label centred above `cx`, ending a little above `top`.
    fn position_label(&self, cx: f32, top: f32) {
        let Some(label) = &self.label else { return };
        let m = self.metrics();
        let sz = label.Size().unwrap_or_default();
        let x = (cx - sz.X / 2.0).clamp(0.0, (self.win_w - sz.X).max(0.0)).round();
        let y = (top - 8.0 * m.s - sz.Y).max(0.0).round();
        let _ = label.SetOffset(v3(x, y, 0.0));
        // Labels show only while the mouse is on the dock: make room for this one.
        if !self.tucked {
            self.set_hover_region_with(Some((x - 2.0, x + sz.X + 2.0)));
        }
    }

    // ---------------------------------------------------------------- input regions

    fn margin_px(&self) -> f32 {
        (self.cfg.bottom_margin * self.scale).round()
    }

    /// At rest only the dock background takes mouse clicks; everything around it is click-through.
    /// With auto-hide, the gap below the dock is included; when hidden, only a thin strip
    /// along the bottom edge remains, to catch the mouse.
    /// The region is a plain rectangle: Windows cuts a window's region with hard, stepped edges,
    /// so a rounded one would chop the glass's smooth corners. (Only the few clear pixels in each
    /// corner take clicks they otherwise wouldn't.)
    fn set_rest_region(&self) {
        let m = self.metrics();
        let l = &self.rest;
        let bottom = (m.win_h + self.margin_px()) as i32;
        // A few pixels of room around the glass: its outline sits on its very edge, and a region
        // cut exactly there shaves the line off (only the rounded corners would be left). The
        // room follows the dock's small burn-in drift (OLED care), which moves the glass.
        let pad = (2.0 * m.s).ceil();
        let drift = self.rest_offset();
        let top = (m.win_h - m.plate_h - pad + drift.Y).max(0.0) as i32;
        let (left, right) = if self.widget_wide() { (0, self.win_w as i32) } else { ((l.outer_left - pad + drift.X).floor() as i32, (l.outer_right + pad + drift.X).ceil() as i32) };
        let area = if self.tucked {
            let strip = (3.0 * m.s).round().max(2.0) as i32 + self.margin_px() as i32;
            RECT { left: l.outer_left.round() as i32, top: bottom - strip, right: l.outer_right.round() as i32, bottom }
        } else {
            RECT { left, top, right, bottom: if self.cfg.auto_hide { bottom } else { m.win_h as i32 } }
        };
        unsafe {
            let rgn = CreateRectRgn(area.left, area.top, area.right, area.bottom);
            SetWindowRgn(self.hwnd, rgn, true);
        }
    }

    // ---------------------------------------------------------------- auto-hide

    /// Slide the dock off the bottom of the screen.
    pub fn tuck(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_AUTOHIDE);
        }
        if !self.cfg.auto_hide || self.tucked || self.hovering || self.drag.is_some() || self.preview_visible() || crate::menu::is_open() {
            return;
        }
        if self.cfg.smart_hide && !self.window_in_the_way() {
            // Smart hide: nothing covers the dock, so it stays.
            return;
        }
        if let Some(delay) = self.items.iter().filter_map(|item| item.bounce_until).max()
            .and_then(|end| bounce_settle_delay(end, std::time::Instant::now())) {
            unsafe { SetTimer(self.hwnd, TIMER_AUTOHIDE, delay, None); }
            return;
        }
        let m = self.metrics();
        self.tucked = true;
        crate::widgets::set_dock_shown(self.hwnd.0 as isize, false);
        self.reveal_slide = false;
        let rest = self.rest_offset();
        let _ = self.gfx.root.SetOffset(v3(rest.X, m.plate_h + self.margin_px() + 4.0 * m.s, 0.0));
        unsafe {
            // Shrink the input area to the edge strip once the slide has finished.
            SetTimer(self.hwnd, TIMER_REGION, (self.cfg.dock_ms() as f32 * 1.6).clamp(140.0, 700.0) as u32 + 80, None);
            // The glass keeps following the screen while it slides away, however slow the
            // animation is set; it stops once out of sight (see `on_stow_timer`).
            SetTimer(self.hwnd, TIMER_STOW, (self.cfg.dock_ms() as f32 * 1.6) as u32 + 120, None);
        }
    }

    /// The slide away has finished: the glass stops copying the screen.
    pub fn on_stow_timer(&mut self) {
        if self.tucked && !self.stowed {
            self.stowed = true;
            self.sync_liquid();
        }
    }

    fn untuck(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_AUTOHIDE);
            let _ = KillTimer(self.hwnd, TIMER_STOW);
        }
        if !self.tucked {
            return;
        }
        self.tucked = false;
        crate::widgets::set_dock_shown(self.hwnd.0 as isize, !self.hidden);
        self.stowed = false;
        self.sync_liquid();
        self.set_rest_region();
        // Back from a pause, the glass still shows the screen as it was: rise once it has a
        // current picture (a frame or two; at most a moment).
        if self.liquid.as_ref().is_some_and(|l| l.stale()) {
            self.reveal_slide = true;
            unsafe {
                SetTimer(self.hwnd, TIMER_REVEAL, REVEAL_WAIT_MS, None);
            }
        } else {
            let _ = self.gfx.root.SetOffset(self.rest_offset());
        }
    }

    /// Finishes a return held back for the glass's first new picture (or its wait ran out).
    pub fn finish_reveal(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_REVEAL);
        }
        if std::mem::take(&mut self.reveal_slide) && !self.tucked {
            let _ = self.gfx.root.SetOffset(self.rest_offset());
        }
        if std::mem::take(&mut self.reveal_show) && !self.hidden {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    // ---------------------------------------------------------------- OLED care

    /// Where the dock rests: in place, or a few pixels off it while OLED care drifts it.
    fn rest_offset(&self) -> windows::Foundation::Numerics::Vector3 {
        if !self.cfg.oled_care {
            return v3(0.0, 0.0, 0.0);
        }
        // A slow loop of small steps, never below where it normally sits (the dock is at the
        // bottom edge), in pixels at 100% scaling.
        const PATH: [(f32, f32); 8] = [(0.0, 0.0), (2.0, -1.0), (3.0, -2.0), (2.0, -3.0), (0.0, -3.0), (-2.0, -3.0), (-3.0, -2.0), (-2.0, -1.0)];
        let (x, y) = PATH[self.oled_step % PATH.len()];
        v3((x * self.scale).round(), (y * self.scale).round(), 0.0)
    }

    /// Twice a second: drift a step every couple of minutes, and dim while nobody has
    /// touched the mouse or keyboard for a while (`idle_ms`).
    pub fn oled_tick(&mut self, idle_ms: u32) {
        const STEP_EVERY_S: u64 = 120;
        const DIM_AFTER_MS: u32 = 120_000;
        let on = self.cfg.oled_care;
        let dim = on && idle_ms >= DIM_AFTER_MS && !self.hovering && self.drag.is_none();
        if dim != self.oled_dim {
            self.oled_dim = dim;
            // Fade down slowly, come back quickly.
            let _ = self.fade_root(if dim { 0.3 } else { 1.0 }, if dim { 1500 } else { 250 });
        }
        if !on {
            if self.oled_step != 0 {
                self.oled_step = 0;
                self.move_to_rest();
            }
            return;
        }
        if self.oled_moved.elapsed().as_secs() >= STEP_EVERY_S {
            self.oled_moved = std::time::Instant::now();
            self.oled_step = self.oled_step.wrapping_add(1);
            self.move_to_rest();
        }
    }

    /// OLED care is on here, or still has something to put back (dimmed, drifted).
    pub fn oled_active(&self) -> bool {
        self.cfg.oled_care || self.oled_dim || self.oled_step != 0
    }

    fn move_to_rest(&self) {
        if !self.tucked {
            let _ = self.gfx.root.SetOffset(self.rest_offset());
            // The visible area moves with it (while the mouse is away; hovering lifts it).
            if !self.hovering && self.drag.is_none() {
                self.set_rest_region();
            }
        }
    }

    fn fade_root(&self, to: f32, duration_ms: u32) -> Result<()> {
        let c = &self.gfx.compositor;
        let anim = c.CreateScalarKeyFrameAnimation()?;
        anim.InsertExpressionKeyFrame(0.0, &HSTRING::from("this.StartingValue"))?;
        anim.InsertKeyFrame(1.0, to)?;
        anim.SetDuration(ms(duration_ms))?;
        self.gfx.root.StartAnimation(&HSTRING::from("Opacity"), &anim)
    }

    /// Does the app you're using have a window where the dock sits? Only the active app
    /// counts (like Ubuntu's intellihide), so a maximized window left in the background
    /// doesn't keep the dock hidden.
    fn window_in_the_way(&self) -> bool {
        let m = self.metrics();
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_err() {
            return false;
        }
        // The dock's footprint on screen: the resting background plus the gap below it.
        let dock = RECT {
            left: wr.left + self.rest.outer_left.round() as i32,
            top: wr.top + (m.win_h - m.plate_h) as i32,
            right: wr.left + self.rest.outer_right.round() as i32,
            bottom: wr.bottom,
        };
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_invalid() || apps::is_desktop(fg) || apps::is_transient(fg, true) {
            return false;
        }
        let pid_of = |h: HWND| {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            pid
        };
        let active_pid = pid_of(fg);
        if active_pid == std::process::id() {
            return false;
        }
        std::iter::once(fg)
            .chain(self.app_windows.iter().copied().filter(|&h| h != fg && pid_of(h) == active_pid))
            .filter_map(apps::visible_bounds)
            .any(|r| r.left < dock.right && r.right > dock.left && r.top < dock.bottom && r.bottom > dock.top)
    }

    /// Smart hide: slide away when a window moves into the dock's spot, come back when it leaves.
    pub fn update_smart_hide(&mut self) {
        if !self.cfg.auto_hide || !self.cfg.smart_hide || self.hovering || self.drag.is_some() {
            return;
        }
        // A menu or helper window in front (an app's tray menu, say) changes nothing: wait
        // until a real window takes the front.
        if apps::is_transient(unsafe { GetForegroundWindow() }, true) {
            return;
        }
        if self.window_in_the_way() {
            if !self.tucked {
                self.tuck();
            }
        } else if self.tucked {
            self.untuck();
        }
    }

    fn schedule_tuck(&self) {
        if self.cfg.auto_hide {
            unsafe {
                SetTimer(self.hwnd, TIMER_AUTOHIDE, self.cfg.auto_hide_delay_ms.max(1), None);
            }
        }
    }

    fn set_auto_hide(&mut self, on: bool) {
        if !self.edit_config(|cfg| cfg.auto_hide = on) {
            return;
        }
        if on {
            self.set_rest_region();
            self.schedule_tuck();
        } else {
            self.untuck();
            self.set_rest_region();
        }
    }

    /// While magnified, the input/drawing area grows to fit the enlarged icons.
    fn set_hover_region(&self) {
        // Keep room for a label that's showing.
        let extra = self.label.as_ref().filter(|l| l.Opacity().unwrap_or(0.0) > 0.01).and_then(|l| {
            let (o, sz) = (l.Offset().ok()?, l.Size().ok()?);
            Some((o.X - 2.0, o.X + sz.X + 2.0))
        });
        self.set_hover_region_with(extra);
    }

    /// The hover area, plus `extra` (a label reaching past the dock's ends: the region also
    /// clips what's drawn, so without it a long label is cut off at an invisible edge).
    fn set_hover_region_with(&self, extra: Option<(f32, f32)>) {
        let m = self.metrics();
        let grow = (m.mag - 1.0) * m.base * (2.0 * self.cfg.magnify_range + 1.0) + m.pad;
        let (mut left, mut right) = ((self.rest.outer_left - grow).max(0.0), (self.rest.outer_right + grow).min(self.win_w));
        if let Some((l, r)) = extra {
            left = left.min(l.floor().max(0.0));
            right = right.max(r.ceil().min(self.win_w));
        }
        if self.widget_wide() {
            (left, right) = (0.0, self.win_w);
        }
        unsafe {
            let rgn = CreateRectRgn(left as i32, 0, right as i32, (m.win_h + self.margin_px()) as i32);
            SetWindowRgn(self.hwnd, rgn, true);
        }
    }

    // ---------------------------------------------------------------- mouse

    pub fn on_mouse_move(&mut self, x: f32, y: f32) {
        if self.widget_drag_move(x, y) {
            return;
        }
        if self.tray_drag_move(x, y) {
            return;
        }
        let m = self.metrics();
        if let Some(mut d) = self.drag {
            if !d.active {
                let moved = (x - d.start.0).hypot(y - d.start.1);
                // The Recycle Bin stays at the end: it isn't dragged.
                let fixed = self.items.get(d.item).is_some_and(|it| it.bin);
                if moved >= 6.0 * m.s && !fixed {
                    d.active = true;
                    self.drag = Some(d);
                    self.start_drag(d.item);
                }
            }
            if self.drag.is_some_and(|d| d.active) {
                self.update_drag(x, y);
                return;
            }
        }
        if self.tucked {
            // Mouse reached the screen edge under the hidden dock: slide it back up.
            self.untuck();
        }
        if !self.hovering {
            let in_plate = x >= self.rest.outer_left && x <= self.rest.outer_right && y >= m.win_h - m.plate_h;
            if !in_plate {
                return;
            }
            self.hovering = true;
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_REGION);
                let _ = KillTimer(self.hwnd, TIMER_AUTOHIDE);
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            self.set_hover_region();
        } else if self.drag.is_none() && (x < self.layout.outer_left || x > self.layout.outer_right || y < self.hover_top()) {
            // Moved off the side, or up past the top of the magnified icons.
            self.on_mouse_leave();
            return;
        }
        self.mouse = (x, y);
        self.apply(Some(x));
        self.update_status_hover(x, y);
        self.update_widget_hover(x, y);
        self.update_label();
        self.update_preview();
    }

    /// The mouse counts as "on the dock" up to the top of the tallest magnified icon,
    /// plus a small allowance so a slight overshoot doesn't collapse it.
    fn hover_top(&self) -> f32 {
        let m = self.metrics();
        let tallest = self.layout.scales.iter().cloned().fold(1.0f32, f32::max);
        m.win_h - m.pad - m.base * tallest - 6.0 * m.s
    }

    /// A "mouse left" that came while the dock was busy: if the mouse really is off the dock,
    /// it left; if it came back meanwhile, keep listening for it to leave.
    pub fn on_leave_timer(&mut self) {
        if !self.hovering {
            return;
        }
        let mut pt = POINT::default();
        let over = unsafe { GetCursorPos(&mut pt).is_ok() && WindowFromPoint(pt) == self.hwnd };
        if over {
            unsafe {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
            }
        } else {
            self.on_mouse_leave();
        }
    }

    pub fn on_mouse_leave(&mut self) {
        if !self.hovering {
            return;
        }
        self.hovering = false;
        self.apply(None);
        self.update_status_hover(-1.0, -1.0);
        self.update_widget_hover(-1.0, -1.0);
        self.update_label();
        self.preview_wait = None;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_PREVIEW);
        }
        self.schedule_preview_hide();
        unsafe {
            SetTimer(self.hwnd, TIMER_REGION, (self.cfg.dock_ms() as f32 * 1.6).clamp(140.0, 700.0) as u32 + 80, None);
        }
        self.schedule_tuck();
    }

    pub fn on_region_timer(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_REGION);
        }
        if !self.hovering {
            self.set_rest_region();
        } else {
            self.set_hover_region();
        }
        // A widget still landing (this timer came early, set for something else): the window fits
        // the dock again once it's there.
        if let Some(t) = self.widget_wide_until {
            let left = t.saturating_duration_since(std::time::Instant::now()).as_millis() as u32;
            if left > 0 {
                unsafe {
                    SetTimer(self.hwnd, TIMER_REGION, left + 20, None);
                }
            } else {
                self.widget_wide_until = None;
            }
        }
    }

    /// Where on screen the icon of the app that owns `hwnd` sits, so minimizing that window
    /// shrinks it into its own icon (like macOS), and restoring grows it back out of it.
    fn icon_rect_for(&self, hwnd: HWND) -> Option<RECT> {
        let i = self.items.iter().position(|it| it.windows.contains(&hwnd))?;
        let m = self.metrics();
        let mut wr = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut wr) }.ok()?;
        let c = wr.left as f32 + *self.rest.centers.get(i)?;
        let bottom = wr.top as f32 + m.win_h - m.pad;
        let half = m.base / 2.0;
        Some(RECT {
            left: (c - half).round() as i32,
            top: (bottom - m.base).round() as i32,
            right: (c + half).round() as i32,
            bottom: bottom.round() as i32,
        })
    }

    // ---------------------------------------------------------------- window previews

    fn preview_visible(&self) -> bool {
        self.preview.as_ref().is_some_and(|p| p.visible())
    }

    /// The open app under the mouse, if any (index and key).
    fn hovered_open_app(&self) -> Option<(usize, String)> {
        if !self.hovering || self.drag.is_some() {
            return None;
        }
        let i = self.hit(self.mouse.0, self.mouse.1)?;
        let it = &self.items[i];
        (!it.windows.is_empty()).then(|| (i, it.key.clone()))
    }

    /// Called as the mouse moves over the dock: after a short rest on an open app, show its
    /// windows; once previews are up, moving to another open app switches straight away.
    fn update_preview(&mut self) {
        if !self.cfg.window_previews {
            return;
        }
        let hovered = self.hovered_open_app();
        if hovered.as_ref().map(|(_, k)| k) != self.preview_quiet.as_ref() {
            self.preview_quiet = None;
        }
        match hovered.filter(|(_, k)| self.preview_quiet.as_ref() != Some(k)) {
            Some((i, key)) => {
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER_PREVIEW_HIDE);
                }
                if self.preview_visible() {
                    if self.preview.as_ref().and_then(|p| p.key.as_ref()) != Some(&key) {
                        self.show_preview(i);
                    }
                } else if self.preview_wait.as_ref() != Some(&key) {
                    self.preview_wait = Some(key);
                    unsafe {
                        SetTimer(self.hwnd, TIMER_PREVIEW, 450, None);
                    }
                }
            }
            None => {
                self.preview_wait = None;
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER_PREVIEW);
                }
                if self.preview_visible() {
                    if self.hit(self.mouse.0, self.mouse.1).is_some() {
                        // On an app with no windows: its previews make no sense.
                        self.hide_preview();
                        self.update_label();
                    } else {
                        // In a gap between icons: give the mouse a moment.
                        self.schedule_preview_hide();
                    }
                }
            }
        }
    }

    /// TIMER_PREVIEW: the mouse rested on an app long enough.
    pub fn on_preview_timer(&mut self) {
        let wait = self.preview_wait.take();
        if let Some((i, key)) = self.hovered_open_app() {
            if wait.as_ref() == Some(&key) {
                self.show_preview(i);
            }
        }
    }

    fn show_preview(&mut self, i: usize) {
        if self.preview.is_none() {
            self.preview = Preview::new(&self.gfx);
        }
        let m = self.metrics();
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_err() {
            return;
        }
        let it = &self.items[i];
        let anchor = wr.left as f32 + self.layout.centers.get(i).copied().unwrap_or(0.0);
        // Just above the top of the magnified icons.
        let bottom = wr.top as f32 + (m.win_h - m.pad - m.base * m.mag - 4.0 * m.s).max(0.0);
        let icon = it.sprite.Brush().ok();
        let (key, windows) = (it.key.clone(), it.windows.clone());
        if let Some(p) = self.preview.as_mut() {
            p.show(&key, &windows, icon, anchor, bottom, self.monitor, m.s);
        }
        self.update_label();
    }

    pub fn hide_preview(&mut self) {
        self.preview_wait = None;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_PREVIEW);
            let _ = KillTimer(self.hwnd, TIMER_PREVIEW_HIDE);
        }
        if let Some(p) = self.preview.as_mut() {
            p.hide();
        }
    }

    fn schedule_preview_hide(&self) {
        if self.preview_visible() {
            unsafe {
                SetTimer(self.hwnd, TIMER_PREVIEW_HIDE, 350, None);
            }
        }
    }

    /// TIMER_PREVIEW_HIDE: close the previews unless the mouse is on them or back on that app.
    pub fn on_preview_hide_timer(&mut self) {
        if self.preview.as_ref().is_some_and(|p| p.under_mouse()) {
            return;
        }
        let shown = self.preview.as_ref().and_then(|p| p.key.clone());
        if shown.is_some() && self.hovered_open_app().map(|(_, k)| k) == shown {
            return;
        }
        self.hide_preview();
        self.update_label();
        if !self.hovering {
            self.schedule_tuck();
        }
    }

    /// Windows opened or closed: keep the open previews up to date.
    fn sync_preview(&mut self) {
        let Some(key) = self.preview.as_ref().and_then(|p| p.key.clone()) else { return };
        match self.items.iter().position(|it| it.key == key) {
            Some(i) if !self.items[i].windows.is_empty() => {
                if self.preview.as_ref().is_some_and(|p| p.windows != self.items[i].windows) {
                    self.show_preview(i);
                }
            }
            _ => {
                self.hide_preview();
                if !self.hovering {
                    self.schedule_tuck();
                }
            }
        }
    }

    /// Mouse events on the preview popup (popup pixels).
    pub fn on_preview_mouse_move(&mut self, x: f32, y: f32) {
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_PREVIEW_HIDE);
        }
        if let Some(p) = self.preview.as_mut() {
            p.on_mouse_move(x, y);
        }
    }

    pub fn on_preview_window_timer(&mut self, id: usize) {
        if let Some(p) = self.preview.as_mut() {
            p.on_timer(id);
        }
    }

    pub fn on_preview_mouse_leave(&mut self) {
        if let Some(p) = self.preview.as_mut() {
            p.on_mouse_leave();
        }
        self.schedule_preview_hide();
    }

    pub fn on_preview_click(&mut self, x: f32, y: f32) {
        let Some(click) = self.preview.as_ref().map(|p| p.click(x, y)) else { return };
        match click {
            PreviewClick::Open(hwnd) => {
                self.hide_preview();
                self.bring_back(hwnd);
                if !self.hovering {
                    self.schedule_tuck();
                }
            }
            // The window list refreshes by itself once the window has closed.
            PreviewClick::Close(hwnd) => apps::close(hwnd),
            PreviewClick::Nothing => {}
        }
    }

    // ---------------------------------------------------------------- drag to reorder

    pub fn on_left_down(&mut self, x: f32, y: f32) {
        self.hide_preview();
        if let Some(i) = self.hit(x, y) {
            self.drag = Some(Drag { item: i, start: (x, y), pos: (x, y), active: false, target: None, group: None, remove: false });
            unsafe {
                SetCapture(self.hwnd);
            }
        } else {
            if !self.widget_press(x, y) {
                self.status_press(x, y);
            }
        }
    }

    pub fn on_left_up(&mut self, x: f32, y: f32) {
        if self.tray_drag_drop(x, y) {
            return;
        }
        if self.drag.is_none() && (self.widget_release(x, y) || self.status_release(x, y)) {
            return;
        }
        if self.drag.is_some_and(|d| d.active && d.pos != (x, y)) {
            self.update_drag(x, y);
        }
        let Some(d) = self.drag.take() else { return };
        unsafe {
            let _ = ReleaseCapture();
        }
        if d.active {
            self.finish_drag(d);
            self.after_drag(x, y);
        } else if self.hit(x, y) == Some(d.item) {
            self.preview_quiet = self.items.get(d.item).map(|it| it.key.clone());
            self.activate_or_launch(d.item);
        }
    }

    /// Capture lost mid-drag (e.g. Alt+Tab): put everything back.
    pub fn cancel_drag(&mut self) {
        self.widget_lost_mouse();
        if let Some((_, _, true)) = self.status.as_mut().and_then(|s| s.tray_drag.take()) {
            if let Some(st) = self.status.as_mut() {
                st.tray_gap = None;
            }
            crate::ghost::drop(false);
            self.redraw_status();
        }
        if let Some(d) = self.drag.take() {
            if d.active {
                self.restore_folder_preview();
                self.end_drag_visuals(d.item);
                self.apply(None);
                self.on_mouse_leave();
            }
        }
    }

    fn start_drag(&mut self, item: usize) {
        // Follow the mouse directly (no easing lag) and allow drawing anywhere in the window.
        let slot = self.items[item].slot.clone();
        let _ = slot.SetImplicitAnimations(None::<&ImplicitAnimationCollection>);
        if let Some(label) = &self.label {
            let _ = label.SetOpacity(0.0);
            // Draw the dragged icon above its neighbours.
            if let Ok(children) = self.gfx.root.Children() {
                let _ = children.Remove(&slot);
                let _ = children.InsertBelow(&slot, label);
            }
        }
        self.label_for = None;
        let m = self.metrics();
        unsafe {
            let rgn = CreateRectRgn(0, 0, self.win_w as i32, (m.win_h + self.margin_px()) as i32);
            SetWindowRgn(self.hwnd, rgn, true);
        }
    }

    fn update_drag(&mut self, x: f32, y: f32) {
        let Some(mut d) = self.drag else { return };
        let m = self.metrics();
        d.pos = (x, y);
        let pinned = self.items[d.item].pin_index.is_some();
        // Pulled well above the dock: drop to unpin (only for pinned apps).
        d.remove = pinned && y < m.win_h - m.plate_h - m.base * 1.1;
        d.group = self.items[d.item].pin_index
            .filter(|&p| !d.remove && self.cfg.pinned.get(p).is_some_and(|pin| !crate::folders::is_folder(pin)))
            .and_then(|_| {
                let mid_y = self.rows().0 + m.base / 2.0;
                self.items.iter().enumerate().find_map(|(i, item)| {
                    (i != d.item && item.pin_index.is_some()
                        && crate::folders::group_hit(x - self.layout.centers[i], y - mid_y, m.base)).then_some(i)
                })
            });
        // The pinned area ends at the divider (or the end of the dock if there are no running apps).
        let pinned_end = self.layout.sep_x.unwrap_or(f32::INFINITY);
        d.target = if d.group.is_some() {
            d.target.or(self.items[d.item].pin_index)
        } else if d.remove || (!pinned && x > pinned_end) {
            None
        } else {
            let k = (0..self.items.len())
                .filter(|&i| i != d.item && self.items[i].pin_index.is_some())
                .filter(|&i| self.layout.centers[i] < x)
                .count();
            Some(k)
        };
        self.update_folder_preview(d);
        self.drag = Some(d);
        self.apply(None);
    }

    fn end_drag_visuals(&mut self, item: usize) {
        if let Some(it) = self.items.get(item) {
            if let Some(a) = &self.anims {
                let _ = it.slot.SetImplicitAnimations(a);
            }
            let _ = it.slot.SetOpacity(1.0);
        }
    }

    fn finish_drag(&mut self, d: Drag) {
        self.restore_folder_preview();
        self.end_drag_visuals(d.item);
        let it = &self.items[d.item];
        let mut pinned = self.cfg.pinned.clone();
        let group = d.group.and_then(|i| self.items.get(i)?.pin_index);
        let changed = match (it.pin_index, d.target, d.remove, group) {
            (Some(p), _, false, Some(onto)) => crate::folders::group(&mut pinned, p, onto),
            (Some(p), _, true, _) if p < pinned.len() => {
                if crate::folders::is_folder(&pinned[p]) {
                    crate::folders::dissolve(&mut pinned, p);
                } else {
                    pinned.remove(p);
                }
                true
            }
            (Some(p), Some(k), false, _) if p < pinned.len() && k != p => {
                let entry = pinned.remove(p);
                let k = k.min(pinned.len());
                pinned.insert(k, entry);
                true
            }
            (None, Some(k), false, _) => {
                let entry = PinnedApp { name: it.name.clone(), path: it.launch.clone(), args: it.args.clone(), ..PinnedApp::default() };
                let k = k.min(pinned.len());
                pinned.insert(k, entry);
                true
            }
            _ => false,
        };
        if changed && self.edit_config(|cfg| cfg.pinned = pinned) {
            self.refresh();
        } else {
            self.apply(None);
        }
    }

    // ---------------------------------------------------------------- dragged in from outside

    /// Something from Explorer, the desktop or Start is dragged over the dock at (x, y): room
    /// opens among the pinned apps where it would land, or the Recycle Bin rises to take it.
    pub fn drop_over(&mut self, x: f32, y: f32, items: &[Dropped], may: Allowed) -> DropAction {
        if self.drag.is_some() || self.widget_held.is_some() {
            return DropAction::Nothing;
        }
        if self.tucked {
            self.untuck();
        }
        if !self.hovering {
            self.hovering = true;
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_REGION);
                let _ = KillTimer(self.hwnd, TIMER_AUTOHIDE);
            }
            self.set_hover_region();
        }
        self.hide_preview();
        let recyclable = may.recycle && crate::filedrop::recyclable(items);
        let pinnable = may.pin && self.cfg.drag_to_pin && items.iter().any(|d| crate::filedrop::pin_for(d).is_some());
        // Where everything would be without the gap: what's under the mouse mustn't change
        // because the gap opened (the bin sliding under it would turn a pin into recycling).
        let held = self.file_drop.take();
        let steady = self.compute(Some(x));
        self.file_drop = held;
        let m = self.metrics();
        let bin = self.items.iter().position(|it| it.bin);
        let over_bin = recyclable
            && bin.is_some_and(|b| (x - steady.centers[b]).abs() <= m.base * steady.scales[b] / 2.0 + m.gap / 2.0);
        // Anywhere over the apps (not the widgets or the clock) pins it.
        let over_apps = x >= steady.left && x <= steady.right;
        let gap = (pinnable && !over_bin && over_apps).then(|| drop_gap(&self.items, &steady, x));
        self.file_drop = Some(FileDrop { gap, bin: over_bin });
        self.mouse = (x, y);
        self.apply(Some(x));
        // The dock is wider by the gap: the window's shape must take it in (or the ends are cut).
        self.set_hover_region_with(Some((self.layout.outer_left, self.layout.outer_right)));
        self.update_label();
        if over_bin {
            DropAction::Recycle
        } else if gap.is_some() {
            DropAction::Pin
        } else {
            DropAction::Nothing
        }
    }

    /// The drag left the dock, or was called off.
    pub fn drop_leave(&mut self) {
        if self.file_drop.take().is_some() {
            self.on_mouse_leave();
        }
    }

    /// Let go over the dock: does what it showed while the drag hovered (Windows always says
    /// where the mouse is just before a drop): pinned where the gap was, or recycled on the bin.
    pub fn drop_here(&mut self, items: &[Dropped], may: Allowed) -> DropAction {
        let shown = self.file_drop.take().unwrap_or_default();
        let action = if shown.bin && may.recycle && crate::filedrop::recyclable(items) {
            crate::filedrop::recycle(items.iter().map(|d| d.parsing.clone()).collect(), self.hwnd);
            DropAction::Recycle
        } else if let Some(spot) = shown.gap.filter(|_| may.pin && self.cfg.drag_to_pin) {
            let new: Vec<PinnedApp> = items.iter().filter_map(crate::filedrop::pin_for).collect();
            if new.is_empty() {
                DropAction::Nothing
            } else {
                let pinned = crate::filedrop::insert_pins(&self.cfg.pinned, new, spot);
                if self.edit_config(|cfg| cfg.pinned = pinned) {
                    self.refresh();
                }
                DropAction::Pin
            }
        } else {
            DropAction::Nothing
        };
        // The mouse may stay on the dock: it collapses now and grows again when it moves.
        self.on_mouse_leave();
        action
    }

    /// Looks whether the Recycle Bin is empty or full, and shows it.
    pub fn check_bin(&mut self) {
        if !self.cfg.recycle_bin {
            return;
        }
        if let Some(full) = crate::filedrop::bin_full() {
            self.show_bin_state(full);
        }
        unsafe {
            SetTimer(self.hwnd, TIMER_BIN, 2000, None);
        }
    }

    fn show_bin_state(&mut self, full: bool) {
        if self.bin_full == Some(full) {
            return;
        }
        self.bin_full = Some(full);
        let Some(i) = self.items.iter().position(|it| it.bin) else { return };
        if let Some(surface) = self.icon_surface(&[bin_icon_key(full)]) {
            if let Ok(brush) = self.gfx.compositor.CreateSurfaceBrushWithSurface(&surface) {
                let _ = self.items[i].sprite.SetBrush(&brush);
            }
        }
    }

    /// After a drop, carry on magnifying if the mouse is still over the dock.
    fn after_drag(&mut self, x: f32, y: f32) {
        let m = self.metrics();
        let over = x >= self.rest.outer_left && x <= self.rest.outer_right && y >= m.win_h - m.plate_h - m.base * (m.mag - 1.0);
        if over && self.hovering {
            self.set_hover_region();
            self.mouse = (x, y);
            self.apply(Some(x));
            self.update_label();
        } else {
            self.hovering = true;
            self.on_mouse_leave();
        }
    }

    pub fn on_click(&mut self, x: f32, y: f32, button: u32) {
        // Another button while an icon or widget is held: the drag is called off (everything
        // goes back), and no menu opens. A menu over a drag would hold back the left button's
        // release and could rebuild the icons the drag points into.
        if self.dragging() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.cancel_drag();
            return;
        }
        let hit = self.hit(x, y);
        if hit.is_none() && button == WM_RBUTTONUP && self.widget_menu(x, y) {
            return;
        }
        if hit.is_none() && button == WM_RBUTTONUP && self.status_click(x, y, true) {
            return;
        }
        match (button, hit) {
            (WM_MBUTTONUP, Some(i)) => self.launch(i),
            (WM_RBUTTONUP, _) => self.show_menu(hit),
            _ => {}
        }
    }

    fn launch(&mut self, i: usize) {
        if let Some(folder) = self.folder_at(i) {
            self.show_folder(i, folder);
            return;
        }
        let it = &self.items[i];
        apps::launch(&it.launch, &it.args);
        self.bounce(i);
    }

    /// Click behaviour, like the macOS dock / Windows taskbar:
    /// not running: launch; in front: minimize (or cycle its windows); otherwise bring to front.
    fn activate_or_launch(&mut self, i: usize) {
        if let Some(folder) = self.folder_at(i) {
            self.show_folder(i, folder);
            return;
        }
        // Transfers can be opened from a preview. The main click switches to or opens a folder.
        let windows: Vec<_> = self.items[i].windows.iter().copied().filter(|&hwnd| !apps::is_explorer_transfer(hwnd)).collect();
        if windows.is_empty() {
            // Running with only a tray icon (its window closed to the tray): open it from
            // there, instead of starting a second copy.
            let exe = self.items[i].launch.clone();
            if apps::can_restore_from_tray(&exe) && apps::is_running(&exe) {
                let mut at = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut at);
                }
                if crate::tray::open_from_tray(&exe, at) {
                    // Some apps don't open from their icon (BitChord): if no window shows
                    // soon, show the one it hid.
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(700));
                        if apps::main_windows(&exe, true).is_empty() {
                            apps::show_hidden(&exe);
                        }
                    });
                    return;
                }
                if !apps::show_hidden(&exe) {
                    apps::launch(&exe, &self.items[i].args);
                }
                return;
            }
            self.launch(i);
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        // Windows doesn't let the dock bring back or minimize a window that runs as
        // administrator (Task Manager does). Starting the app again does: it shows its window.
        if !windows.contains(&fg) && unsafe { IsIconic(windows[0]) }.as_bool() && apps::is_admin_window(windows[0]) {
            let it = &self.items[i];
            apps::launch(&it.launch, &it.args);
            return;
        }
        // A minimized window can still be the one "in front": that one comes back.
        if windows.contains(&fg) && !unsafe { IsIconic(fg) }.as_bool() {
            if windows.len() > 1 {
                self.bring_back(*windows.last().unwrap());
            } else {
                // Keep its last look for the previews while it's minimized.
                crate::snapshot_before_minimize(fg);
                apps::minimize(&self.gfx.engine(), fg);
            }
        } else {
            self.bring_back(windows[0]);
        }
    }

    /// Where the dock's glass is on the screen (at rest).
    fn glass_rect(&self) -> RECT {
        let m = self.metrics();
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut wr);
        }
        RECT {
            left: wr.left + self.rest.outer_left.floor() as i32,
            top: wr.top + (m.win_h - m.plate_h).floor() as i32,
            right: wr.left + self.rest.outer_right.ceil() as i32 + 1,
            bottom: wr.top + m.win_h.ceil() as i32,
        }
    }

    /// Switches to a window; a minimized one pours back out of its icon (magic lamp).
    fn bring_back(&self, hwnd: HWND) {
        if unsafe { IsIconic(hwnd) }.as_bool() {
            if let Some(r) = self.icon_rect_for(hwnd) {
                if crate::minanim::restore(&self.gfx.engine(), hwnd, r, self.hwnd, self.glass_rect()) {
                    return;
                }
            } else {
                crate::minanim::log("bring back: no icon for the window");
            }
        }
        crate::minanim::log(&format!("bring back {:x}: plain (minimized {})", hwnd.0 as isize, unsafe { IsIconic(hwnd) }.as_bool()));
        apps::activate(hwnd);
    }

    fn bounce(&mut self, i: usize) {
        if !self.cfg.bounces() || self.hidden || self.tucked {
            return;
        }
        let base = self.metrics().base;
        let it = &mut self.items[i];
        let now = std::time::Instant::now();
        if it.bounce_until.is_some_and(|end| now < end) {
            return;
        }
        let started = (|| -> Result<()> {
            let overlay = BounceWindow::new(&self.gfx, &it.slot, &it.sprite)?;
            overlay.sprite.SetOffset(it.sprite_rest)?;
            start_bounce(&self.gfx.compositor, &overlay.sprite, base, it.sprite_rest, &mut it.bounce_until, std::time::Instant::now())?;
            it.sprite.SetIsVisible(false)?;
            unsafe { let _ = ShowWindow(overlay.hwnd, SW_SHOWNOACTIVATE); }
            it.bounce_window = Some(overlay);
            Ok(())
        })();
        if started.is_err() {
            // A compositor/window setup failure still allows the normal dock animation.
            it.end_bounce();
            let _ = start_bounce(&self.gfx.compositor, &it.sprite, base, it.sprite_rest, &mut it.bounce_until, std::time::Instant::now());
        }
        self.on_bounce_timer();
    }

    pub fn on_bounce_timer(&mut self) {
        let now = std::time::Instant::now();
        let mut next = None;
        for item in &mut self.items {
            let Some(end) = item.bounce_until else { continue };
            if let Some(delay) = bounce_settle_delay(end, now) {
                next = Some(next.map_or(delay, |next: u32| next.min(delay)));
            } else {
                item.end_bounce();
            }
        }
        if let Some(delay) = next {
            unsafe { SetTimer(self.hwnd, TIMER_BOUNCE, delay, None); }
        }
    }

    // ---------------------------------------------------------------- menu & settings

    fn folder_at(&self, item: usize) -> Option<usize> {
        self.items.get(item)?.pin_index.filter(|&i| self.cfg.pinned.get(i).is_some_and(crate::folders::is_folder))
    }

    fn show_folder(&mut self, icon: usize, index: usize) {
        use crate::menu::Entry;
        const RENAME: usize = 1;
        const DISSOLVE: usize = 2;
        const MEMBER: usize = 10;
        let folder = self.cfg.pinned[index].clone();
        let name = if folder.name.is_empty() { "Folder" } else { &folder.name };
        let mut entries = vec![Entry::FolderTitle(name.to_string())];
        let mut move_items = Vec::new();
        let appearance = crate::gfx::IconAppearance::from_config(&self.cfg);
        let drop_area = self.glass_rect();
        for (i, pin) in folder.folder.iter().enumerate() {
            let label = if pin.name.is_empty() { &pin.path } else { &pin.name };
            let id = MEMBER + i * 2;
            entries.push(Entry::Tile { id, drag_id: id + 1, name: label.clone(), path: pin.path.clone(), appearance, drop_area });
            move_items.push(Entry::item(id + 1, label, Some('\u{E8B7}')));
        }
        if move_items.is_empty() {
            entries.push(Entry::Label("This folder is empty".into()));
        }
        entries.push(Entry::Separator);
        entries.push(Entry::field(RENAME, name, "Folder name", Some('\u{E8AC}')));
        if !move_items.is_empty() {
            entries.push(Entry::group("Move to dock", Some('\u{E8A7}'), move_items));
        }
        entries.push(Entry::item(DISSOLVE, "Ungroup folder", Some('\u{E8A9}')));
        let mut wr = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut wr) };
        let centre = self.rest.centers.get(icon).map(|x| wr.left + *x as i32);
        // The flyout already shows the members. Keep the glass tile in place, but avoid
        // showing a second copy of its thumbnails while the menu is open.
        let key = self.items.get(icon).map(|item| item.key.clone());
        let original = self.items.get(icon).and_then(|item| item.sprite.Brush().ok());
        self.open_folder = key.clone();
        if let Some(surface) = self.folder_surface(&[]) {
            if let Ok(brush) = self.gfx.compositor.CreateSurfaceBrushWithSurface(&surface) {
                if let Some(item) = self.items.get(icon) { let _ = item.sprite.SetBrush(&brush); }
            }
        }
        let picked = self.run_menu(entries, centre, None);
        self.open_folder = None;
        if let (Some(key), Some(brush)) = (key, original) {
            if let Some(item) = self.items.iter().find(|item| item.key == key) {
                let _ = item.sprite.SetBrush(&brush);
            }
        }
        let drop = crate::menu::take_tile_drop();
        let mut pinned = self.cfg.pinned.clone();
        let mut moved = None;
        let changed = match picked {
            Some(RENAME) => {
                let name: String = crate::menu::take_typed().unwrap_or_default().chars().take(64).collect();
                if name.is_empty() || name == folder.name {
                    false
                } else {
                    pinned[index].name = name;
                    true
                }
            }
            Some(DISSOLVE) => {
                crate::folders::dissolve(&mut pinned, index);
                true
            }
            Some(action) if action >= MEMBER => {
                let member = (action - MEMBER) / 2;
                if (action - MEMBER) % 2 == 0 {
                    if let Some(pin) = folder.folder.get(member).filter(|pin| !crate::folders::is_folder(pin)) {
                        apps::launch(&pin.path, &pin.args);
                    }
                    false
                } else {
                    let gap = if let Some(at) = drop {
                        let x = (at.x - wr.left) as f32 - self.rest_offset().X;
                        let plate = self.glass_rect();
                        if at.y < plate.top || at.y >= plate.bottom || x < self.rest.outer_left || x > self.rest.outer_right {
                            None
                        } else {
                            Some(drop_gap(&self.items, &self.rest, x))
                        }
                    } else { Some(index + 1) };
                    gap.is_some_and(|gap| {
                        let changed = crate::folders::move_out(&mut pinned, index, member, gap);
                        if changed {
                            let dest = (gap - usize::from(folder.folder.len() == 1 && gap > index)).min(pinned.len() - 1);
                            let remaining = (folder.folder.len() == 2).then_some(index + usize::from(dest <= index));
                            moved = Some((dest, remaining));
                        }
                        changed
                    })
                }
            }
            _ => false,
        };
        if changed && self.edit_config(|cfg| cfg.pinned = pinned) {
            self.refresh();
            if let Some((dest, remaining)) = moved {
                if !self.cfg.reduce_motion && !crate::motion::reduced() && self.cfg.dock_ms() > 0 {
                    let (icon_y, _, _) = self.rows();
                    let base = self.metrics().base;
                    let folder_x = centre.map_or(self.win_w / 2.0, |x| (x - wr.left) as f32);
                    let offset = self.rest_offset();
                    let (origin_x, origin_y) = drop.map_or((folder_x, icon_y - base * 0.24), |p| {
                        ((p.x - wr.left) as f32 - offset.X, (p.y - wr.top) as f32 - offset.Y - base / 2.0)
                    });
                    let c = self.gfx.compositor.clone();
                    let duration = self.cfg.dock_ms();
                    for (pin, x, y) in std::iter::once((dest, origin_x, origin_y)).chain(remaining.map(|pin| (pin, folder_x, icon_y))) {
                        if let Some((i, item)) = self.items.iter_mut().enumerate().find(|(_, item)| item.pin_index == Some(pin)) {
                            let (rest_x, rest_y) = (self.rest.centers[i], item.y);
                            // Start at an explicit key frame so a layout animation queued by refresh
                            // cannot supply the starting position for this drop.
                            let x = x - (self.layout.centers[i] - rest_x);
                            snap(&item.props, "A", &mut item.appear, 1.0);
                            animate_folder_drop(&c, &item.props, "R", x, rest_x, duration);
                            animate_folder_drop(&c, &item.props, "Y", y, rest_y, duration);
                        }
                    }
                }
            }
        }
        if !self.hovering {
            self.schedule_tuck();
        }
    }

    /// Shows one of the dock's glass menus above the dock, centred over `centre_x` (screen
    /// pixels; the mouse when None), and returns what was picked.
    /// `toggle` applies a switch or tick clicked while the menu is open and returns the menu's
    /// new entries (the menu then stays open), or None to close the menu and return it.
    fn run_menu(&mut self, entries: Vec<crate::menu::Entry>, centre_x: Option<i32>, toggle: Option<fn(&mut Dock, usize) -> Option<Vec<crate::menu::Entry>>>) -> Option<usize> {
        use crate::menu::{Event, Place, Reply};
        let m = self.metrics();
        let mut wr = RECT::default();
        let mut pt = POINT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut wr);
            let _ = GetCursorPos(&mut pt);
        }
        let dock_top = wr.top + (m.win_h - m.plate_h) as i32;
        let place = Place::Above { centre_x: centre_x.unwrap_or(pt.x), bottom: dock_top - (10.0 * m.s) as i32 };
        let (engine, hwnd) = (self.gfx.engine(), self.hwnd);
        crate::menu::run_with(&engine, hwnd, entries, place, &mut |ev| match ev {
            // The clock keeps ticking while the menu is open.
            Event::Timer(id) if id == TIMER_STATUS => {
                unsafe {
                    let _ = KillTimer(hwnd, id);
                }
                self.on_status_timer();
                Reply::Handled
            }
            Event::Timer(id) if id == TIMER_BOUNCE => {
                unsafe { let _ = KillTimer(hwnd, id); }
                self.on_bounce_timer();
                Reply::Handled
            }
            // So does the glass (and a return waiting for its first new picture finishes).
            Event::Glass => {
                self.on_liquid_frame();
                Reply::Handled
            }
            Event::Timer(id) if id == TIMER_REVEAL || id == TIMER_STOW => {
                unsafe {
                    let _ = KillTimer(hwnd, id);
                }
                if id == TIMER_REVEAL {
                    self.finish_reveal();
                } else {
                    self.on_stow_timer();
                }
                Reply::Handled
            }
            // A widget's list is open: show it as it is now.
            Event::Timer(id) if id == TIMER_LIST => {
                let Some(i) = LIST_WIDGET.with(|l| l.get()) else { return Reply::Handled };
                let cfg = self.cfg.clone();
                let Some(w) = self.widgets.get_mut(i) else { return Reply::Handled };
                w.widget.update(&cfg);
                let entries = w.widget.list(true);
                // The widget under the list too.
                if self.redraw_widget(i) {
                    self.relayout_islands();
                }
                entries.map_or(Reply::Handled, Reply::Keep)
            }
            Event::Toggled(id) => match toggle.and_then(|f| f(self, id)) {
                Some(entries) => Reply::Keep(entries),
                None => Reply::Pass,
            },
            _ => Reply::Pass,
        })
    }

    /// Not Another Dock's tray icon was clicked: the dock comes up (if hidden) with its own menu
    /// over the mouse, then hides again once the menu closes.
    pub fn tray_menu(&mut self) {
        self.untuck();
        self.show_menu(None);
        if !self.hovering {
            self.schedule_tuck();
        }
    }

    /// Whether `pt` (screen pixels) is on this dock's display.
    pub fn on_display(&self, pt: POINT) -> bool {
        let r = self.monitor;
        pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
    }

    fn show_menu(&mut self, item: Option<usize>) {
        if let Some(i) = item {
            if let Some(folder) = self.folder_at(i) {
                self.show_folder(i, folder);
                return;
            }
        }
        const OPEN: usize = 1;
        const PIN: usize = 2;
        const UNPIN: usize = 3;
        const CLOSE: usize = 4;
        const CUSTOMIZE: usize = 10;
        const STARTUP: usize = 12;
        const QUIT: usize = 13;
        const RESTART: usize = 23;
        const AUTOHIDE: usize = 14;
        const SMART: usize = 15;
        const HIDE_TASKBAR: usize = 16;
        const PREVIEWS: usize = 17;
        const LAMP: usize = 18;
        const STATUS: usize = 19;
        // Icon shapes: SHAPE0 + their place in IconShape::ALL.
        const SHAPE0: usize = 30;
        const SHAPE_END: usize = SHAPE0 + IconShape::ALL.len();
        // Running-app marks: dot, line, none.
        const MARK0: usize = 50;
        const MARKS: [(&str, &str); 3] = [("dot", "Dot"), ("line", "Line"), ("none", "None")];
        // Icon styles: STYLE0 + their place in IconStyle::ALL.
        const STYLE0: usize = 60;
        const STYLE_END: usize = STYLE0 + IconStyle::ALL.len();
        const DISPLAY_MAIN: usize = 20;
        const DISPLAY_ALL: usize = 21;
        const ONLY_HERE: usize = 22;
        const DISPLAY_N: usize = 100;
        const TASK0: usize = 1000;
        const BIN_EMPTY: usize = 24;
        const BIN_HIDE: usize = 25;

        /// The dock's own menu (right-click on empty space), showing the current settings.
        fn dock_entries(d: &Dock) -> Vec<crate::menu::Entry> {
            use crate::menu::Entry;
            let displays = list_displays();
            let mut e = Vec::new();
            e.push(Entry::item(CUSTOMIZE, "Settings", Some('\u{E713}')));
            e.push(Entry::Separator);
            e.push(Entry::switch(AUTOHIDE, "Auto-hide dock", d.cfg.auto_hide));
            e.push(Entry::switch(SMART, "Only when a window is in the way", d.cfg.smart_hide).enabled(d.cfg.auto_hide).indented());
            e.push(Entry::switch(HIDE_TASKBAR, "Hide Windows taskbar", d.cfg.hide_taskbar));
            e.push(Entry::switch(PREVIEWS, "Window previews", d.cfg.window_previews));
            e.push(Entry::switch(LAMP, "Magic-lamp minimize", d.cfg.magic_lamp));
            e.push(Entry::switch(STATUS, "Clock and tray", d.cfg.status_area));
            if cfg!(feature = "store") {
                e.push(Entry::item(STARTUP, "Windows startup settings", Some('\u{E7E8}')));
            } else {
                e.push(Entry::switch(STARTUP, "Start with Windows", startup_enabled()));
            }
            e.push(Entry::Separator);
            let style = d.cfg.effective_icon_style();
            e.push(Entry::group(
                "Icon style",
                Some('\u{E7F7}'),
                IconStyle::ALL.iter().enumerate().map(|(i, s)| Entry::tick(STYLE0 + i, s.2, style == s.0)).collect(),
            ));
            let current = IconShape::from_setting(&d.cfg.icon_shape);
            e.push(Entry::group(
                "Icon shape",
                Some('\u{E790}'),
                IconShape::ALL.iter().enumerate().map(|(i, s)| Entry::tick(SHAPE0 + i, s.2, current == s.0).enabled(style != IconStyle::Freeform)).collect(),
            ));
            let mark = if d.indicator_hidden() { "none" } else if d.indicator_line() { "line" } else { "dot" };
            e.push(Entry::group(
                "Running app mark",
                Some('\u{E7C8}'),
                MARKS.iter().enumerate().map(|(i, m)| Entry::tick(MARK0 + i, m.1, mark == m.0)).collect(),
            ));
            let setting = d.cfg.display.trim().to_lowercase();
            let is_num = setting.parse::<usize>().is_ok_and(|n| n >= 1 && n <= displays.len());
            let mut sub = vec![
                Entry::tick(DISPLAY_MAIN, "Main display", !is_num && setting != "all"),
                Entry::tick(DISPLAY_ALL, "All displays", setting == "all"),
            ];
            for (i, dsp) in displays.iter().enumerate() {
                let w = dsp.rect.right - dsp.rect.left;
                let h = dsp.rect.bottom - dsp.rect.top;
                let main = if dsp.primary { ", main" } else { "" };
                sub.push(Entry::tick(DISPLAY_N + i, &format!("Display {} ({w} x {h}{main})", i + 1), setting == (i + 1).to_string()));
            }
            if displays.len() > 1 {
                sub.push(Entry::Separator);
                sub.push(Entry::switch(ONLY_HERE, "Each dock shows only its display's apps", d.cfg.only_this_display_apps).enabled(setting == "all"));
            }
            e.push(Entry::group("Show dock on", Some('\u{E7F4}'), sub));
            e.push(Entry::Separator);
            e.push(Entry::item(RESTART, "Restart Not Another Dock", Some('\u{E72C}')));
            e.push(Entry::item(QUIT, "Quit Not Another Dock", Some('\u{E7E8}')));
            e
        }

        /// Applies one of the dock menu's switches or choices that can change while the menu
        /// stays open. False if `k` isn't one (the display choices move the dock, so they close it).
        fn toggle(d: &mut Dock, k: usize) -> bool {
            d.reload_config();
            match k {
                STARTUP if cfg!(feature = "store") => crate::apps::launch("ms-settings:startupapps", ""),
                STARTUP => set_startup(!startup_enabled()),
                AUTOHIDE => {
                    let on = !d.cfg.auto_hide;
                    d.set_auto_hide(on);
                }
                SMART => {
                    if !d.edit_config(|cfg| cfg.smart_hide = !cfg.smart_hide) {
                        return true;
                    }
                    if d.cfg.smart_hide {
                        d.update_smart_hide();
                    } else if !d.hovering {
                        d.schedule_tuck();
                    }
                }
                HIDE_TASKBAR => {
                    if d.edit_config(|cfg| cfg.hide_taskbar = !cfg.hide_taskbar) {
                        crate::taskbar::apply(d.cfg.hide_taskbar);
                    }
                }
                PREVIEWS => {
                    d.edit_config(|cfg| cfg.window_previews = !cfg.window_previews);
                }
                STATUS => {
                    if !d.edit_config(|cfg| cfg.status_area = !cfg.status_area) {
                        return true;
                    }
                    if d.cfg.status_area {
                        crate::tray::start(HWND(CONTROLLER_HWND.load(std::sync::atomic::Ordering::Relaxed) as *mut _), WM_APP_TRAY);
                    }
                    d.rebuild();
                }
                LAMP => {
                    if d.edit_config(|cfg| cfg.magic_lamp = !cfg.magic_lamp) {
                        crate::minanim::set_enabled(d.cfg.lamp());
                    }
                }
                ONLY_HERE => {
                    if d.edit_config(|cfg| cfg.only_this_display_apps = !cfg.only_this_display_apps) {
                        d.refresh();
                    }
                }
                k if (SHAPE0..SHAPE_END).contains(&k) => {
                    if d.edit_config(|cfg| cfg.icon_shape = IconShape::ALL[k - SHAPE0].1.into()) {
                        d.rebuild();
                    }
                }
                k if (STYLE0..STYLE_END).contains(&k) => {
                    if d.edit_config(|cfg| cfg.select_icon_style(IconStyle::ALL[k - STYLE0].1)) {
                        d.rebuild();
                    }
                }
                k if (MARK0..MARK0 + MARKS.len()).contains(&k) => {
                    if d.edit_config(|cfg| cfg.indicator_style = MARKS[k - MARK0].0.into()) {
                        d.rebuild();
                    }
                }
                _ => return false,
            }
            true
        }

        let mut tasks: Vec<crate::jumplist::Task> = Vec::new();
        let displays = list_displays();
        if item.is_none() {
            self.reload_config();
        }
        self.hide_preview();
        self.on_mouse_leave();
        let cmd = {
            use crate::menu::Entry;
            let mut e = Vec::new();
            let mut centre = None;
            if let Some(i) = item.filter(|&i| self.items[i].bin) {
                // The Recycle Bin's own menu.
                let full = crate::filedrop::bin_full().unwrap_or(true);
                e.push(Entry::Header("Recycle Bin".into()));
                e.push(Entry::item(OPEN, "Open", Some('\u{E8A7}')));
                e.push(Entry::Item { id: BIN_EMPTY, text: "Empty Recycle Bin".into(), glyph: Some('\u{E74D}'), mark: crate::menu::Mark::None, enabled: full, indent: false });
                e.push(Entry::Separator);
                e.push(Entry::item(BIN_HIDE, "Remove from dock", Some('\u{E77A}')));
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(self.hwnd, &mut wr);
                }
                centre = self.rest.centers.get(i).map(|c| wr.left + *c as i32);
            } else if let Some(i) = item {
                let it = &self.items[i];
                let n = it.windows.len();
                // "Steam (2)" is just a second copy of a shortcut: show "Steam".
                let name = match it.name.rsplit_once(" (") {
                    Some((base, tail)) if tail.ends_with(')') && tail[..tail.len() - 1].chars().all(|c| c.is_ascii_digit()) => base.to_string(),
                    _ => it.name.clone(),
                };
                e.push(Entry::Header(name));
                // The app's own jump list (Library, Store, recent items…), in the dock's style.
                let target = apps::resolve_target(&it.launch);
                let lines = crate::jumplist::for_program(&target);
                if !lines.is_empty() {
                    for line in lines {
                        match line {
                            crate::jumplist::Line::Group(g) => e.push(Entry::Label(g)),
                            crate::jumplist::Line::Separator => e.push(Entry::Separator),
                            crate::jumplist::Line::Task(t) => {
                                e.push(Entry::item(TASK0 + tasks.len(), &t.title, None));
                                tasks.push(t);
                            }
                        }
                    }
                    e.push(Entry::Separator);
                }
                e.push(Entry::item(OPEN, if n > 0 { "New window" } else { "Open" }, Some(if n > 0 { '\u{E78B}' } else { '\u{E8A7}' })));
                if it.pin_index.is_some() {
                    e.push(Entry::item(UNPIN, "Unpin from dock", Some('\u{E77A}')));
                } else {
                    e.push(Entry::item(PIN, "Keep in dock", Some('\u{E718}')));
                }
                if n > 0 {
                    let text = if n == 1 { "Close window".to_string() } else { format!("Close all {n} windows") };
                    e.push(Entry::Separator);
                    e.push(Entry::item(CLOSE, &text, Some('\u{E8BB}')));
                }
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(self.hwnd, &mut wr);
                }
                centre = self.rest.centers.get(i).map(|c| wr.left + *c as i32);
            } else {
                e = dock_entries(self);
            }
            // The dock's own menu stays open while its switches and choices are flipped.
            let keep: Option<fn(&mut Dock, usize) -> Option<Vec<Entry>>> = if item.is_none() { Some(|d, k| toggle(d, k).then(|| dock_entries(d))) } else { None };
            let picked = self.run_menu(e, centre, keep);
            if !self.hovering {
                self.schedule_tuck();
            }
            picked.unwrap_or(0)
        };
        match (cmd, item) {
            (k, Some(_)) if k >= TASK0 && k - TASK0 < tasks.len() => crate::jumplist::run(&tasks[k - TASK0]),
            (OPEN, Some(i)) => self.launch(i),
            (BIN_EMPTY, Some(_)) => crate::filedrop::empty_bin(self.hwnd),
            (BIN_HIDE, Some(_)) => {
                if self.edit_config(|cfg| cfg.recycle_bin = false) {
                    self.rebuild();
                }
            }
            (PIN, Some(i)) => {
                let it = &self.items[i];
                let entry = PinnedApp { name: it.name.clone(), path: it.launch.clone(), args: it.args.clone(), ..PinnedApp::default() };
                if self.edit_config(|cfg| cfg.pinned.push(entry)) {
                    self.refresh();
                }
            }
            (UNPIN, Some(i)) => {
                if let Some(p) = self.items[i].pin_index {
                    if p < self.cfg.pinned.len() && self.edit_config(|cfg| { cfg.pinned.remove(p); }) {
                        self.refresh();
                    }
                }
            }
            (CLOSE, Some(i)) => self.items[i].windows.iter().for_each(|w| apps::close(*w)),
            (CUSTOMIZE, _) => crate::settings::open(&self.gfx.engine()),
            (k, None) if toggle(self, k) => {}
            (QUIT, _) => unsafe { PostQuitMessage(0) },
            (RESTART, _) => unsafe {
                crate::RESTART.store(true, std::sync::atomic::Ordering::Relaxed);
                PostQuitMessage(0)
            },
            (DISPLAY_MAIN, _) => self.set_display("main".into()),
            (DISPLAY_ALL, _) => self.set_display("all".into()),
            (n, _) if n >= DISPLAY_N && n < DISPLAY_N + displays.len() => self.set_display((n - DISPLAY_N + 1).to_string()),
            _ => {}
        }
    }

    /// Applies an edit only after it has reached disk.
    fn edit_config(&mut self, edit: impl FnOnce(&mut Config)) -> bool {
        // Settings (or another dock) saved since this dock last read the file (a menu or a drag
        // holds reloads back): this change was worked out from the older copy (which app is
        // where, which side a widget is on), so it isn't saved over theirs. It's dropped, and
        // the reload waiting to run shows their file. A file with a mistake in it (edited by
        // hand) isn't saved over either: that would throw the person's edits away. They're told.
        let on_disk = std::fs::read_to_string(config::config_path()).ok();
        match config::may_save(on_disk.as_deref(), &self.cfg_text) {
            config::SaveCheck::Ok => {}
            config::SaveCheck::ChangedElsewhere => return false,
            config::SaveCheck::Broken => {
                let error = std::io::Error::other("config.json has a mistake in it, so the change wasn't saved over it. Fix the mistake (or undo your edit) and try again.");
                config::report_save_error(self.hwnd, &error);
                return false;
            }
        }
        let mut next = self.cfg.clone();
        edit(&mut next);
        match next.save() {
            Ok(text) => {
                self.cfg = next;
                self.cfg_text = text;
                true
            }
            Err(error) => {
                config::report_save_error(self.hwnd, &error);
                false
            }
        }
    }

    /// An app icon, a widget or a tray icon is being dragged (a reload waits for the drop).
    pub fn dragging(&self) -> bool {
        self.drag.is_some() || self.widget_held.is_some() || self.status.as_ref().is_some_and(|s| s.tray_drag.is_some())
    }

    /// Called (debounced) when config.json changes on disk.
    pub fn reload_config(&mut self) {
        let (cfg, text) = Config::load();
        if text == self.cfg_text {
            return;
        }
        // If only the pinned list changed (e.g. another dock pinned an app), update in place
        // so icons glide instead of the whole dock being rebuilt.
        let looks_same = Config { pinned: Vec::new(), ..cfg.clone() } == Config { pinned: Vec::new(), ..self.cfg.clone() };
        crate::minanim::set_enabled(cfg.lamp());
        crate::minanim::set_genie(cfg.lamp_style.trim().eq_ignore_ascii_case("genie"));
        self.cfg = cfg;
        self.cfg_text = text;
        if looks_same {
            self.refresh();
        } else {
            self.rebuild();
        }
    }

    /// Saves which display(s) get a dock and asks the controller to add/remove docks.
    fn set_display(&mut self, value: String) {
        if !self.edit_config(|cfg| cfg.display = value) {
            return;
        }
        let ctl = HWND(CONTROLLER_HWND.load(std::sync::atomic::Ordering::Relaxed) as _);
        unsafe {
            let _ = PostMessageW(ctl, WM_APP_SYNC_DOCKS, WPARAM(0), LPARAM(0));
        }
    }
}

struct BounceWindow {
    hwnd: HWND,
    _gfx: Gfx,
    sprite: SpriteVisual,
}

impl BounceWindow {
    fn new(dock: &Gfx, slot: &ContainerVisual, sprite: &SpriteVisual) -> Result<Self> {
        let mut rect = RECT::default();
        let hwnd = unsafe {
            GetWindowRect(dock.hwnd, &mut rect)?;
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("STATIC"), PCWSTR::null(), WS_POPUP,
                rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top,
                dock.hwnd, None, None, None,
            )?
        };
        let result = (|| {
            // A layered, transparent window lets input reach windows in other processes.
            // The compositor supplies the artwork and the ordinary dock keeps its input region.
            unsafe {
                SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
                let mut affinity = 0;
                if GetWindowDisplayAffinity(dock.hwnd, &mut affinity).is_ok() && affinity == WDA_EXCLUDEFROMCAPTURE.0 {
                    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                }
            }
            let gfx = Gfx::new(&dock.engine(), hwnd)?;
            let c = &gfx.compositor;
            let proxy = c.CreateContainerVisual()?;
            proxy.SetSize(slot.Size()?)?;
            proxy.SetCenterPoint(slot.CenterPoint()?)?;
            for (dst, src, properties) in [
                (&gfx.root, &dock.root, &["Offset", "Opacity"][..]),
                (&proxy, slot, &["Offset", "Scale", "Opacity"][..]),
            ] {
                for property in properties {
                    let animation = c.CreateExpressionAnimationWithExpression(&HSTRING::from(format!("source.{property}")))?;
                    animation.SetReferenceParameter(&HSTRING::from("source"), src)?;
                    dst.StartAnimation(&HSTRING::from(*property), &animation)?;
                }
            }
            let icon = c.CreateSpriteVisual()?;
            icon.SetSize(sprite.Size()?)?;
            icon.SetBrush(&sprite.Brush()?)?;
            proxy.Children()?.InsertAtTop(&icon)?;
            gfx.root.Children()?.InsertAtTop(&proxy)?;
            Ok(Self { hwnd, _gfx: gfx, sprite: icon })
        })();
        if result.is_err() {
            unsafe { let _ = DestroyWindow(hwnd); }
        }
        result
    }
}

impl Drop for BounceWindow {
    fn drop(&mut self) {
        unsafe { let _ = DestroyWindow(self.hwnd); }
    }
}

impl Item {
    fn end_bounce(&mut self) {
        self.bounce_until = None;
        if let Some(overlay) = self.bounce_window.take() {
            let _ = self.sprite.SetIsVisible(true);
            drop(overlay);
        }
    }
}

fn bounce_settle_delay(end: std::time::Instant, now: std::time::Instant) -> Option<u32> {
    // Give the compositor two frames at 60 Hz to present the final resting position.
    let end = end + std::time::Duration::from_millis(34);
    (end > now).then(|| end.duration_since(now).as_millis() as u32 + 1)
}

fn start_bounce(c: &Compositor, sprite: &SpriteVisual, base: f32, rest: Vector3, until: &mut Option<std::time::Instant>, now: std::time::Instant) -> Result<()> {
    // Rapid clicks leave the current bounce playing. The clock allows a new bounce as soon as
    // the previous sequence is due to finish, regardless of when the compositor retires it.
    if until.is_some_and(|end| now < end) {
        return Ok(());
    }
    let (frames, total) = crate::motion::bounce_path(base);
    let duration = total.round() as u32;
    let linear = c.CreateLinearEasingFunction()?;
    // Keep the original resting position even if a previous animation moved the sprite.
    let size = sprite.Size()?;
    sprite.SetCenterPoint(v3(size.X / 2.0, size.Y, 0.0))?;
    let up = c.CreateVector3KeyFrameAnimation()?;
    let squash = c.CreateVector3KeyFrameAnimation()?;
    for &(t, y, sx, sy) in &frames {
        up.InsertKeyFrameWithEasingFunction(t, v3(rest.X, rest.Y + y, rest.Z), &linear)?;
        squash.InsertKeyFrameWithEasingFunction(t, v3(sx, sy, 1.0), &linear)?;
    }
    for (prop, a) in [(HSTRING::from("Offset"), &up), (HSTRING::from("Scale"), &squash)] {
        a.SetDuration(ms(duration))?;
        a.SetStopBehavior(AnimationStopBehavior::SetToFinalValue)?;
        sprite.StartAnimation(&prop, a)?;
    }
    *until = Some(now + std::time::Duration::from_millis(u64::from(duration)));
    Ok(())
}

#[cfg(test)]
mod bounce_tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    #[test]
    fn the_overlay_waits_for_the_bounce_and_the_final_compositor_frame() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let end = now + Duration::from_millis(300);
        assert_eq!(bounce_settle_delay(end, now), Some(335));
        assert_eq!(bounce_settle_delay(end, end), Some(35));
        assert_eq!(bounce_settle_delay(end, end + Duration::from_millis(34)), None);
    }

    #[test]
    #[ignore = "requires a Windows desktop compositor"]
    fn the_click_through_layer_keeps_an_existing_bounce_until_it_finishes() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let engine = crate::gfx::Engine::new().unwrap();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE,
                w!("STATIC"), PCWSTR::null(), WS_POPUP, -30000, -30000, 180, 130,
                None, None, None, None,
            ).unwrap()
        };
        let gfx = Gfx::new(&engine, hwnd).unwrap();
        let slot = gfx.compositor.CreateContainerVisual().unwrap();
        let sprite = gfx.compositor.CreateSpriteVisual().unwrap();
        let brush = gfx.compositor.CreateColorBrushWithColor(color((70, 200, 120, 255))).unwrap();
        sprite.SetBrush(&brush).unwrap();
        sprite.SetSize(v2(32.0, 32.0)).unwrap();
        let overlay = BounceWindow::new(&gfx, &slot, &sprite).unwrap();
        unsafe {
            let pass_through = (WS_EX_LAYERED | WS_EX_TRANSPARENT).0 as isize;
            assert_eq!(GetWindowLongPtrW(overlay.hwnd, GWL_EXSTYLE) & pass_through, pass_through);
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & pass_through, 0);
            let _ = ShowWindow(overlay.hwnd, SW_SHOWNOACTIVATE);
        }

        let c = &gfx.compositor;
        let rest = v3(0.0, 0.0, 0.0);
        let now = std::time::Instant::now();
        let mut until = None;
        start_bounce(c, &overlay.sprite, 32.0, rest, &mut until, now).unwrap();
        let end = until.unwrap();
        for n in 1..=12 {
            let at = now + std::time::Duration::from_millis(n * 30);
            start_bounce(c, &overlay.sprite, 32.0, rest, &mut until, at).unwrap();
            assert_eq!(until, Some(end));
        }
        start_bounce(c, &overlay.sprite, 32.0, rest, &mut until, end).unwrap();
        assert!(until.unwrap() > end);

        drop(overlay);
        drop(gfx);
        unsafe { DestroyWindow(hwnd).unwrap(); }
    }
}

struct ItemSpec {
    key: String,
    name: String,
    launch: String,
    args: String,
    icon_paths: Vec<String>,
    target: Target,
    pin_index: Option<usize>,
    bin: bool,
}

impl ItemSpec {
    fn pinned(i: usize, p: &PinnedApp) -> ItemSpec {
        ItemSpec {
            // Keyed by path (not position) so a reordered icon keeps its visual and glides.
            key: format!("pin:{}", p.path.to_lowercase()),
            name: if p.name.is_empty() && crate::folders::is_folder(p) { "Folder".into() } else if p.name.is_empty() { p.path.clone() } else { p.name.clone() },
            launch: p.path.clone(),
            args: p.args.clone(),
            icon_paths: vec![p.path.clone()],
            target: if crate::folders::is_folder(p) { Target::default() } else { apps::resolve_target(&p.path) },
            pin_index: Some(i),
            bin: false,
        }
    }
}

/// The pinned spot for a drop at `x`, from `l`, where the icons are without the gap (so the gap
/// opening doesn't move the spot it's for).
fn drop_gap(items: &[Item], l: &Layout, x: f32) -> usize {
    let mut pinned: Vec<(usize, f32)> = items.iter().enumerate().filter_map(|(i, it)| it.pin_index.map(|p| (p, l.centers[i]))).collect();
    pinned.sort_by_key(|(p, _)| *p);
    let centres: Vec<f32> = pinned.into_iter().map(|(_, c)| c).collect();
    crate::filedrop::drop_slot(&centres, x)
}

fn target_matches(t: &Target, w: &WinInfo) -> bool {
    if let (Some(a), Some(b)) = (&t.aumid, &w.aumid) {
        if a == b {
            return true;
        }
    }
    if t.exe.as_ref().is_some_and(|e| !e.is_empty() && *e == w.exe) {
        return true;
    }
    // Same program file name: covers apps launched through an updater or kept in versioned folders.
    t.exe_name.as_ref().is_some_and(|n| !n.is_empty() && n != "update.exe" && *n == apps::file_name(&w.exe))
}

// ---------------------------------------------------------------- live values

/// Makes `property` of `target` follow `expr`, evaluated by the compositor every frame.
fn bind<T: Interface>(c: &Compositor, target: &T, property: &str, expr: &str, refs: &[(&str, &CompositionPropertySet)]) -> Result<()> {
    let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from(expr))?;
    for (name, set) in refs {
        ex.SetReferenceParameter(&HSTRING::from(*name), *set)?;
    }
    target.cast::<CompositionObject>()?.StartAnimation(&HSTRING::from(property), &ex)
}

/// A widget's new picture coming in as its `f.P` goes from 0 to 1, and the one before going.
const TAKEOVER_IN: &str = "Clamp(f.P * 1.6, 0, 1)";
const TAKEOVER_OUT: &str = "1 - Clamp(f.P * 1.6, 0, 1)";

/// The new picture slides in from `f.D` px away (below if more than zero) as the one before
/// slides off the other way. Both follow the same `f.P`, so swapping which brush is which
/// mid-way carries on smoothly.
fn bind_takeover(c: &Compositor, incoming: &CompositionSurfaceBrush, outgoing: &CompositionSurfaceBrush, fx: &CompositionPropertySet) -> Result<()> {
    bind(c, incoming, "Offset", "Vector2(0, f.D * (1 - f.P))", &[("f", fx)])?;
    bind(c, outgoing, "Offset", "Vector2(0, -f.D * f.P)", &[("f", fx)])
}

/// Writes a live value immediately (shown on the next frame).
fn set(p: &CompositionPropertySet, name: &str, v: f32) {
    let _ = p.InsertScalar(&HSTRING::from(name), v);
}

/// Jumps a live value to `v`, cancelling any glide in progress.
fn snap(p: &CompositionPropertySet, name: &str, last: &mut f32, v: f32) {
    let n = HSTRING::from(name);
    let _ = p.StopAnimation(&n);
    let _ = p.InsertScalar(&n, v);
    *last = v;
}

fn animate_folder_drop(c: &Compositor, props: &CompositionPropertySet, name: &str, start: f32, end: f32, duration: u32) {
    let run = || -> Result<()> {
        let animation = c.CreateScalarKeyFrameAnimation()?;
        let ease = c.CreateCubicBezierEasingFunction(v2(0.2, 0.75), v2(0.25, 1.0))?;
        animation.InsertKeyFrame(0.0, start)?;
        animation.InsertKeyFrameWithEasingFunction(1.0, end, &ease)?;
        animation.SetDuration(ms(duration.saturating_mul(2)))?;
        props.StartAnimation(&HSTRING::from(name), &animation)
    };
    let _ = run();
}

/// Glides a live value to `v` (from wherever it is now). Does nothing if already heading there.
/// Like `glide`, with its own easing curve (the cubic Bezier's two control points).
fn glide_eased(c: &Compositor, p: &CompositionPropertySet, name: &str, last: &mut f32, v: f32, duration_ms: u32, curve: ((f32, f32), (f32, f32))) {
    *last = v;
    let run = || -> Result<()> {
        let ease = c.CreateCubicBezierEasingFunction(v2(curve.0.0, curve.0.1), v2(curve.1.0, curve.1.1))?;
        let a = c.CreateScalarKeyFrameAnimation()?;
        a.InsertKeyFrameWithEasingFunction(1.0, v, &ease)?;
        a.SetDuration(ms(duration_ms))?;
        p.StartAnimation(&HSTRING::from(name), &a)
    };
    if run().is_err() {
        snap(p, name, last, v);
    }
}

fn glide(c: &Compositor, p: &CompositionPropertySet, name: &str, last: &mut f32, v: f32, duration_ms: u32) {
    glide_on(c, p, name, last, v, duration_ms, dock_spring());
}

/// Like `glide`, without the give: for the dock's own edges, which must not pass the area kept
/// for them (see `set_rest_region`).
fn glide_firm(c: &Compositor, p: &CompositionPropertySet, name: &str, last: &mut f32, v: f32, duration_ms: u32) {
    static S: std::sync::OnceLock<(Vec<(f32, f32)>, f32)> = std::sync::OnceLock::new();
    glide_on(c, p, name, last, v, duration_ms, S.get_or_init(|| crate::morph::spring(1.0, 320.0)));
}

fn glide_on(c: &Compositor, p: &CompositionPropertySet, name: &str, last: &mut f32, v: f32, duration_ms: u32, spring: &(Vec<(f32, f32)>, f32)) {
    if (*last - v).abs() < 0.01 {
        return;
    }
    // The picture has already been redrawn at the new width. Move its glass and all adjoining
    // edges to the same layout in this frame. The springs resume as soon as the grip is released.
    if duration_ms == 0 || crate::widgets::resize_held() {
        snap(p, name, last, v);
        return;
    }
    *last = v;
    // On a spring with a little give, from wherever it is now (so a change mid-way turns round
    // smoothly). It takes as long as the spring needs, scaled by the dock's speed setting
    // (140 ms, the default, is the spring's own pace).
    let (frames, total) = spring;
    let run = || -> Result<()> {
        let linear = c.CreateLinearEasingFunction()?;
        let a = c.CreateScalarKeyFrameAnimation()?;
        for &(t, x) in frames.iter().skip(1) {
            a.InsertExpressionKeyFrameWithEasingFunction(t, &HSTRING::from(format!("this.StartingValue + ({v:.3} - this.StartingValue) * {x:.5}")), &linear)?;
        }
        a.SetDuration(ms((total * duration_ms as f32 / 140.0).round().max(1.0) as u32))?;
        p.StartAnimation(&HSTRING::from(name), &a)
    };
    if run().is_err() {
        snap(p, name, last, v);
    }
}

/// The spring things on the dock slide on (worked out once).
fn dock_spring() -> &'static (Vec<(f32, f32)>, f32) {
    static S: std::sync::OnceLock<(Vec<(f32, f32)>, f32)> = std::sync::OnceLock::new();
    S.get_or_init(|| crate::morph::spring(0.7, 320.0))
}

pub fn startup_enabled() -> bool {
    crate::startup::enabled()
}

/// Turns starting with Windows on or off, the way chosen in Settings (see `startup`).
pub fn set_startup(on: bool) {
    crate::startup::set(on);
}

pub const START_MENU_SHORTCUT: &str = "Not Another Dock.lnk";
pub const LEGACY_START_MENU_SHORTCUT: &str = "Harbor Dock.lnk";

pub fn start_menu_directory() -> Option<std::path::PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| {
        std::path::PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs")
    })
}

/// Puts Not Another Dock in the Start menu (that's where Windows search finds apps), and keeps the
/// shortcut, and the start-with-Windows entry if it's on, pointing at this copy of the program.
/// COM must be set up on this thread.
pub fn register_app() {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    let Ok(exe) = std::env::current_exe() else { return };
    let exe_s = exe.display().to_string();
    crate::startup::refresh();
    let Some(programs) = start_menu_directory() else { return };
    let link_path = programs.join(START_MENU_SHORTCUT);
    let legacy_link = programs.join(LEGACY_START_MENU_SHORTCUT);
    let link_h = HSTRING::from(link_path.display().to_string());
    unsafe {
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return };
        let Ok(file) = link.cast::<IPersistFile>() else { return };
        // Already there and pointing here: nothing to do.
        if link_path.exists() && file.Load(&link_h, STGM_READ).is_ok() {
            let mut buf = [0u16; 1024];
            if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_ok() {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&buf[..len]).eq_ignore_ascii_case(&exe_s) {
                    let _ = std::fs::remove_file(&legacy_link);
                    return;
                }
            }
        }
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return };
        let _ = link.SetPath(&HSTRING::from(exe_s.as_str()));
        if let Some(dir) = exe.parent() {
            let _ = link.SetWorkingDirectory(&HSTRING::from(dir.display().to_string()));
        }
        let _ = link.SetDescription(w!("A macOS-style dock for Windows"));
        let _ = link.SetIconLocation(&HSTRING::from(exe_s.as_str()), 0);
        if let Ok(file) = link.cast::<IPersistFile>() {
            if file.Save(&link_h, true).is_ok() {
                let _ = std::fs::remove_file(&legacy_link);
            }
        }
    }
}

// -------------------------------------------------------------------- now playing

// -------------------------------------------------------------------- widgets

/// A widget held down with the left button.
#[derive(Clone)]
enum Held {
    /// Pressed on part of it; not moved yet (a click, or a move after 6 px).
    Press { i: usize, x0: f32, dx: f32 },
    /// A slider in it has the drag.
    Slider(usize),
    /// Being moved: its slot, the mouse's distance from its left edge, where its left edge
    /// is now, and the order before (to put back).
    Move { n: u32, dx: f32, left: f32, before: Vec<(crate::widgets::Strip, crate::widgets::WidgetId)> },
    /// Being made wider or narrower: which, and the mouse x and its width at the start.
    /// `left`: the left edge was grabbed (dragging it left makes the widget wider).
    Resize { i: usize, x0: f32, w0: f32, left: bool },
}

thread_local! {
    /// The widget whose right-click menu is open.
    static MENU_WIDGET: std::cell::Cell<Option<crate::widgets::WidgetId>> = const { std::cell::Cell::new(None) };
    /// The widget whose list is open (by its place), kept up to date by `TIMER_LIST`.
    static LIST_WIDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

thread_local! {
    /// The mouse is on a widget's edge (or resizing one): the left-right arrows.
    static GRIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the dock's pointer should be the left-right arrows (WM_SETCURSOR).
pub fn grip_cursor() -> bool {
    GRIP.with(|g| g.get())
}

/// What a widget is drawn with: sized with the dock, like the clock.
fn widget_ctx<'a>(gfx: &'a Gfx, cfg: &'a Config, m: &Metrics, c: &'a Compositor, hover: Option<usize>, pressed: Option<usize>, width: Option<f32>) -> crate::widgets::Ctx<'a> {
    let k = ((cfg.icon_size + 2.0 * cfg.padding) / (52.0 + 2.0 * 9.0)).clamp(0.6, 1.4);
    crate::widgets::Ctx { gfx, c, cfg, h: m.plate_h, s: m.s * k, radius: (cfg.corner_radius * m.s).min(m.plate_h / 2.0), light: cfg.glass().light, hover, pressed, width }
}

impl Dock {
    /// What the widgets show changed (or the settings did): bring the ones that should show,
    /// in their places, and take the rest away.
    pub fn widgets_changed(&mut self) {
        // Mid-move or mid-resize: only what they show changes now; the rest when let go.
        if matches!(self.widget_held, Some(Held::Move { .. } | Held::Resize { .. })) {
            for i in 0..self.widgets.len() {
                self.widgets[i].widget.update(&self.cfg);
                self.redraw_widget(i);
            }
            self.pin_moving();
            return;
        }
        crate::widgets::steam::keep_watching(self.cfg.steam_downloads, self.cfg.downloads_browsers);
        // A press or a slider drag in progress carries over (by widget, as places may shift).
        let held_id = match &self.widget_held {
            Some(Held::Press { i, .. } | Held::Slider(i)) => self.widgets.get(*i).map(|w| w.widget.id()),
            _ => None,
        };
        let order = crate::widgets::order(&self.cfg);
        let mut old = std::mem::take(&mut self.widgets);
        let mut changed = false;
        for (strip, id) in order {
            let mut slot = match old.iter().position(|w| w.widget.id() == id) {
                Some(i) => {
                    let mut slot = old.remove(i);
                    if !slot.widget.update(&self.cfg) {
                        self.drop_slot(&slot);
                        changed = true;
                        continue;
                    }
                    slot
                }
                None => {
                    let Some(mut widget) = crate::widgets::make(id) else { continue };
                    if !widget.update(&self.cfg) {
                        continue;
                    }
                    let Ok(slot) = self.make_slot(widget, strip) else { continue };
                    changed = true;
                    slot
                }
            };
            if slot.strip != strip {
                slot.strip = strip;
                changed = true;
            }
            self.widgets.push(slot);
        }
        for slot in old {
            self.drop_slot(&slot);
            changed = true;
        }
        let now = held_id.and_then(|id| self.widgets.iter().position(|w| w.widget.id() == id));
        self.widget_held = match (self.widget_held.take(), now) {
            (Some(Held::Press { x0, dx, .. }), Some(i)) => Some(Held::Press { i, x0, dx }),
            (Some(Held::Slider(_)), Some(i)) => Some(Held::Slider(i)),
            (held, _) => {
                if held.is_some() {
                    crate::widgets::set_resize_held(false);
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                None
            }
        };
        for i in 0..self.widgets.len() {
            changed |= self.redraw_widget(i);
        }
        if changed {
            self.relayout_islands();
        }
    }

    /// A new widget's background or separator, and its picture (they fade in).
    fn make_slot(&mut self, mut widget: Box<dyn crate::widgets::Widget>, strip: crate::widgets::Strip) -> Result<crate::widgets::slot::WidgetSlot> {
        let m = self.metrics();
        let c = self.gfx.compositor.clone();
        let g = self.g.clone().ok_or_else(|| Error::from(E_FAIL))?;
        let n = self.slot_seq;
        self.slot_seq += 1;
        let mid = self.win_w / 2.0;
        for (k, v) in [("L", mid), ("M", 0.0), ("W", 1.0)] {
            g.InsertScalar(&HSTRING::from(format!("W{n}{k}")), v)?;
        }
        let offset = format!("Vector3({}, {}, 0)", crate::widgets::slot::WidgetSlot::left_expr(n), m.win_h - m.plate_h);
        let island = if self.cfg.pill_spacing == 0.0 {
            g.InsertScalar(&HSTRING::from(format!("W{n}J")), 0.0)?;
            self.pill_separator(&g, &format!("g.W{n}W * g.W{n}J"))?
        } else {
            self.glass()?
        };
        bind(&c, &island, "Size", &format!("Vector2(g.W{n}W, {})", m.plate_h), &[("g", &g)])?;
        bind(&c, &island, "Offset", &offset, &[("g", &g)])?;
        // Its picture, and the one before (the ghost) while a new one slides or fades in over it.
        let surface = self.gfx.new_surface(1.0, m.plate_h)?;
        let spare = self.gfx.new_surface(1.0, m.plate_h)?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
        let spare_brush = c.CreateSurfaceBrushWithSurface(&spare)?;
        // Drawn at their own size, centred across (in glass gliding wider or narrower, or
        // stretched past its limits, the picture stays in the middle and isn't squeezed).
        for b in [&brush, &spare_brush] {
            b.SetStretch(CompositionStretch::None)?;
            b.SetHorizontalAlignmentRatio(0.5)?;
            b.SetVerticalAlignmentRatio(0.0)?;
        }
        let sprite = c.CreateSpriteVisual()?;
        sprite.SetBrush(&brush)?;
        sprite.SetSize(v2(1.0, m.plate_h))?;
        bind(&c, &sprite, "Offset", &offset, &[("g", &g)])?;
        // As wide as its glass (which glides), so the picture never shows outside it.
        bind(&c, &sprite, "Size", &format!("Vector2(g.W{n}W, {})", m.plate_h), &[("g", &g)])?;
        let ghost = c.CreateSpriteVisual()?;
        ghost.SetBrush(&spare_brush)?;
        ghost.SetSize(v2(1.0, m.plate_h))?;
        bind(&c, &ghost, "Offset", &offset, &[("g", &g)])?;
        bind(&c, &ghost, "Size", &format!("Vector2(g.W{n}W, {})", m.plate_h), &[("g", &g)])?;
        let fx = c.CreatePropertySet()?;
        fx.InsertScalar(&HSTRING::from("P"), 1.0)?;
        fx.InsertScalar(&HSTRING::from("D"), 0.0)?;
        bind(&c, &sprite, "Opacity", TAKEOVER_IN, &[("f", &fx)])?;
        bind(&c, &ghost, "Opacity", TAKEOVER_OUT, &[("f", &fx)])?;
        bind_takeover(&c, &brush, &spare_brush, &fx)?;
        widget.attach(&c, &sprite)?;
        if let Some(label) = &self.label {
            self.gfx.root.Children()?.InsertBelow(&island, label)?;
            self.gfx.root.Children()?.InsertBelow(&ghost, label)?;
            self.gfx.root.Children()?.InsertBelow(&sprite, label)?;
        }
        // Comes in softly.
        let mut fx_until = None;
        if self.cfg.dock_ms() > 0 {
            let d = self.cfg.dock_ms().max(180);
            let fade = c.CreateScalarKeyFrameAnimation()?;
            fade.InsertKeyFrame(0.0, 0.0)?;
            fade.InsertKeyFrame(1.0, 1.0)?;
            fade.SetDuration(ms(d))?;
            island.StartAnimation(&HSTRING::from("Opacity"), &fade)?;
            fx.StartAnimation(&HSTRING::from("P"), &fade)?;
            fx_until = Some(std::time::Instant::now() + std::time::Duration::from_millis(d as u64));
        }
        Ok(crate::widgets::slot::WidgetSlot {
            widget,
            strip,
            n,
            island,
            sprite,
            surface,
            drawn: String::new(),
            state: crate::widgets::slot::SlotState { drag_dx: None, w: 0.0, min: 0.0, max: 0.0 },
            zones: Vec::new(),
            hover: None,
            pressed: None,
            rest_l: f32::NAN,
            gw: f32::NAN,
            form: None,
            page: None,
            ghost,
            spare,
            brush,
            spare_brush,
            fx,
            fx_until,
            scroll_dir: 0,
            stretch: 0.0,
        })
    }

    fn drop_slot(&self, slot: &crate::widgets::slot::WidgetSlot) {
        if let Ok(children) = self.gfx.root.Children() {
            let _ = children.Remove(&slot.island);
            let _ = children.Remove(&slot.ghost);
            let _ = children.Remove(&slot.sprite);
        }
    }

    /// Draws widget `i` again (only if what it shows changed) and keeps its live parts in
    /// step. True if its width changed (the dock lays itself out again around it).
    fn redraw_widget(&mut self, i: usize) -> bool {
        let m = self.metrics();
        let c = self.gfx.compositor.clone();
        let resizing = matches!(self.widget_held, Some(Held::Resize { .. }));
        let dur = self.cfg.dock_ms();
        let glide_section = if self.cfg.pill_spacing == 0.0 { glide_firm } else { glide };
        let Some(slot) = self.widgets.get_mut(i) else { return false };
        let saved = self.cfg.widget_widths.get(slot.widget.id().key()).map(|w| crate::widgets::px(*w, m.s));
        // No hover highlight while it's being resized.
        let (hover, pressed) = if resizing { (None, None) } else { (slot.hover, slot.pressed) };
        if resizing {
            crate::widgets::mark_resizing();
        }
        let ctx = widget_ctx(&self.gfx, &self.cfg, &m, &c, hover, pressed, saved);
        let key = format!("{}|{}|{}|{:?}|{:?}|{:?}|{}|{}", slot.widget.key(&ctx), ctx.h, ctx.s, ctx.width, hover, pressed, ctx.light, slot.stretch);
        let mut grew = false;
        if key != slot.drawn {
            let now = std::time::Instant::now();
            // Scrolled on, or resized, while the last change is still coming in: finish it at once.
            if (slot.scroll_dir != 0 || resizing) && slot.fx_until.is_some_and(|t| t > now) {
                let _ = slot.fx.StopAnimation(&HSTRING::from("P"));
                let _ = slot.fx.InsertScalar(&HSTRING::from("P"), 1.0);
                slot.fx_until = None;
            }
            // Mid-change, the spare surface is still showing the picture going: draw over this one.
            let busy = slot.fx_until.is_some_and(|t| t > now);
            let target = if busy { slot.surface.clone() } else { slot.spare.clone() };
            if let Ok(drawn) = slot.widget.draw(&ctx, &target) {
                slot.drawn = key;
                // The new picture takes over: it shows on the widget, the last on the ghost.
                if !busy {
                    // Whatever came before is over (even if the compositor ran late).
                    let _ = slot.fx.StopAnimation(&HSTRING::from("P"));
                    let _ = slot.fx.InsertScalar(&HSTRING::from("P"), 1.0);
                    std::mem::swap(&mut slot.surface, &mut slot.spare);
                    std::mem::swap(&mut slot.brush, &mut slot.spare_brush);
                    let _ = slot.sprite.SetBrush(&slot.brush);
                    let _ = slot.ghost.SetBrush(&slot.spare_brush);
                    let _ = bind_takeover(&c, &slot.brush, &slot.spare_brush, &slot.fx);
                }
                slot.zones = drawn.zones;
                // Other items on show slide in (up when scrolled on); made wider or narrower, the
                // new layout crossfades rather than popping. Its own contents changing (a price
                // ticking, a battery starting to charge) just draws.
                let motion = if self.cfg.dock_ms() == 0 {
                    crate::widgets::slot::Motion::Off
                } else if crate::motion::reduced() {
                    crate::widgets::slot::Motion::Reduced
                } else {
                    crate::widgets::slot::Motion::Full
                };
                let before = slot.form.zip(slot.page);
                let how = if busy || slot.widget.moving() { crate::widgets::slot::Change::Still } else { crate::widgets::slot::change(before, (drawn.form, drawn.page), resizing, slot.scroll_dir, motion) };
                slot.scroll_dir = 0;
                let (dist, dur_ms) = match how {
                    crate::widgets::slot::Change::Slide(dir) => (dir as f32 * ctx.h, 420 * self.cfg.dock_ms() / 140),
                    crate::widgets::slot::Change::Fade => (0.0, if resizing { 160 } else { 260 } * self.cfg.dock_ms() / 140),
                    crate::widgets::slot::Change::Still => (0.0, 0),
                };
                if dur_ms > 0 {
                    let go = || -> Result<()> {
                        slot.fx.InsertScalar(&HSTRING::from("D"), dist)?;
                        let a = c.CreateScalarKeyFrameAnimation()?;
                        a.InsertKeyFrame(0.0, 0.0)?;
                        // Quick to leave, settling softly (like a flick coming to rest).
                        a.InsertKeyFrameWithEasingFunction(1.0, 1.0, &c.CreateCubicBezierEasingFunction(v2(0.2, 0.9), v2(0.1, 1.0))?)?;
                        a.SetDuration(ms(dur_ms))?;
                        slot.fx.StartAnimation(&HSTRING::from("P"), &a)
                    };
                    if go().is_ok() {
                        slot.fx_until = Some(now + std::time::Duration::from_millis(dur_ms as u64));
                    }
                }
                slot.page = Some(drawn.page);
                slot.form = Some(drawn.form);
                slot.state.min = drawn.min;
                slot.state.max = drawn.max;
                // Its glass: as wide as the picture, plus any rubber-band stretch.
                let glass_w = (drawn.w + slot.stretch).round().max(1.0);
                grew = glass_w != slot.state.w;
                slot.state.redrawn(glass_w);
                if let Some(g) = self.g.as_ref() {
                    let name = slot.width_name();
                    if slot.gw.is_nan() {
                        snap(g, &name, &mut slot.gw, glass_w);
                    } else {
                        glide_section(&c, g, &name, &mut slot.gw, glass_w, dur);
                    }
                }
            }
        }
        slot.widget.sync(&ctx);
        if slot.widget.moving() {
            self.flow_frames.start(self.hwnd, WM_APP_WIDGET_FRAME);
        }
        grew
    }

    /// A frame of widgets' parts moving (see `WM_APP_WIDGET_FRAME`).
    pub fn on_flow_frame(&mut self, generation: usize) {
        if !self.flow_frames.arrived(self.hwnd, WM_APP_WIDGET_FRAME, generation) {
            return;
        }
        let mut grew = false;
        for i in 0..self.widgets.len() {
            if self.widgets[i].widget.moving() {
                self.widgets[i].drawn.clear();
                grew |= self.redraw_widget(i);
            }
        }
        if grew {
            self.relayout_islands();
        }
        if !self.widgets.iter().any(|w| w.widget.moving()) {
            self.flow_frames.stop();
        }
    }

    /// An island came, went or changed width: lay the dock out again around it.
    fn relayout_islands(&mut self) {
        self.rest = self.compute(None);
        let mouse = self.hovering.then_some(self.mouse.0);
        self.apply(mouse);
        if !self.hovering {
            self.set_rest_region();
        } else {
            self.set_hover_region();
        }
    }

    /// The widget and part under (x, y), dock-window pixels.
    fn widget_at(&self, x: f32, y: f32) -> Option<(usize, Option<usize>)> {
        let m = self.metrics();
        if y < m.win_h - m.plate_h || y > m.win_h {
            return None;
        }
        self.widgets.iter().enumerate().find_map(|(i, w)| {
            let left = *self.layout.widget_left.get(i)?;
            (!left.is_nan() && x >= left && x < left + w.state.w).then(|| (i, w.zone_at(x - left)))
        })
    }

    fn update_widget_hover(&mut self, x: f32, y: f32) {
        let under = if self.hovering { self.widget_at(x, y) } else { None };
        let mut grew = false;
        for i in 0..self.widgets.len() {
            let zone = under.filter(|u| u.0 == i).and_then(|u| u.1);
            let w = &mut self.widgets[i];
            if w.hover != zone {
                w.hover = zone;
                if w.pressed != zone {
                    w.pressed = None;
                }
                grew |= self.redraw_widget(i);
            }
        }
        if grew {
            self.relayout_islands();
        }
    }

    /// Left button pressed on a widget: by its outer edge, resize it; on a slider, let the
    /// widget take the drag; anywhere else, show the part pressed (a click, or a move once the
    /// mouse goes 6 px). False if not on one.
    fn widget_press(&mut self, x: f32, y: f32) -> bool {
        let Some((i, zone)) = self.widget_at(x, y) else { return false };
        let m = self.metrics();
        let c = self.gfx.compositor.clone();
        let s = widget_ctx(&self.gfx, &self.cfg, &m, &c, None, None, None).s;
        let left = self.layout.widget_left[i];
        unsafe {
            SetCapture(self.hwnd);
        }
        if let Some((g, left_edge)) = self.on_grip(x, y) {
            if g == i {
                self.widget_held = Some(Held::Resize { i, x0: x, w0: self.widgets[i].state.w, left: left_edge });
                crate::widgets::set_resize_held(true);
                // The hover highlight goes at once.
                if self.redraw_widget(i) {
                    self.relayout_islands();
                }
                if let Some(l) = &self.label {
                    let _ = l.SetOpacity(0.0);
                }
                return true;
            }
        }
        if self.widgets[i].widget.on_press(x - left, y - (m.win_h - m.plate_h), s) {
            self.widget_held = Some(Held::Slider(i));
            return true;
        }
        self.widget_held = Some(Held::Press { i, x0: x, dx: x - left });
        self.widgets[i].pressed = zone;
        if self.redraw_widget(i) {
            self.relayout_islands();
        }
        true
    }

    /// The widget whose outer edge is under (x, y), give or take 6 px, and whether that's its left
    /// edge: dragging it makes the widget wider or narrower.
    fn on_grip(&self, x: f32, y: f32) -> Option<(usize, bool)> {
        let m = self.metrics();
        if !self.hovering || y < m.win_h - m.plate_h || y > m.win_h {
            return None;
        }
        let reach = 6.0 * m.s;
        self.widgets.iter().enumerate().find_map(|(i, w)| {
            let left = *self.layout.widget_left.get(i)?;
            if left.is_nan() || w.state.max <= w.state.min {
                return None;
            }
            // Only its outer edge (away from the apps): the edge you hold follows the mouse. Its
            // inner edge stays by the apps, so pulling it would move the other side instead.
            let outer_left = w.strip == crate::widgets::Strip::Left;
            if outer_left && (x - left).abs() <= reach {
                Some((i, true))
            } else if !outer_left && (x - (left + w.state.w)).abs() <= reach {
                Some((i, false))
            } else {
                None
            }
        })
    }

    /// The mouse moved with a widget held. True while the widget has the mouse (moving,
    /// resizing, or its slider).
    fn widget_drag_move(&mut self, x: f32, y: f32) -> bool {
        let m = self.metrics();
        match self.widget_held.clone() {
            None => {
                GRIP.with(|g| g.set(self.on_grip(x, y).is_some()));
                false
            }
            Some(Held::Slider(i)) => {
                // Kept up to date: if the drag loses the mouse, it ends here.
                self.mouse = (x, y);
                let left = self.layout.widget_left.get(i).copied().unwrap_or(0.0);
                if let Some(w) = self.widgets.get_mut(i) {
                    w.widget.on_drag(x - left);
                }
                true
            }
            Some(Held::Press { i, x0, dx }) => {
                if (x - x0).abs() < 6.0 * m.s || i >= self.widgets.len() {
                    return false;
                }
                // Picked up: it lifts and follows the mouse.
                let before: Vec<_> = self.widgets.iter().map(|w| (w.strip, w.widget.id())).collect();
                self.widgets[i].pressed = None;
                self.widgets[i].hover = None;
                self.redraw_widget(i);
                self.lift_widget(i, true);
                if let Some(l) = &self.label {
                    let _ = l.SetOpacity(0.0);
                }
                self.widget_held = Some(Held::Move { n: self.widgets[i].n, dx, left: x - dx, before });
                self.set_hover_region();
                self.widget_move_to(x);
                true
            }
            Some(Held::Move { .. }) => {
                if unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } as u16 & 0x8000 != 0 {
                    self.cancel_widget_move();
                    return true;
                }
                self.widget_move_to(x);
                true
            }
            Some(Held::Resize { i, x0, w0, left }) => {
                GRIP.with(|g| g.set(true));
                let Some(w) = self.widgets.get(i) else { return true };
                let width = crate::widgets::slot::resize_width(w0, x - x0, left, w.state.min, w.state.max);
                // Pulled past its narrowest or widest: it gives a little, like a rubber band.
                let give = crate::widgets::slot::stretch(w0, x - x0, left, w.state.min, w.state.max, 60.0 * m.s);
                let key = w.widget.id().key().to_string();
                self.cfg.widget_widths.insert(key, width / m.s);
                self.widgets[i].stretch = give;
                if self.redraw_widget(i) {
                    self.relayout_islands();
                }
                true
            }
        }
    }

    /// The widget being moved goes with the mouse; the others make room where it would land.
    fn widget_move_to(&mut self, x: f32) {
        let Some(Held::Move { n, dx, before, .. }) = self.widget_held.clone() else { return };
        let left = x - dx;
        self.widget_held = Some(Held::Move { n, dx, left, before });
        let Some(i) = self.widgets.iter().position(|w| w.n == n) else { return };
        let centres = |strip: crate::widgets::Strip| -> Vec<f32> {
            self.widgets
                .iter()
                .enumerate()
                .filter(|(k, w)| *k != i && w.strip == strip)
                .filter_map(|(k, w)| self.layout.widget_left.get(k).filter(|l| !l.is_nan()).map(|l| l + w.state.w / 2.0))
                .collect()
        };
        let (strip, at) = crate::widgets::slot::drop_target(
            &centres(crate::widgets::Strip::Left),
            &centres(crate::widgets::Strip::Right),
            self.rest.left,
            self.rest.right,
            left + self.widgets[i].state.w / 2.0,
        );
        // Where it would go in the whole list: after the `at`th of its new side.
        let slot = self.widgets.remove(i);
        let same: Vec<usize> = (0..self.widgets.len()).filter(|&k| self.widgets[k].strip == strip).collect();
        let to = match same.get(at) {
            Some(&k) => k,
            None => same.last().map_or(self.widgets.len(), |&k| k + 1),
        };
        let moved = to != i || slot.strip != strip;
        self.widgets.insert(to, slot);
        self.widgets[to].strip = strip;
        if moved {
            self.relayout_islands();
        } else {
            self.pin_moving();
        }
    }

    /// Keeps the widget being moved under the mouse (the layout would put it in its place).
    fn pin_moving(&mut self) {
        let Some(Held::Move { n, left, .. }) = self.widget_held else { return };
        let Some(g) = self.g.clone() else { return };
        if let Some(w) = self.widgets.iter_mut().find(|w| w.n == n) {
            let _ = w.island.SetIsVisible(self.cfg.pill_spacing != 0.0);
            let _ = w.sprite.SetIsVisible(true);
            snap(&g, &w.left_name(), &mut w.rest_l, left.round());
            set(&g, &w.mag_name(), 0.0);
        }
    }

    /// See `widget_wide_until`.
    fn widget_wide(&self) -> bool {
        matches!(self.widget_held, Some(Held::Move { .. })) || self.widget_wide_until.is_some_and(|t| std::time::Instant::now() < t)
    }

    /// A widget was let go: it may still be gliding in from past the dock's ends. The window stays
    /// wide until it's there, then fits the dock again.
    fn widget_landing(&mut self) {
        let (_, total) = dock_spring();
        let wait = (total * self.cfg.dock_ms() as f32 / 140.0).round() as u64 + 60;
        self.widget_wide_until = Some(std::time::Instant::now() + std::time::Duration::from_millis(wait));
        unsafe {
            SetTimer(self.hwnd, TIMER_REGION, wait as u32 + 20, None);
        }
    }

    /// Lifts a widget a little (picked up) or puts it back down.
    fn lift_widget(&mut self, i: usize, up: bool) {
        let m = self.metrics();
        let Some(w) = self.widgets.get(i) else { return };
        let k = if up { 1.06 } else { 1.0 };
        let centre = v3(w.state.w / 2.0, m.plate_h / 2.0, 0.0);
        let c = self.gfx.compositor.clone();
        // Picked up: it goes above the other widgets, so it passes over them, not under.
        if up {
            if let (Some(label), Ok(kids)) = (&self.label, self.gfx.root.Children()) {
                for v in [w.island.cast::<Visual>(), w.ghost.cast::<Visual>(), w.sprite.cast::<Visual>()].into_iter().flatten() {
                    let _ = kids.Remove(&v);
                    let _ = kids.InsertBelow(&v, label);
                }
            }
        }
        // It grows a little as it lifts and settles back as it's put down, on the dock's spring.
        let (frames, total) = dock_spring();
        let dur = (total * self.cfg.dock_ms() as f32 / 140.0).round().max(1.0) as u32;
        for v in [w.island.cast::<Visual>(), w.ghost.cast::<Visual>(), w.sprite.cast::<Visual>()].into_iter().flatten() {
            let _ = v.SetCenterPoint(centre);
            let run = || -> Result<()> {
                if self.cfg.dock_ms() == 0 || crate::motion::reduced() {
                    return Err(Error::from(E_FAIL));
                }
                let linear = c.CreateLinearEasingFunction()?;
                let a = c.CreateVector3KeyFrameAnimation()?;
                for &(t, x) in frames.iter().skip(1) {
                    a.InsertExpressionKeyFrameWithEasingFunction(t, &HSTRING::from(format!("this.StartingValue + (Vector3({k}, {k}, 1) - this.StartingValue) * {x:.5}")), &linear)?;
                }
                a.SetDuration(ms(dur))?;
                v.StartAnimation(&HSTRING::from("Scale"), &a)
            };
            if run().is_err() {
                let _ = v.SetScale(v3(k, k, 1.0));
            }
        }
    }

    /// Puts the widgets back as they were before the move began.
    fn cancel_widget_move(&mut self) {
        let Some(Held::Move { n, before, .. }) = self.widget_held.take() else { return };
        unsafe {
            let _ = ReleaseCapture();
        }
        self.reorder_widgets(&before);
        if let Some(i) = self.widgets.iter().position(|w| w.n == n) {
            self.lift_widget(i, false);
        }
        self.widget_landing();
        self.relayout_islands();
        self.widgets_changed();
    }

    fn reorder_widgets(&mut self, order: &[(crate::widgets::Strip, crate::widgets::WidgetId)]) {
        let mut old = std::mem::take(&mut self.widgets);
        for (strip, id) in order {
            if let Some(k) = old.iter().position(|w| w.widget.id() == *id) {
                let mut w = old.remove(k);
                w.strip = *strip;
                self.widgets.push(w);
            }
        }
        self.widgets.extend(old);
    }

    /// Left button released: a move or a resize ends (and is saved); a click if it's still on
    /// the part it was pressed on.
    fn widget_release(&mut self, x: f32, y: f32) -> bool {
        let Some(held) = self.widget_held.take() else { return false };
        crate::widgets::set_resize_held(false);
        unsafe {
            let _ = ReleaseCapture();
        }
        match held {
            Held::Slider(i) => {
                let left = self.layout.widget_left.get(i).copied().unwrap_or(0.0);
                if let Some(w) = self.widgets.get_mut(i) {
                    w.widget.on_release(x - left);
                }
            }
            Held::Move { n, before, .. } => {
                let m = self.metrics();
                // Let go well away from the dock: nothing moves.
                if y < m.win_h - 2.0 * m.plate_h || x < 0.0 || x > self.win_w {
                    self.widget_held = Some(Held::Move { n, dx: 0.0, left: 0.0, before });
                    self.cancel_widget_move();
                    return true;
                }
                if let Some(i) = self.widgets.iter().position(|w| w.n == n) {
                    self.lift_widget(i, false);
                }
                self.widget_landing();
                let order: Vec<_> = self.widgets.iter().map(|w| (w.strip, w.widget.id())).collect();
                if order != before {
                    // Widgets switched off keep their places for when they come back.
                    let entries = crate::widgets::merge_order(&self.cfg.widget_order, &order);
                    self.edit_config(|c| c.widget_order = entries);
                }
                self.relayout_islands();
                self.widgets_changed();
            }
            Held::Resize { i, .. } => {
                GRIP.with(|g| g.set(false));
                // Let go: any stretch springs back.
                if let Some(w) = self.widgets.get_mut(i) {
                    w.stretch = 0.0;
                }
                if self.redraw_widget(i) {
                    self.relayout_islands();
                }
                if let Some(w) = self.widgets.get(i) {
                    let key = w.widget.id().key().to_string();
                    let width = self.cfg.widget_widths.get(&key).copied();
                    self.edit_config(|c| {
                        if let Some(v) = width {
                            c.widget_widths.insert(key, v);
                        }
                    });
                }
                self.widgets_changed();
            }
            Held::Press { i, .. } => {
                if i >= self.widgets.len() {
                    return true;
                }
                let pressed = self.widgets[i].pressed.take();
                if self.redraw_widget(i) {
                    self.relayout_islands();
                }
                if let Some(zone) = pressed.filter(|&z| self.widget_at(x, y) == Some((i, Some(z)))) {
                    match self.widgets[i].widget.list(false) {
                        // A small list over the widget (several downloads, say): open the one picked.
                        Some(entries) => {
                            let mut wr = RECT::default();
                            unsafe {
                                let _ = GetWindowRect(self.hwnd, &mut wr);
                            }
                            let centre = wr.left + (self.layout.widget_left[i] + self.widgets[i].state.w / 2.0) as i32;
                            // Kept up to date while open.
                            LIST_WIDGET.with(|l| l.set(Some(i)));
                            unsafe {
                                SetTimer(self.hwnd, TIMER_LIST, 1000, None);
                            }
                            let picked = self.run_menu(entries, Some(centre), None);
                            unsafe {
                                let _ = KillTimer(self.hwnd, TIMER_LIST);
                            }
                            LIST_WIDGET.with(|l| l.set(None));
                            if let Some(id) = picked {
                                if let Some(w) = self.widgets.get_mut(i) {
                                    w.widget.picked(id);
                                }
                            }
                        }
                        None => self.widgets[i].widget.click(zone),
                    }
                }
            }
        }
        true
    }

    /// The mouse was taken away (another window, a menu): a move is undone, a resize kept.
    fn widget_lost_mouse(&mut self) {
        match self.widget_held {
            Some(Held::Move { .. }) => self.cancel_widget_move(),
            // A slider drag ends where the mouse last was, like letting go.
            Some(Held::Resize { .. } | Held::Slider(_)) => {
                let (x, y) = self.mouse;
                self.widget_release(x, y);
            }
            // A press that lost the mouse is no click (and mustn't turn into a move later).
            Some(Held::Press { i, .. }) => {
                self.widget_held = None;
                if i < self.widgets.len() {
                    self.widgets[i].pressed = None;
                    self.redraw_widget(i);
                }
            }
            None => {}
        }
    }

    /// Right-click on a widget: its menu. True if there was one under the mouse.
    fn widget_menu(&mut self, x: f32, y: f32) -> bool {
        let Some((i, _)) = self.widget_at(x, y) else { return false };
        let id = self.widgets[i].widget.id();
        let left = self.layout.widget_left[i];
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut wr);
        }
        let centre = wr.left + (left + self.widgets[i].state.w / 2.0) as i32;
        let entries = self.widget_menu_entries(id);
        let strip = self.widgets[i].strip;
        MENU_WIDGET.with(|m| m.set(Some(id)));
        let picked = self.run_menu(entries, Some(centre), Some(Dock::widget_option_picked));
        MENU_WIDGET.with(|m| m.set(None));
        match picked {
            Some(1) => crate::settings::open_widget(&self.gfx.engine(), id),
            Some(2) => {
                if self.edit_config(|c| crate::widgets::set_enabled(c, id, false)) {
                    self.widgets_changed();
                }
            }
            Some(k @ 100..300) => {
                // Ids are 100 + its place in WidgetId::ALL, so a menu refreshed meanwhile still means it.
                let Some(&new) = crate::widgets::WidgetId::ALL.get(k - 100) else { return true };
                if crate::widgets::enabled(&self.cfg, new) {
                    return true;
                }
                let is = |e: &String, w: crate::widgets::WidgetId| e.split_once(':').map_or(e.as_str(), |p| p.1).trim().eq_ignore_ascii_case(w.key());
                let showing: Vec<_> = self.widgets.iter().map(|w| (w.strip, w.widget.id())).collect();
                if self.edit_config(|c| {
                    // Switched on elsewhere since the menu opened (the file as it is now): left
                    // where it was put.
                    if crate::widgets::enabled(c, new) {
                        return;
                    }
                    // A widget showing with no saved place (switched on in Settings) gets one,
                    // so "after the one clicked" means where it really is. Places already
                    // saved are kept as the file has them (they may be newer than the dock).
                    if showing.iter().any(|(_, w)| !c.widget_order.iter().any(|e| is(e, *w))) {
                        let name = |e: &String| e.split_once(':').map_or(e.as_str(), |p| p.1).trim().to_ascii_lowercase();
                        let saved: Vec<String> = c.widget_order.iter().map(name).collect();
                        let merged = crate::widgets::merge_order(&c.widget_order, &showing);
                        c.widget_order.extend(merged.into_iter().filter(|e| !saved.contains(&name(e))));
                    }
                    crate::widgets::set_enabled(c, new, true);
                    c.widget_order.retain(|e| !is(e, new));
                    // It goes right after the widget clicked, on that widget's side in the file.
                    let at = c.widget_order.iter().position(|e| is(e, id));
                    let side = match at.and_then(|p| c.widget_order[p].split_once(':')) {
                        Some((s, _)) if s.trim().eq_ignore_ascii_case("right") => "right",
                        Some(_) => "left",
                        None if strip == crate::widgets::Strip::Right => "right",
                        None => "left",
                    };
                    let at = at.map_or(c.widget_order.len(), |p| p + 1);
                    c.widget_order.insert(at, format!("{side}:{}", new.key()));
                }) {
                    self.widgets_changed();
                }
            }
            _ => {}
        }
        true
    }

    /// Widgets that are off (the menu's "Add widget" list; each id is 100 + its place in
    /// `WidgetId::ALL`).
    fn widgets_off(&self) -> Vec<crate::widgets::WidgetId> {
        crate::widgets::WidgetId::ALL.into_iter().filter(|w| !crate::widgets::enabled(&self.cfg, *w)).collect()
    }

    /// A widget's right-click menu: its name, its own settings (ids from 300, in the order of
    /// `widgets::options`), then more settings, remove, and widgets to add.
    fn widget_menu_entries(&self, id: crate::widgets::WidgetId) -> Vec<crate::menu::Entry> {
        use crate::menu::Entry;
        use crate::widgets::Opt;
        let mut entries = vec![Entry::Header(id.title().to_string())];
        let opts = crate::widgets::options(id);
        for (k, o) in opts.iter().enumerate() {
            let at = 300 + k;
            entries.push(match *o {
                Opt::Switch { key, label } => Entry::switch(at, label, crate::widgets::flag(&self.cfg, key).unwrap_or(false)),
                Opt::Choice { key, label, value } => Entry::tick(at, label, crate::widgets::flag(&self.cfg, key) == Some(value)),
                Opt::Text { key, hint, glyph } => Entry::field(at, &crate::widgets::text(&self.cfg, key).unwrap_or_default(), hint, Some(glyph)),
            });
        }
        if !opts.is_empty() {
            entries.push(Entry::Separator);
        }
        entries.push(Entry::item(1, "More settings\u{2026}", Some('\u{E713}')));
        entries.push(Entry::item(2, "Remove widget", Some('\u{E711}')));
        let off = self.widgets_off();
        if !off.is_empty() {
            entries.push(Entry::Separator);
            entries.push(Entry::Group {
                text: "Add widget".into(),
                glyph: Some('\u{E710}'),
                entries: off.iter().map(|w| Entry::item(100 + crate::widgets::WidgetId::ALL.iter().position(|a| a == w).unwrap_or(0), w.title(), None)).collect(),
            });
        }
        entries
    }

    /// One of the open widget menu's own settings was clicked (or a text box's Enter pressed):
    /// saved at once, and the menu stays open showing it.
    fn widget_option_picked(d: &mut Dock, at: usize) -> Option<Vec<crate::menu::Entry>> {
        use crate::widgets::Opt;
        let id = MENU_WIDGET.with(|m| m.get())?;
        let opt = *crate::widgets::options(id).get(at.checked_sub(300)?)?;
        let saved = match opt {
            Opt::Switch { key, .. } => {
                let now = crate::widgets::flag(&d.cfg, key).unwrap_or(false);
                d.edit_config(|c| crate::widgets::set_flag(c, key, !now))
            }
            Opt::Choice { key, value, .. } => d.edit_config(|c| crate::widgets::set_flag(c, key, value)),
            Opt::Text { key, .. } => {
                let typed = crate::menu::take_typed()?;
                d.edit_config(|c| crate::widgets::set_text(c, key, &typed))
            }
        };
        if saved {
            d.widgets_changed();
        }
        Some(d.widget_menu_entries(id))
    }

    /// The label over a widget's part: its identity, its text, and where it goes (centre x).
    fn widget_tip(&self, i: usize, zone: usize) -> Option<(String, String, f32)> {
        let w = self.widgets.get(i)?;
        let z = w.zones.get(zone)?;
        let tip = w.widget.tip(zone);
        let left = *self.layout.widget_left.get(i)?;
        Some((format!("status:w{}{zone}:{tip}", w.widget.id().key()), tip, left + (z[0] + z[1]) / 2.0))
    }
}

// -------------------------------------------------------------------- status area

/// The clock-and-tray island right of the apps: overflow button, tray icons,
/// network/sound/battery and the clock, on its own piece of glass. The back layer (hover
/// highlight, overflow button) is one picture; each tray icon and the system icons with the
/// clock are pieces of their own that slide to their places, like the apps' icons, when tray
/// icons come, go or are dragged around. Each is drawn again only when what it shows changes.
pub struct StatusArea {
    sprite: SpriteVisual,
    surface: CompositionDrawingSurface,
    /// The network, sound and battery icons and the clock, and what they were last drawn with.
    tail: SpriteVisual,
    tail_surface: CompositionDrawingSurface,
    tail_drawn: String,
    /// Where the tail piece and the glass's width are heading (as last given to the compositor).
    tx: f32,
    tw: f32,
    /// The tray icons next to the clock, by key.
    icons: HashMap<String, TrayPiece>,
    /// While a tray icon is dragged: the place among the others where it would land (the gap
    /// they open for it).
    tray_gap: Option<usize>,
    width: f32,
    /// Each zone's [left, right] within the area: the overflow button (if shown), tray icons,
    /// then system icons, then the clock.
    zones: Vec<[f32; 2]>,
    /// The "^" button is shown (some icons are in the overflow).
    overflow: bool,
    /// Tray icon keys and tooltips shown next to the clock, in zone order.
    tray_keys: Vec<String>,
    tray_tips: Vec<String>,
    hover: Option<usize>,
    pressed: Option<usize>,
    /// Resting left edge, as last given to the compositor.
    tl: f32,
    /// Seconds until Windows' tray-icon settings are read again.
    promo_countdown: u32,
    /// The clock shows the notifications dot.
    dot: bool,
    /// The zone drawn lit (its panel open).
    lit: Option<usize>,
    /// A tray icon held down: its key, where it was pressed, and whether it is being dragged.
    tray_drag: Option<(String, (f32, f32), bool)>,
}

/// The status island's left edge in the dock window, worked out by the compositor: resting,
/// blended into its magnified place by the hover amount.
const STATUS_LEFT: &str = "(g.TL + g.H * g.TM)";

/// One tray icon next to the clock: its picture and where it is heading.
struct TrayPiece {
    visual: SpriteVisual,
    surface: CompositionDrawingSurface,
    /// Its own live values: X, its left edge in the island.
    props: CompositionPropertySet,
    x: f32,
    /// The picture it was drawn from, and at what size.
    img: Option<Rc<(Vec<u8>, u32, u32)>>,
    size: f32,
    /// Not placed yet: it appears where it belongs instead of sliding in from nowhere.
    fresh: bool,
    /// Hidden while dragged (the ghost under the mouse stands in for it).
    hidden: bool,
}

/// A tray icon's piece on the island, just above its back layer `base`, at height `y` in the
/// dock window; its left edge follows its own X (see `Dock::place_tray_icons`).
fn new_tray_piece(gfx: &Gfx, c: &Compositor, base: &SpriteVisual, g: Option<&CompositionPropertySet>, size: f32, y: f32) -> Option<TrayPiece> {
    let g = g?;
    let make = || -> Result<TrayPiece> {
        let surface = gfx.new_surface(size, size)?;
        let visual = c.CreateSpriteVisual()?;
        visual.SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
        visual.SetSize(v2(size, size))?;
        let props = c.CreatePropertySet()?;
        props.InsertScalar(&HSTRING::from("X"), 0.0)?;
        let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from(format!("Vector3({STATUS_LEFT} + p.X, {y}, 0)")))?;
        ex.SetReferenceParameter(&HSTRING::from("g"), g)?;
        ex.SetReferenceParameter(&HSTRING::from("p"), &props)?;
        visual.StartAnimation(&HSTRING::from("Offset"), &ex)?;
        // Not shown until it has been placed.
        visual.SetOpacity(0.0)?;
        gfx.root.Children()?.InsertAbove(&visual, base)?;
        Ok(TrayPiece { visual, surface, props, x: 0.0, img: None, size: 0.0, fresh: true, hidden: false })
    };
    make().ok()
}

/// Fades a visual in over `dur` milliseconds (at once if animations are off).
fn fade_in(c: &Compositor, v: &SpriteVisual, dur: u32) {
    let run = || -> Result<()> {
        if dur == 0 {
            return v.SetOpacity(1.0);
        }
        v.SetOpacity(0.0)?;
        let a = c.CreateScalarKeyFrameAnimation()?;
        a.InsertKeyFrame(1.0, 1.0)?;
        a.SetDuration(ms(dur))?;
        v.StartAnimation(&HSTRING::from("Opacity"), &a)
    };
    if run().is_err() {
        let _ = v.SetOpacity(1.0);
    }
}

/// What a status-area zone is.
#[derive(Clone, PartialEq)]
enum Zone {
    Overflow,
    Tray(String),
    System,
    Clock,
}

impl Dock {
    /// A piece of dock glass: blurred backdrop, tint and hairline border, rounded; it follows
    /// its own size. The apps' plate and the clock-and-tray island are both made of it.
    fn glass(&self) -> Result<ContainerVisual> {
        self.glass_r(self.corner_px(&self.metrics()))
    }

    /// In the joined dock, mark an internal boundary with a short line that fades at both ends.
    fn pill_separator(&self, g: &CompositionPropertySet, x: &str) -> Result<ContainerVisual> {
        let m = self.metrics();
        let c = &self.gfx.compositor;
        let container = c.CreateContainerVisual()?;
        let line = c.CreateSpriteVisual()?;
        let (width, height) = (m.s.round().max(1.0), (m.plate_h * 0.62).round());
        let brush = c.CreateLinearGradientBrush()?;
        brush.SetStartPoint(v2(0.5, 0.0))?;
        brush.SetEndPoint(v2(0.5, 1.0))?;
        let (ink, alpha) = if self.cfg.glass().light { (0, 44) } else { (255, 52) };
        for (at, opacity) in [(0.0, 0), (0.28, alpha), (0.72, alpha), (1.0, 0)] {
            brush.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, color((ink, ink, ink, opacity)))?)?;
        }
        line.SetBrush(&brush)?;
        line.SetSize(v2(width, height))?;
        let y = ((m.plate_h - height) / 2.0).round();
        bind(c, &line, "Offset", &format!("Vector3({x} - {}, {y}, 0)", (width / 2.0).floor()), &[("g", g)])?;
        container.Children()?.InsertAtTop(&line)?;
        Ok(container)
    }

    /// A piece of dock glass with corners of radius `r`.
    fn glass_r(&self, r: f32) -> Result<ContainerVisual> {
        let m = self.metrics();
        let c = self.gfx.compositor.clone();
        let plate = c.CreateContainerVisual()?;
        // Windows draws rounded clips and shapes with jagged corners here, so every layer is
        // cut by a smooth rounded shape drawn by Direct2D and stretched to fit (a nine-grid).
        let mask: CompositionBrush = self.gfx.rounded_brush(r, None)?.cast()?;
        let look = self.cfg.glass();
        if look.liquid && self.liquid.is_some() {
            self.liquid_lens(&plate, &mask, r, m.s)?;
        } else if let (true, Some(mica)) = (look.mica, self.mica.as_ref()) {
            self.copy_body(&plate, &mask, &mica.cast()?)?;
        } else if look.blur && self.liquid.is_some() {
            self.steady_body(&plate, &mask)?;
        } else if look.blur {
            if let Ok(backdrop) = c.CreateHostBackdropBrush() {
                let blur = c.CreateSpriteVisual()?;
                // The blur goes through an alpha-mask effect (Windows' mask brush won't take it).
                let made = if look.liquid { crate::effects::vivid_masked(&c, &backdrop.cast()?, &mask, 1.7) } else { crate::effects::masked(&c, &backdrop.cast()?, &mask) };
                match made {
                    Ok(b) => blur.SetBrush(&b)?,
                    Err(_) => {
                        // Fallback: a plain rounded clip.
                        blur.SetBrush(&backdrop)?;
                        let clip = c.CreateRectangleClipWithSidesAndRadius(0.0, 0.0, 0.0, 0.0, v2(r, r), v2(r, r), v2(r, r), v2(r, r))?;
                        for (prop, expr) in [("Right", "p.Size.X"), ("Bottom", "p.Size.Y")] {
                            let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from(expr))?;
                            ex.SetReferenceParameter(&HSTRING::from("p"), &plate)?;
                            clip.StartAnimation(&HSTRING::from(prop), &ex)?;
                        }
                        blur.SetClip(&clip)?;
                    }
                }
                blur.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
                plate.Children()?.InsertAtTop(&blur)?;
            }
        }
        let tint = c.CreateSpriteVisual()?;
        let tint_brush = c.CreateMaskBrush()?;
        tint_brush.SetSource(&c.CreateColorBrushWithColor(color(look.tint))?)?;
        tint_brush.SetMask(&mask)?;
        tint.SetBrush(&tint_brush)?;
        tint.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        plate.Children()?.InsertAtTop(&tint)?;
        if let Some(grain) = self.grain.as_ref() {
            let specks = c.CreateSpriteVisual()?;
            let shaped = c.CreateMaskBrush()?;
            shaped.SetSource(grain)?;
            shaped.SetMask(&mask)?;
            specks.SetBrush(&shaped)?;
            specks.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            plate.Children()?.InsertAtTop(&specks)?;
        }
        if look.liquid {
            self.liquid_shine(&plate, &mask, r, m.s)?;
            return Ok(plate);
        }
        let border_col = look.border;
        if border_col.3 > 0 {
            let thick = m.s.max(1.0).round();
            let border = c.CreateSpriteVisual()?;
            border.SetBrush(&self.gfx.rounded_brush(r, Some((thick, color(border_col))))?)?;
            border.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            plate.Children()?.InsertAtTop(&border)?;
        }
        Ok(plate)
    }

    /// Liquid glass's light, like light bending through a thick slab of glass: the edge catches
    /// it brightly at the top-left and bottom-right corners and dimly elsewhere, with a soft lit
    /// band just inside the rim.
    /// Liquid glass's body: the live copy of the screen behind this piece of glass, bent near
    /// its edges like thick glass. The piece takes a slightly larger patch than it covers and
    /// squeezes the outer band of it (a nine-grid stretch), so what's just outside the glass
    /// shows, compressed, along its edges, while the middle stays as it is. The patch follows
    /// the piece as it grows and slides, worked out by the compositor every frame.
    fn liquid_lens(&self, plate: &ContainerVisual, mask: &CompositionBrush, r: f32, s: f32) -> Result<()> {
        let Some(liquid) = self.liquid.as_ref() else { return Ok(()) };
        let c = &self.gfx.compositor;
        // How far beyond the edge the glass gathers light from, and how wide the bent band is.
        let reach = (self.cfg.liquid_bend * s).round();
        let band = (r * 0.95).max(8.0 * s).round();
        let patch = c.CreateVisualSurface()?;
        patch.SetSourceVisual(&liquid.visual)?;
        for (prop, expr) in [
            ("SourceOffset", format!("Vector2(w.Offset.X + p.Offset.X - {reach}, w.Offset.Y + p.Offset.Y - {reach})")),
            ("SourceSize", format!("Vector2(p.Size.X + {}, p.Size.Y + {})", 2.0 * reach, 2.0 * reach)),
        ] {
            let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from(expr))?;
            ex.SetReferenceParameter(&HSTRING::from("p"), plate)?;
            ex.SetReferenceParameter(&HSTRING::from("w"), &self.gfx.root)?;
            patch.StartAnimation(&HSTRING::from(prop), &ex)?;
        }
        let picture = c.CreateSurfaceBrushWithSurface(&patch)?;
        picture.SetStretch(CompositionStretch::Fill)?;
        let lens = c.CreateNineGridBrush()?;
        lens.SetSource(&picture)?;
        lens.SetInsets(reach + band)?;
        lens.SetInsetScales(band / (reach + band))?;
        let body = c.CreateSpriteVisual()?;
        let shaped = c.CreateMaskBrush()?;
        shaped.SetSource(&lens)?;
        shaped.SetMask(mask)?;
        body.SetBrush(&shaped)?;
        body.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        plate.Children()?.InsertAtTop(&body)?;
        Ok(())
    }

    /// True when the dock draws its blur from its own copy of the screen: liquid glass, or
    /// any blurred look with steady blur on (Windows' blur flickers on some graphics cards).
    fn self_blur(&self) -> bool {
        let look = self.cfg.glass();
        look.liquid || (look.blur && self.cfg.steady_blur)
    }

    /// Mica's picture: the display's wallpaper, blurred, placed where the display sits
    /// relative to the dock window.
    fn make_mica(&self) -> Result<ContainerVisual> {
        let c = &self.gfx.compositor;
        let (mon, win) = unsafe {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST), &mut mi);
            let mut wr = RECT::default();
            GetWindowRect(self.hwnd, &mut wr)?;
            (mi.rcMonitor, wr)
        };
        let pic = crate::mica::picture(mon).ok_or_else(|| Error::from(E_FAIL))?;
        let surface = self.gfx.image_surface(&pic.pixels, pic.w, pic.h)?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::Fill)?;
        let sprite = c.CreateSpriteVisual()?;
        sprite.SetBrush(&brush)?;
        sprite.SetSize(v2((mon.right - mon.left) as f32, (mon.bottom - mon.top) as f32))?;
        sprite.SetOffset(v3((mon.left - win.left) as f32, (mon.top - win.top) as f32, 0.0))?;
        let holder = c.CreateContainerVisual()?;
        holder.SetSize(v2((win.right - win.left) as f32, (win.bottom - win.top) as f32))?;
        holder.Children()?.InsertAtTop(&sprite)?;
        Ok(holder)
    }

    /// Acrylic's grain: faint random specks over the whole dock window.
    fn make_grain(&self) -> Result<CompositionSurfaceBrush> {
        let c = &self.gfx.compositor;
        let mut wr = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut wr)? };
        let (w, h) = ((wr.right - wr.left).max(1) as u32, (wr.bottom - wr.top).max(1) as u32);
        let mut seed: u32 = 0x9E37_79B9;
        let mut px = vec![0u8; (w * h * 4) as usize];
        let light = self.cfg.glass().light;
        for p in px.chunks_exact_mut(4) {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            // About 1% strength (barely there), premultiplied.
            let a = (seed & 3) as u8;
            let v = if light { 0 } else { a };
            p.copy_from_slice(&[v, v, v, a]);
        }
        let surface = self.gfx.image_surface(&px, w, h)?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        Ok(brush)
    }

    /// Steady blur's body: the blurred copy of the screen behind this piece of glass, flat
    /// (no bending), so it looks like Windows' blur but can't flicker.
    fn steady_body(&self, plate: &ContainerVisual, mask: &CompositionBrush) -> Result<()> {
        let Some(liquid) = self.liquid.as_ref() else { return Ok(()) };
        self.copy_body(plate, mask, &liquid.visual.cast()?)
    }

    /// A piece of glass filled with the part of `source` (laid out like the dock window)
    /// behind it, following the piece as it grows and slides.
    fn copy_body(&self, plate: &ContainerVisual, mask: &CompositionBrush, source: &Visual) -> Result<()> {
        let c = &self.gfx.compositor;
        let patch = c.CreateVisualSurface()?;
        patch.SetSourceVisual(source)?;
        for (prop, expr) in [("SourceOffset", "Vector2(w.Offset.X + p.Offset.X, w.Offset.Y + p.Offset.Y)"), ("SourceSize", "p.Size")] {
            let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from(expr))?;
            ex.SetReferenceParameter(&HSTRING::from("p"), plate)?;
            ex.SetReferenceParameter(&HSTRING::from("w"), &self.gfx.root)?;
            patch.StartAnimation(&HSTRING::from(prop), &ex)?;
        }
        let picture = c.CreateSurfaceBrushWithSurface(&patch)?;
        picture.SetStretch(CompositionStretch::Fill)?;
        let body = c.CreateSpriteVisual()?;
        let shaped = c.CreateMaskBrush()?;
        shaped.SetSource(&picture)?;
        shaped.SetMask(mask)?;
        body.SetBrush(&shaped)?;
        body.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
        plate.Children()?.InsertAtTop(&body)?;
        Ok(())
    }

    fn liquid_shine(&self, plate: &ContainerVisual, _mask: &CompositionBrush, r: f32, s: f32) -> Result<()> {
        crate::gfx::liquid_rim(&self.gfx, plate, r, s, self.cfg.liquid_rim / 100.0)?;
        Ok(())
    }

    fn make_status(&mut self) -> Result<()> {
        let m = self.metrics();
        let c = self.gfx.compositor.clone();
        let g = self.g.clone().ok_or_else(|| Error::from(E_FAIL))?;
        let offset = format!("Vector3({STATUS_LEFT}, {}, 0)", m.win_h - m.plate_h);
        g.InsertScalar(&HSTRING::from("TW"), 1.0)?;
        g.InsertScalar(&HSTRING::from("TX"), 0.0)?;
        // The status area keeps its own layout as its content changes width.
        let island = if self.cfg.pill_spacing == 0.0 { self.pill_separator(&g, "0.0")? } else { self.glass()? };
        bind(&c, &island, "Size", &format!("Vector2(g.TW, {})", m.plate_h), &[("g", &g)])?;
        bind(&c, &island, "Offset", &offset, &[("g", &g)])?;
        let surface = self.gfx.new_surface(1.0, m.plate_h)?;
        let sprite = c.CreateSpriteVisual()?;
        sprite.SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
        sprite.SetSize(v2(1.0, m.plate_h))?;
        bind(&c, &sprite, "Offset", &offset, &[("g", &g)])?;
        let tail_surface = self.gfx.new_surface(1.0, m.plate_h)?;
        let tail = c.CreateSpriteVisual()?;
        tail.SetBrush(&c.CreateSurfaceBrushWithSurface(&tail_surface)?)?;
        tail.SetSize(v2(1.0, m.plate_h))?;
        bind(&c, &tail, "Offset", &format!("Vector3({STATUS_LEFT} + g.TX, {}, 0)", m.win_h - m.plate_h), &[("g", &g)])?;
        if let Some(label) = &self.label {
            self.gfx.root.Children()?.InsertBelow(&island, label)?;
            self.gfx.root.Children()?.InsertBelow(&sprite, label)?;
            self.gfx.root.Children()?.InsertBelow(&tail, label)?;
        }
        self.status = Some(StatusArea {
            sprite,
            surface,
            tail,
            tail_surface,
            tail_drawn: String::new(),
            tx: f32::NAN,
            tw: f32::NAN,
            icons: HashMap::new(),
            tray_gap: None,
            width: 0.0,
            zones: Vec::new(),
            overflow: false,
            tray_keys: Vec::new(),
            tray_tips: Vec::new(),
            hover: None,
            pressed: None,
            tl: f32::NAN,
            promo_countdown: 5,
            dot: false,
            lit: None,
            tray_drag: None,
        });
        self.sys = crate::status::read();
        self.redraw_status();
        unsafe {
            SetTimer(self.hwnd, TIMER_STATUS, 1000, None);
        }
        Ok(())
    }

    /// Width the status area takes in the row (0 when it's off).
    fn status_width(&self) -> f32 {
        self.status.as_ref().map_or(0.0, |s| s.width)
    }

    /// Redraws the status area; if its width changed, the dock re-lays itself out around it.
    pub fn redraw_status(&mut self) {
        let m = self.metrics();
        // Like the taskbar: icons Windows shows next to the clock are here, the rest behind "^".
        let all = crate::tray::visible();
        let overflow = all.iter().any(|t| !t.promoted);
        let tray: Vec<_> = all.into_iter().filter(|t| t.promoted).collect();
        let glyphs = self.sys.glyphs();
        let overflow_open = crate::overflow::is_open();
        let lit = self.lit_zone(overflow as usize + tray.len());
        let Some(st) = self.status.as_mut() else { return };
        st.lit = lit;
        let look = crate::gfx::StatusLook {
            overflow,
            overflow_open,
            tray: tray.iter().map(|t| t.image.as_deref()).collect(),
            glyphs,
            time: &self.sys.time,
            date: &self.sys.date,
            dot: crate::notes::count() > 0,
            hover: st.hover,
            pressed: st.pressed,
            lit,
            ink: self.cfg.glass().light,
        };
        let look_dot = look.dot;
        // The clock and tray grow and shrink with the dock (sized for the default 52 px icons).
        let k = ((self.cfg.icon_size + 2.0 * self.cfg.padding) / (52.0 + 2.0 * 9.0)).clamp(0.6, 1.4);
        let s = m.s * k;
        let Ok((w, zones)) = self.gfx.draw_status(&st.surface, &look, m.plate_h, s) else { return };
        let _ = st.sprite.SetSize(v2(w, m.plate_h));
        // The system icons and the clock: drawn again only when what they show changes.
        let (tail_left, tail_w) = crate::gfx::Gfx::status_tail_span(&look, &zones);
        let tail_zones: Vec<[f32; 2]> = zones.iter().map(|z| [z[0] - tail_left, z[1] - tail_left]).collect();
        let tail_now = format!("{}|{}|{:?}|{}|{}|{s}|{:?}", look.time, look.date, look.glyphs, look.dot, look.ink, &tail_zones[look.overflow as usize + look.tray.len()..]);
        if tail_now != st.tail_drawn && self.gfx.draw_status_tail(&st.tail_surface, &look, &zones, m.plate_h, s).is_ok() {
            st.tail_drawn = tail_now;
            let _ = st.tail.SetSize(v2(tail_w, m.plate_h));
        }
        drop(look);
        // The tray icons: a piece each, drawn again only when its picture changes.
        st.icons.retain(|key, p| {
            let keep = tray.iter().any(|t| t.key == *key);
            if !keep {
                if let Ok(children) = self.gfx.root.Children() {
                    let _ = children.Remove(&p.visual);
                }
            }
            keep
        });
        let c = self.gfx.compositor.clone();
        let icon_y = m.win_h - m.plate_h;
        for t in &tray {
            let size = crate::gfx::Gfx::tray_icon_px(t.image.as_deref(), s);
            if !st.icons.contains_key(&t.key) {
                let Some(piece) = new_tray_piece(&self.gfx, &c, &st.sprite, self.g.as_ref(), size, icon_y + ((m.plate_h - size) / 2.0).round()) else { continue };
                st.icons.insert(t.key.clone(), piece);
            }
            let Some(p) = st.icons.get_mut(&t.key) else { continue };
            let same = match (&p.img, &t.image) {
                (Some(a), Some(b)) => Rc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if !same || (p.size - size).abs() > 0.1 {
                if let Some(img) = &t.image {
                    let _ = self.gfx.draw_tray_icon(&p.surface, img, size);
                }
                let _ = p.visual.SetSize(v2(size, size));
                p.img = t.image.clone();
                p.size = size;
            }
        }
        st.overflow = overflow;
        st.tray_keys = tray.iter().map(|t| t.key.clone()).collect();
        st.tray_tips = tray.into_iter().map(|t| t.tip).collect();
        st.zones = zones;
        st.dot = look_dot;
        // The glass and the clock end slide to their new places with the icons.
        let dur = self.cfg.dock_ms();
        if let Some(g) = self.g.as_ref() {
            for (name, last, v) in [("TW", &mut st.tw, w), ("TX", &mut st.tx, tail_left)] {
                if last.is_nan() {
                    snap(g, name, last, v);
                } else {
                    glide(&c, g, name, last, v, dur);
                }
            }
        }
        self.place_tray_icons();
        let Some(st) = self.status.as_mut() else { return };
        if (w - st.width).abs() > 0.5 {
            st.width = w;
            // The resting layout too: the visible area is cut from it, and an old one would cut
            // the section off (no clock, a square end) until the next full refresh.
            self.rest = self.compute(None);
            let mouse = self.hovering.then_some(self.mouse.0);
            self.apply(mouse);
            if !self.hovering {
                self.set_rest_region();
            }
        }
        self.publish_tray_spots();
    }

    /// Sends each tray icon gliding to its place next to the clock. While one is dragged, the
    /// others make room for it where it would land (`tray_gap`) and it stays hidden; a new
    /// icon, or one let go, fades in where it belongs.
    fn place_tray_icons(&mut self) {
        let dur = self.cfg.dock_ms();
        let c = self.gfx.compositor.clone();
        let Some(st) = self.status.as_mut() else { return };
        let first = st.overflow as usize;
        let dragged = st.tray_drag.as_ref().filter(|d| d.2).map(|d| d.0.clone());
        let mut order: Vec<&String> = st.tray_keys.iter().filter(|k| Some(*k) != dragged.as_ref()).collect();
        if let Some(d) = st.tray_keys.iter().find(|k| Some(*k) == dragged.as_ref()) {
            let at = st.tray_gap.unwrap_or(order.len()).min(order.len());
            order.insert(at, d);
        }
        for (j, key) in order.into_iter().enumerate() {
            let (Some(z), Some(p)) = (st.zones.get(first + j), st.icons.get_mut(key)) else { continue };
            let x = (z[0] + (z[1] - z[0] - p.size) / 2.0).round();
            if dragged.as_ref() == Some(key) {
                if !p.hidden {
                    let _ = p.visual.StopAnimation(&HSTRING::from("Opacity"));
                    let _ = p.visual.SetOpacity(0.0);
                    p.hidden = true;
                }
            } else if p.fresh || p.hidden {
                snap(&p.props, "X", &mut p.x, x);
                fade_in(&c, &p.visual, dur);
                p.fresh = false;
                p.hidden = false;
            } else {
                glide(&c, &p.props, "X", &mut p.x, x, dur);
            }
        }
    }

    /// While a tray icon is dragged over the island at `x` (dock-window pixels): the place
    /// among the other icons where it would land, as `tray::move_to` will put it (before the
    /// first one whose middle is right of it). Off the island it keeps its own place.
    fn tray_gap_at(&self, x: f32, on_island: bool) -> Option<usize> {
        let st = self.status.as_ref()?;
        let (key, _, true) = st.tray_drag.as_ref()? else { return None };
        let first = st.overflow as usize;
        let own = st.tray_keys.iter().position(|k| k == key)?;
        if !on_island {
            return Some(own);
        }
        let others = st.tray_keys.iter().enumerate().filter(|(i, _)| *i != own);
        let mut at = 0;
        for (i, _) in others {
            let z = st.zones.get(first + i)?;
            if x < self.layout.status_left + (z[0] + z[1]) / 2.0 {
                return Some(at);
            }
            at += 1;
        }
        Some(at)
    }

    /// The screen behind the dock changed (liquid glass), or a pop-up asked for its copy:
    /// refresh the dock's copy, unless the dock is tucked away or hidden.
    pub fn on_liquid_frame(&mut self) {
        let away = self.stowed || self.hidden;
        if let Some(l) = self.liquid.as_mut() {
            l.on_frame(away);
        }
        self.sync_liquid();
        if (self.reveal_slide || self.reveal_show) && !self.liquid.as_ref().is_some_and(|l| l.stale()) {
            self.finish_reveal();
        }
    }

    /// Liquid glass copies the screen only while someone can see it: not while the dock is
    /// tucked away or hidden for a full-screen app, unless a pop-up with liquid glass is open.
    pub fn sync_liquid(&mut self) {
        let paused = (self.stowed || self.hidden) && !crate::liquid::popups_showing();
        if let Some(l) = self.liquid.as_mut() {
            l.set_paused(paused);
        }
    }

    /// The zone to show lit: the clock while the calendar is open, the system icons while Quick
    /// Settings is (`after`: how many zones come before the system icons). Only on the dock of
    /// the display the panel is on.
    fn lit_zone(&self, after: usize) -> Option<usize> {
        let m = self.monitor;
        let here = |r: Option<RECT>| {
            r.is_some_and(|r| {
                let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                x >= m.left && x < m.right && y >= m.top && y < m.bottom
            })
        };
        if here(crate::calendar::open_at()) {
            Some(after + 1)
        } else if here(crate::quick::open_at()) {
            Some(after)
        } else {
            None
        }
    }

    pub fn on_status_timer(&mut self) {
        let Some(st) = self.status.as_mut() else { return };
        // Every few seconds: did you change which icons show next to the clock in Windows' Settings?
        st.promo_countdown = st.promo_countdown.saturating_sub(1);
        if st.promo_countdown == 0 {
            st.promo_countdown = 5;
            crate::tray::refresh_promotions_if_changed();
            crate::notes::recount();
        }
        let dot_changed = st.dot != (crate::notes::count() > 0);
        // (A panel closed while the dock was busy, say in a menu: it missed the redraw then.)
        let after = st.overflow as usize + st.tray_keys.len();
        let lit_was = st.lit;
        let now = crate::status::read();
        let lit_changed = self.lit_zone(after) != lit_was;
        if now != self.sys || dot_changed || lit_changed {
            self.sys = now;
            self.redraw_status();
            self.update_label();
        }
        unsafe {
            SetTimer(self.hwnd, TIMER_STATUS, next_second(), None);
        }
    }

    /// Which zone of the status area is at (x, y) in dock-window pixels.
    fn status_zone(&self, x: f32, y: f32) -> Option<usize> {
        let st = self.status.as_ref()?;
        let m = self.metrics();
        if y < m.win_h - m.plate_h {
            return None;
        }
        let u = x - self.layout.status_left;
        st.zones.iter().position(|z| u >= z[0] && u < z[1])
    }

    fn zone_kind(&self, i: usize) -> Option<Zone> {
        let st = self.status.as_ref()?;
        let first = st.overflow as usize;
        let n = st.tray_keys.len();
        if i >= st.zones.len() {
            return None;
        }
        Some(if i < first {
            Zone::Overflow
        } else if i < first + n {
            Zone::Tray(st.tray_keys[i - first].clone())
        } else if i == first + n {
            Zone::System
        } else {
            Zone::Clock
        })
    }

    /// The tooltip for a zone.
    fn zone_tip(&self, i: usize) -> String {
        match self.zone_kind(i) {
            Some(Zone::Overflow) => if crate::overflow::is_open() { String::new() } else { "Show hidden icons".into() },
            Some(Zone::Tray(_)) => self.status.as_ref().and_then(|s| s.tray_tips.get(i - s.overflow as usize).cloned()).unwrap_or_default(),
            Some(Zone::System) => self.sys.system_tip(),
            Some(Zone::Clock) => self.sys.long_date.clone(),
            None => String::new(),
        }
    }

    /// A zone's centre in dock-window pixels.
    fn zone_center(&self, i: usize) -> f32 {
        let z = self.status.as_ref().and_then(|s| s.zones.get(i).copied()).unwrap_or([0.0, 0.0]);
        self.layout.status_left + (z[0] + z[1]) / 2.0
    }

    /// A zone's centre on screen.
    fn zone_point(&self, i: usize) -> POINT {
        let m = self.metrics();
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut wr);
        }
        POINT { x: wr.left + self.zone_center(i) as i32, y: wr.top + (m.win_h - m.plate_h / 2.0) as i32 }
    }

    /// A zone's rectangle on screen, and the top of the dock's glass on screen (panels open above it).
    fn zone_screen_rect(&self, i: usize) -> (RECT, i32) {
        let m = self.metrics();
        let z = self.status.as_ref().and_then(|s| s.zones.get(i).copied()).unwrap_or([0.0, 0.0]);
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut wr);
        }
        let top = wr.top + (m.win_h - m.plate_h) as i32;
        let left = wr.left + (self.layout.status_left + z[0]) as i32;
        (RECT { left, top, right: left + (z[1] - z[0]) as i32, bottom: top + m.plate_h as i32 }, top)
    }

    /// A zone's hover highlight on screen, and how round its corners are (pixels): the shape a
    /// panel opened from it grows out of and shrinks back into. Same sizes as `draw_status`.
    fn zone_shape(&self, i: usize) -> (RECT, f32) {
        let m = self.metrics();
        let (zone, top) = self.zone_screen_rect(i);
        let s = m.s;
        let pill_h = (m.plate_h - 14.0 * s).min(44.0 * s);
        let pill_top = top + ((m.plate_h - pill_h) / 2.0).round() as i32;
        let inset = s.round().max(1.0) as i32;
        (RECT { left: zone.left + inset, top: pill_top, right: zone.right - inset, bottom: pill_top + pill_h.round() as i32 }, 6.0 * s)
    }

    /// Mouse moved: highlight the zone under it.
    fn update_status_hover(&mut self, x: f32, y: f32) {
        let zone = if self.hovering { self.status_zone(x, y) } else { None };
        let Some(st) = self.status.as_mut() else { return };
        if st.hover == zone {
            return;
        }
        st.hover = zone;
        if st.pressed != zone {
            st.pressed = None;
        }
        if let Some(i) = zone {
            if let Some(Zone::Tray(key)) = self.zone_kind(i) {
                crate::tray::click(&key, crate::tray::Click::Hover, self.zone_point(i));
            }
        }
        self.redraw_status();
    }

    /// Left button pressed on the status area: show it pressed. Returns false if not on it.
    fn status_press(&mut self, x: f32, y: f32) -> bool {
        let zone = self.status_zone(x, y);
        if zone.is_none() {
            return false;
        }
        let tray_key = match zone.and_then(|i| self.zone_kind(i)) {
            Some(Zone::Tray(key)) => Some(key),
            _ => None,
        };
        if let Some(st) = self.status.as_mut() {
            st.pressed = zone;
            // A tray icon can be dragged off the island into the hidden icons.
            st.tray_drag = tray_key.map(|k| (k, (x, y), false));
            if st.tray_drag.is_some() {
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
        }
        self.redraw_status();
        true
    }

    /// Mouse moved with a tray icon held down. Returns true while it's being dragged.
    fn tray_drag_move(&mut self, x: f32, y: f32) -> bool {
        let s = self.metrics().s;
        let Some(st) = self.status.as_mut() else { return false };
        let Some((key, start, active)) = st.tray_drag.as_mut() else { return false };
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        if !*active {
            if (x - start.0).hypot(y - start.1) < 6.0 * s {
                return false;
            }
            *active = true;
            if let Some(img) = crate::tray::image(key) {
                // Home is where it was picked up (it glides back there if the drop doesn't count).
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(self.hwnd, &mut wr);
                }
                let home = POINT { x: wr.left + start.0 as i32, y: wr.top + start.1 as i32 };
                crate::ghost::show(&img, home, pt);
            }
            st.pressed = None;
            st.hover = None;
            // Its place stays open for it until it moves elsewhere.
            let gap = self.tray_gap_at(x, false);
            if let Some(st) = self.status.as_mut() {
                st.tray_gap = gap;
            }
            self.redraw_status();
            return true;
        }
        crate::ghost::move_to(pt);
        // Over the "^" (hidden icons): it lights up, as dropping there hides the icon.
        let over = self.status_zone(x, y).filter(|&i| matches!(self.zone_kind(i), Some(Zone::Overflow)));
        // Over the island, the other icons make room where it would land.
        let gap = self.tray_gap_at(x, over.is_none() && self.on_island(x, y));
        if let Some(st) = self.status.as_mut() {
            let moved = st.tray_gap != gap;
            st.tray_gap = gap;
            if st.hover != over {
                st.hover = over;
                self.redraw_status();
            } else if moved {
                self.place_tray_icons();
            }
        }
        true
    }

    /// (x, y), in dock-window pixels, is on the clock-and-tray island.
    fn on_island(&self, x: f32, y: f32) -> bool {
        let m = self.metrics();
        x >= self.layout.status_left && x <= self.layout.outer_right && y >= m.win_h - m.plate_h && y <= m.win_h
    }

    /// Button released after dragging a tray icon: dropped off the island, it joins the hidden
    /// icons. Returns false if no icon was being dragged.
    fn tray_drag_drop(&mut self, x: f32, y: f32) -> bool {
        let Some((key, _, active)) = self.status.as_mut().and_then(|s| s.tray_drag.take()) else { return false };
        if !active {
            unsafe {
                let _ = ReleaseCapture();
            }
            return false;
        }
        unsafe {
            let _ = ReleaseCapture();
        }
        let on_island = self.on_island(x, y);
        let on_chevron = self.status_zone(x, y).is_some_and(|i| matches!(self.zone_kind(i), Some(Zone::Overflow)));
        // Dropped on the island: it moves to where it was dropped. On the "^" or off the
        // island: into the hidden icons (like on Windows' taskbar).
        crate::ghost::drop(true);
        if let Some(st) = self.status.as_mut() {
            st.pressed = None;
            st.hover = None;
            st.tray_gap = None;
        }
        if on_island && !on_chevron {
            let mut wr = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hwnd, &mut wr);
            }
            crate::tray::move_to(&key, wr.left + x as i32);
        } else {
            crate::tray::set_promoted(&key, false);
            self.on_mouse_leave();
        }
        self.redraw_status();
        true
    }

    /// Left button released: a click if it's still on the zone it was pressed on.
    fn status_release(&mut self, x: f32, y: f32) -> bool {
        let Some(pressed) = self.status.as_mut().and_then(|s| s.pressed.take()) else { return false };
        self.redraw_status();
        if self.status_zone(x, y) == Some(pressed) {
            self.status_click(x, y, false);
        }
        true
    }

    /// A click on the status area. Returns false if (x, y) isn't on it.
    fn status_click(&mut self, x: f32, y: f32, right: bool) -> bool {
        let Some(i) = self.status_zone(x, y) else { return false };
        let at = self.zone_point(i);
        let (zone, dock_top) = self.zone_screen_rect(i);
        match self.zone_kind(i) {
            Some(Zone::Overflow) => {
                self.on_mouse_leave();
                let (from, from_r) = self.zone_shape(i);
                crate::overflow::toggle(&self.gfx.engine(), zone, dock_top, from, from_r);
                self.redraw_status();
            }
            Some(Zone::Tray(key)) if right => {
                self.on_mouse_leave();
                crate::traymenu::right_click(&self.gfx.engine(), self.hwnd, &key, at, (zone.left + zone.right) / 2, dock_top);
            }
            Some(Zone::Tray(key)) => crate::tray::click(&key, crate::tray::Click::Left, at),
            Some(Zone::System) if !right => {
                self.on_mouse_leave();
                let (from, from_r) = self.zone_shape(i);
                crate::quick::toggle(&self.gfx.engine(), zone, dock_top, from, from_r);
                self.redraw_status();
            }
            Some(Zone::Clock) if !right => {
                self.on_mouse_leave();
                let (from, from_r) = self.zone_shape(i);
                crate::calendar::toggle(&self.gfx.engine(), zone, dock_top, from, from_r);
                self.redraw_status();
            }
            Some(Zone::System) => self.small_menu(&[
                ("Sound settings", "ms-settings:sound"),
                ("Volume mixer", "ms-settings:apps-volume"),
                ("Network and internet settings", "ms-settings:network"),
                ("Power and battery settings", "ms-settings:powersleep"),
            ]),
            Some(Zone::Clock) => self.small_menu(&[
                ("Adjust date and time", "ms-settings:dateandtime"),
                ("Notification settings", "ms-settings:notifications"),
                ("Task Manager", "taskmgr.exe"),
                ("Show desktop", "desktop"),
            ]),
            None => return false,
        }
        true
    }

    /// A short menu of Windows pages to open.
    fn small_menu(&mut self, entries: &[(&str, &str)]) {
        self.on_mouse_leave();
        let chosen = {
            let e = entries.iter().enumerate().map(|(k, (text, _))| crate::menu::Entry::item(k + 1, text, None)).collect();
            self.run_menu(e, None, None).unwrap_or(0)
        };
        if let Some((_, target)) = chosen.checked_sub(1).and_then(|k| entries.get(k)) {
            if *target == "desktop" {
                show_desktop();
            } else {
                crate::tiles::open_page(target);
            }
        }
        if !self.hovering {
            self.schedule_tuck();
        }
    }

    /// Mouse wheel over the network/sound/battery icons: volume up or down. Over a widget too
    /// narrow for all it has: on to the next of them (rolling the wheel back, the one before).
    pub fn on_wheel(&mut self, x: f32, y: f32, delta: i16) {
        if delta != 0 && self.widget_held.is_none() {
            if let Some((i, _)) = self.widget_at(x, y) {
                let (steps, left) = crate::widgets::slot::wheel_steps(self.wheel_acc, delta as i32);
                self.wheel_acc = left;
                if steps != 0 && self.widgets[i].widget.scroll(steps) {
                    self.widgets[i].scroll_dir = steps.signum();
                    if self.redraw_widget(i) {
                        self.relayout_islands();
                    }
                    // What's under the mouse now, and its label.
                    self.widgets[i].hover = None;
                    self.update_widget_hover(x, y);
                    self.update_label();
                }
                return;
            }
            self.wheel_acc = 0;
        }
        if let Some(i) = self.status_zone(x, y) {
            if self.zone_kind(i) == Some(Zone::System) {
                crate::status::change_volume(delta as f32 / 120.0 * 0.02);
                self.sys = crate::status::read();
                self.redraw_status();
                self.update_label();
            }
        }
    }

    /// Tells the tray where each icon is on screen (apps may ask, to place popups).
    fn publish_tray_spots(&self) {
        let Some(st) = self.status.as_ref() else { return };
        let m = self.metrics();
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_err() {
            return;
        }
        let top = wr.top + (m.win_h - m.plate_h) as i32;
        let spot = |z: &[f32; 2]| {
            let l = wr.left + (self.rest.status_left + z[0]) as i32;
            RECT { left: l, top, right: l + (z[1] - z[0]) as i32, bottom: top + m.plate_h as i32 }
        };
        let first = st.overflow as usize;
        let mut spots: Vec<(String, RECT)> = st.tray_keys.iter().zip(&st.zones[first..]).map(|(k, z)| (k.clone(), spot(z))).collect();
        // Icons in the overflow: apps asking get the "^" button (as with the taskbar).
        if st.overflow {
            let chevron = spot(&st.zones[0]);
            for t in crate::tray::visible().into_iter().filter(|t| !t.promoted) {
                spots.push((t.key, chevron));
            }
        }
        crate::tray::set_spots(spots);
    }
}

/// Win+D: show the desktop (or bring the windows back).
fn show_desktop() {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    };
    let inputs = [key(VK_LWIN, false), key(VK_D, false), key(VK_D, true), key(VK_LWIN, true)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Milliseconds until just after the next whole second, so a clock showing seconds ticks on time.
fn next_second() -> u32 {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_millis()).unwrap_or(0);
    1000 - ms + 15
}
