//! The settings window, in the style of Windows 11's own Settings app (WinUI 3): a Mica window
//! with a navigation pane, pages of setting cards, toggle switches, sliders and drop-downs, in
//! the system's light or dark theme and accent colour. It is drawn with the same composition
//! engine as the dock. Every change is saved to config.json at once and the dock applies it live.

use crate::config::Config;
use crate::gfx::{Engine, Gfx, v2};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Graphics::SizeInt32;
use windows::UI::Composition::*;
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const TIMER_SAVE: usize = 2;
/// Posted once per frame of the display while something moves.
const WM_APP_FRAME: u32 = WM_APP + 43;
const WM_MOUSELEAVE: u32 = 0x02A3;
const NAV_W: f32 = 280.0;
/// A page coming in: how long each card takes to slide up and fade in, and how much later each
/// card starts than the one above it.
const ENTER_MS: f32 = 340.0;
const ENTER_STAGGER_MS: f32 = 24.0;
/// How long a setting found by search stays lit (it fades over the second half).
const FLASH_MS: f32 = 1600.0;

/// The pages: icon, name, and the colour of the little square behind the icon.
const PAGES: [(&str, &str, (f32, f32, f32)); 7] = [
    ("\u{E771}", "Look", (0.89, 0.36, 0.56)),
    ("\u{E713}", "Behaviour", (0.27, 0.52, 0.93)),
    ("\u{E945}", "Animations", (0.58, 0.40, 0.92)),
    ("\u{E823}", "Clock & tray", (0.13, 0.64, 0.74)),
    ("\u{E9E9}", "Quick Settings", (0.93, 0.55, 0.16)),
    ("\u{ECA5}", "Widgets", (0.24, 0.68, 0.36)),
    ("\u{E946}", "About", (0.50, 0.53, 0.58)),
];

/// Dock background presets: id, name, colour, blur.
pub(crate) const BACKGROUNDS: [(&str, &str, &str, bool); 8] = [
    ("system", "Follow Windows", "system", true),
    ("liquid", "Liquid glass", "liquid", true),
    ("acrylic", "Acrylic", "acrylic", true),
    ("mica", "Mica", "mica", false),
    ("dark", "Dark glass", "#1C1C1E66", true),
    ("light", "Light glass", "#F2F2F799", true),
    ("clear", "Clear glass", "#FFFFFF14", true),
    ("black", "Solid black", "#000000FF", false),
];

/// Tile colours behind icons: (choice, label, setting).
const TILES: [(&str, &str, &str); 6] = [
    ("auto", "From each icon", "auto"),
    ("dark", "Dark", "#2C2C2EFF"),
    ("light", "Light", "#F2F2F7FF"),
    ("graphite", "Graphite", "#48484AFF"),
    ("black", "Black", "#000000FF"),
    ("frost", "Frosted", "#FFFFFF33"),
];

/// Colours for the running-app mark: (choice, label, setting).
const MARK_COLORS: [(&str, &str, &str); 7] = [
    ("white", "White", "#FFFFFFE0"),
    ("blue", "Blue", "#0A84FFFF"),
    ("green", "Green", "#30D158FF"),
    ("orange", "Orange", "#FF9F0AFF"),
    ("pink", "Pink", "#FF375FFF"),
    ("purple", "Purple", "#BF5AF2FF"),
    ("yellow", "Yellow", "#FFD60AFF"),
];

/// The dock's outline: (choice, label, setting).
const OUTLINES: [(&str, &str, &str); 3] = [("none", "None", "#FFFFFF00"), ("subtle", "Subtle", "#FFFFFF2E"), ("bright", "Bright", "#FFFFFF73")];

/// Which of `presets` the setting `value` is ("custom" when none).
fn preset(presets: &[(&str, &str, &str)], value: &str) -> String {
    presets.iter().find(|p| p.2.eq_ignore_ascii_case(value.trim())).map_or("custom".into(), |p| p.0.to_string())
}

/// The dropdown entries for `presets`, plus "Custom" while the settings file holds another value.
fn choices(presets: &[(&str, &str, &str)], current: &str) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = presets.iter().map(|p| (p.0.to_string(), p.1.to_string())).collect();
    if current == "custom" {
        v.push(("custom".into(), "Custom".into()));
    }
    v
}

#[derive(Clone)]
enum Kind {
    Toggle,
    Slider { min: f32, max: f32, step: f32, unit: &'static str, decimals: usize },
    Choice(Vec<(String, String)>),
    Button(&'static str),
    /// A card that opens its own page (`card` of the page's cards); `switch`: the card carries
    /// its feature's on/off switch (the row's key).
    Open { card: usize, switch: bool },
    /// A search result: opens the page (and card) the setting is on, and shows it.
    Jump { page: usize, card: Option<usize> },
    /// A one-line text box (what it shows while empty).
    Text(&'static str),
    Note,
}

/// A widget width slider at its left end: "Auto" (fits what it shows).
const WIDTH_AUTO: f32 = 90.0;

#[derive(Clone)]
struct Row {
    key: &'static str,
    icon: &'static str,
    title: String,
    desc: String,
    kind: Kind,
    enabled: bool,
}

fn row(key: &'static str, icon: &'static str, title: &str, desc: &str, kind: Kind) -> Row {
    Row { key, icon, title: title.into(), desc: desc.into(), kind, enabled: true }
}

struct Section {
    header: Option<&'static str>,
    rows: Vec<Row>,
}

/// A card on a page: it opens a page of its own.
struct Card {
    icon: &'static str,
    title: &'static str,
    /// The setting that switches its feature on or off, shown on the card itself.
    switch: Option<&'static str>,
    /// How it's set now, in a few words.
    summary: String,
    sections: Vec<Section>,
}

/// A page: its cards, then what's on the page itself.
struct Page {
    cards: Vec<Card>,
    sections: Vec<Section>,
}

/// A card on the page, where it was laid out (unscrolled pixels).
struct Placed {
    row: Row,
    card: D2D_RECT_F,
    ctl: D2D_RECT_F,
    title_h: f32,
    desc_h: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Nav(usize),
    Row(usize),
    /// A card (anywhere but its switch): opens its own page.
    Open(usize),
    /// The back arrow or the page's name in the title, on a card's own page.
    Back,
    /// The search box.
    Search,
}

/// What a click asks for that must happen outside the window's own state (menus run their own loop).
enum Action {
    Choose { key: &'static str, options: Vec<(String, String)>, current: String, anchor: RECT, min_w: f32 },
    Button(&'static str),
}

struct Fonts {
    scale: f32,
    body: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    title: IDWriteTextFormat,
    section: IDWriteTextFormat,
    nav_icon: IDWriteTextFormat,
    card_icon: IDWriteTextFormat,
    chevron: IDWriteTextFormat,
}

/// WinUI 3's theme colours.
pub(crate) struct Pal {
    pub(crate) text: D2D1_COLOR_F,
    pub(crate) text2: D2D1_COLOR_F,
    pub(crate) card: D2D1_COLOR_F,
    pub(crate) card_stroke: D2D1_COLOR_F,
    pub(crate) layer: D2D1_COLOR_F,
    pub(crate) layer_stroke: D2D1_COLOR_F,
    pub(crate) subtle: D2D1_COLOR_F,
    pub(crate) subtle_press: D2D1_COLOR_F,
    pub(crate) ctl: D2D1_COLOR_F,
    pub(crate) ctl_hover: D2D1_COLOR_F,
    pub(crate) ctl_press: D2D1_COLOR_F,
    pub(crate) ctl_stroke: D2D1_COLOR_F,
    pub(crate) strong: D2D1_COLOR_F,
    pub(crate) knob_off: D2D1_COLOR_F,
    pub(crate) knob_on: D2D1_COLOR_F,
    pub(crate) thumb: D2D1_COLOR_F,
    pub(crate) thumb_stroke: D2D1_COLOR_F,
    pub(crate) accent: D2D1_COLOR_F,
}

pub(crate) fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

pub(crate) fn palette(dark: bool, accent: D2D1_COLOR_F) -> Pal {
    if dark {
        Pal {
            text: rgba(1.0, 1.0, 1.0, 1.0),
            text2: rgba(1.0, 1.0, 1.0, 0.786),
            card: rgba(1.0, 1.0, 1.0, 0.051),
            card_stroke: rgba(0.0, 0.0, 0.0, 0.10),
            layer: rgba(0.227, 0.227, 0.227, 0.30),
            layer_stroke: rgba(0.0, 0.0, 0.0, 0.10),
            subtle: rgba(1.0, 1.0, 1.0, 0.061),
            subtle_press: rgba(1.0, 1.0, 1.0, 0.042),
            ctl: rgba(1.0, 1.0, 1.0, 0.061),
            ctl_hover: rgba(1.0, 1.0, 1.0, 0.084),
            ctl_press: rgba(1.0, 1.0, 1.0, 0.033),
            ctl_stroke: rgba(1.0, 1.0, 1.0, 0.07),
            strong: rgba(1.0, 1.0, 1.0, 0.545),
            knob_off: rgba(1.0, 1.0, 1.0, 0.786),
            knob_on: rgba(0.0, 0.0, 0.0, 1.0),
            thumb: rgba(0.271, 0.271, 0.271, 1.0),
            thumb_stroke: rgba(1.0, 1.0, 1.0, 0.094),
            accent,
        }
    } else {
        Pal {
            text: rgba(0.0, 0.0, 0.0, 0.894),
            text2: rgba(0.0, 0.0, 0.0, 0.62),
            card: rgba(1.0, 1.0, 1.0, 0.70),
            card_stroke: rgba(0.0, 0.0, 0.0, 0.059),
            layer: rgba(1.0, 1.0, 1.0, 0.5),
            layer_stroke: rgba(0.0, 0.0, 0.0, 0.059),
            subtle: rgba(0.0, 0.0, 0.0, 0.037),
            subtle_press: rgba(0.0, 0.0, 0.0, 0.024),
            ctl: rgba(1.0, 1.0, 1.0, 0.70),
            ctl_hover: rgba(0.976, 0.976, 0.976, 0.5),
            ctl_press: rgba(0.976, 0.976, 0.976, 0.3),
            ctl_stroke: rgba(0.0, 0.0, 0.0, 0.08),
            strong: rgba(0.0, 0.0, 0.0, 0.447),
            knob_off: rgba(0.0, 0.0, 0.0, 0.62),
            knob_on: rgba(1.0, 1.0, 1.0, 1.0),
            thumb: rgba(1.0, 1.0, 1.0, 1.0),
            thumb_stroke: rgba(0.0, 0.0, 0.0, 0.06),
            accent,
        }
    }
}

/// Dark or light, and the accent colour WinUI uses for that theme.
pub fn theme() -> (bool, D2D1_COLOR_F) {
    let ui = UISettings::new().ok();
    let dark = ui.as_ref().and_then(|u| u.GetColorValue(UIColorType::Background).ok()).is_none_or(|c| c.R < 128);
    (dark, accent_for(ui.as_ref(), dark))
}

fn accent_for(ui: Option<&UISettings>, dark: bool) -> D2D1_COLOR_F {
    let kind = if dark { UIColorType::AccentLight2 } else { UIColorType::AccentDark1 };
    ui.and_then(|u| u.GetColorValue(kind).ok())
        .map(|c| rgba(c.R as f32 / 255.0, c.G as f32 / 255.0, c.B as f32 / 255.0, 1.0))
        .unwrap_or(if dark { rgba(0.6, 0.85, 1.0, 1.0) } else { rgba(0.0, 0.37, 0.72, 1.0) })
}

/// The "icon_theme" setting: 0 = follow Windows, 1 = light, 2 = dark.
static ICON_THEME: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn set_icon_theme(v: &str) {
    let n = match v.trim().to_ascii_lowercase().as_str() {
        "light" => 1,
        "dark" => 2,
        _ => 0,
    };
    ICON_THEME.store(n, std::sync::atomic::Ordering::Relaxed);
}

/// Like [`theme`], for drawing the dock's icons: light or dark as the "icon_theme" setting says.
pub fn icon_theme() -> (bool, D2D1_COLOR_F) {
    match ICON_THEME.load(std::sync::atomic::Ordering::Relaxed) {
        0 => theme(),
        n => (n == 2, accent_for(UISettings::new().ok().as_ref(), n == 2)),
    }
}

pub(crate) fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

pub(crate) fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn shifted(r: &D2D_RECT_F, dy: f32) -> D2D_RECT_F {
    rect(r.left, r.top + dy, r.right, r.bottom + dy)
}

pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

struct Settings {
    hwnd: HWND,
    _gfx: Gfx,
    surface: CompositionDrawingSurface,
    _sprite: SpriteVisual,
    dwrite: IDWriteFactory,
    fonts: Option<Fonts>,
    cfg: Config,
    saved_cfg: Config,
    startup: bool,
    displays: Vec<String>,
    page: usize,
    /// The card whose own page is open (of the page's cards), and where the page was
    /// scrolled to before it opened.
    sub: Option<usize>,
    parent_scroll: f32,
    /// Which way the page on show came in: 1 from the right (a card opened), -1 from the left
    /// (back from one), 0 from below.
    slide: f32,
    scroll: f32,
    scroll_to: f32,
    max_scroll: f32,
    content_h: f32,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    dragging: Option<usize>,
    /// The scroll bar: held (where on the bar it was grabbed), and the mouse over it.
    bar_drag: Option<f32>,
    bar_hover: bool,
    placed: Vec<Placed>,
    /// On a card's own page: see [`Settings::find_breadcrumb`].
    crumb: Option<(&'static str, f32)>,
    headers: Vec<(&'static str, f32)>,
    /// Toggle knobs mid-slide: key and position 0 (off) .. 1 (on).
    knobs: Vec<(&'static str, f32)>,
    /// Hover highlights fading in or out: what, and how lit (0..1).
    glows: Vec<(Hit, f32)>,
    /// When the page on show started coming in (its title and cards slide up and fade in, one
    /// after another); None once they're all in.
    entered: Option<Instant>,
    /// The selection pill in the navigation pane (y, pixels), gliding between items.
    indicator: f32,
    w: f32,
    h: f32,
    s: f32,
    dark: bool,
    accent: D2D1_COLOR_F,
    last_save: Instant,
    /// Drives the animations at the display's refresh rate, and when the last frame was.
    frames: crate::frames::FrameClock,
    anim_last: Option<Instant>,
    save_pending: bool,
    /// The last save was a quick one (while dragging) that may not have reached the disk.
    unsynced: bool,
    /// The settings file as it was before this drag's quick saves (it becomes the backup).
    committed: Option<String>,
    tracking: bool,
    /// What's typed in the search box (the page shows what it finds while there's any).
    query: String,
    /// A setting just found by search, lit up for a moment: its key and since when.
    flash: Option<(&'static str, Instant)>,
    /// The text box being typed in: its setting and what's in it so far.
    editing: Option<(&'static str, crate::textedit::TextEdit)>,
}

thread_local! {
    static WIN: RefCell<Option<Settings>> = const { RefCell::new(None) };
}

/// Runs `f` on the open settings window. Does nothing if it's closed or already busy
/// (a message arriving while a menu is open, for instance).
fn with<R>(f: impl FnOnce(&mut Settings) -> R) -> Option<R> {
    WIN.with(|w| {
        let mut b = w.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

/// The Widgets page.
pub const WIDGETS_PAGE: usize = 5;

/// Opens the settings window on page `page`, or on the own page of its card `card`.
pub fn open_on(engine: &Rc<Engine>, page: usize, card: Option<usize>) {
    open(engine);
    with(|s| {
        if (s.page != page || s.sub != card || !s.query_now().is_empty()) && page < PAGES.len() {
            s.go(page, card, 0.0);
            s.indicator = s.nav_rect(page).top + 10.0 * s.s;
            s.draw();
        }
    });
}

/// Opens the settings window on widget `id`'s own page.
pub fn open_widget(engine: &Rc<Engine>, id: crate::widgets::WidgetId) {
    let card = crate::widgets::WidgetId::ALL.iter().position(|w| *w == id);
    open_on(engine, WIDGETS_PAGE, card);
}

/// Opens the settings window, or brings it to the front if it's already open.
pub fn open(engine: &Rc<Engine>) {
    if let Some(h) = WIN.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|s| s.hwnd))) {
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    let Some(s) = create(engine) else { return };
    let hwnd = s.hwnd;
    WIN.with(|w| *w.borrow_mut() = Some(s));
    with(|s| {
        s.resize();
        s.indicator = s.nav_rect(s.page).top + 10.0 * s.s;
        s.enter_page();
        s.draw();
    });
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    crate::refresh_soon();
}

pub fn diagnostics_changed() {
    with(|s| s.draw());
}

/// The config file changed (from here, the dock's menu, or an editor): show the new values.
pub fn config_changed() {
    with(|s| {
        if s.dragging.is_some() || s.save_pending {
            return;
        }
        s.cfg = Config::load().0;
        s.saved_cfg = s.cfg.clone();
        s.startup = crate::dock::startup_enabled();
        s.displays = display_names();
        s.draw();
        s.start_anim();
    });
}

fn display_names() -> Vec<String> {
    crate::dock::list_displays()
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let main = if d.primary { ", main" } else { "" };
            format!("Display {} ({} x {}{main})", i + 1, d.rect.right - d.rect.left, d.rect.bottom - d.rect.top)
        })
        .collect()
}

fn create(engine: &Rc<Engine>) -> Option<Settings> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockSettings"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            // The app's icon, built into the program (see build.rs), for the title bar and taskbar.
            hIcon: LoadIconW(HINSTANCE(instance.0), PCWSTR(1 as *const u16)).unwrap_or_default(),
            ..Default::default()
        });
        let dpi = GetDpiForSystem() as f32 / 96.0;
        let mut wa = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let (w, h) = (((1040.0 * dpi) as i32).min(wa.right - wa.left), ((720.0 * dpi) as i32).min(wa.bottom - wa.top));
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("HarborDockSettings"),
            w!("Not Another Dock Settings"),
            WS_OVERLAPPEDWINDOW,
            wa.left + (wa.right - wa.left - w) / 2,
            wa.top + (wa.bottom - wa.top - h) / 2,
            w,
            h,
            None,
            None,
            HINSTANCE(instance.0),
            None,
        )
        .ok()?;
        let (dark, accent) = theme();
        apply_window_theme(hwnd, dark);
        // Mica: the window's backdrop is the desktop wallpaper, softly blurred and tinted.
        let mica = DWMSBT_MAINWINDOW;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &mica as *const _ as *const _, 4);
        let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 });
        let gfx = Gfx::new(engine, hwnd).ok()?;
        let surface = gfx.new_surface(1.0, 1.0).ok()?;
        let brush = gfx.compositor.CreateSurfaceBrushWithSurface(&surface).ok()?;
        let _ = brush.SetStretch(CompositionStretch::None);
        let _ = brush.SetHorizontalAlignmentRatio(0.0);
        let _ = brush.SetVerticalAlignmentRatio(0.0);
        let sprite = gfx.compositor.CreateSpriteVisual().ok()?;
        let _ = sprite.SetBrush(&brush);
        let _ = sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0));
        gfx.root.Children().ok()?.InsertAtTop(&sprite).ok()?;
        let dwrite = gfx.dwrite();
        let cfg = Config::load().0;
        Some(Settings {
            hwnd,
            _gfx: gfx,
            surface,
            _sprite: sprite,
            dwrite,
            fonts: None,
            saved_cfg: cfg.clone(),
            cfg,
            startup: crate::dock::startup_enabled(),
            displays: display_names(),
            page: 0,
            sub: None,
            parent_scroll: 0.0,
            slide: 0.0,
            scroll: 0.0,
            scroll_to: 0.0,
            max_scroll: 0.0,
            content_h: 0.0,
            hover: None,
            pressed: None,
            dragging: None,
            bar_drag: None,
            bar_hover: false,
            placed: Vec::new(),
            crumb: None,
            headers: Vec::new(),
            knobs: Vec::new(),
            glows: Vec::new(),
            entered: None,
            indicator: 0.0,
            w: 0.0,
            h: 0.0,
            s: dpi,
            dark,
            accent,
            last_save: Instant::now(),
            frames: crate::frames::FrameClock::new(),
            anim_last: None,
            save_pending: false,
            unsynced: false,
            committed: None,
            tracking: false,
            query: String::new(),
            flash: None,
            editing: None,
        })
    }
}

pub(crate) fn apply_window_theme(hwnd: HWND, dark: bool) {
    let v = BOOL(dark as i32);
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const _ as *const _, 4);
    }
}

/// What the pages are built from: the settings, plus what Windows says (start with Windows,
/// the displays). Kept apart from the window so the pages can be checked in tests.
struct View<'a> {
    cfg: &'a Config,
    startup: bool,
    displays: &'a [String],
}

impl View<'_> {
    fn get_bool(&self, key: &str) -> bool {
        let c = &self.cfg;
        match key {
            "show_labels" => c.show_labels,
            "auto_hide" => c.auto_hide,
            "smart_hide" => c.smart_hide,
            "hide_in_fullscreen" => c.hide_in_fullscreen,
            "show_running_apps" => c.show_running_apps,
            "drag_to_pin" => c.drag_to_pin,
            "recycle_bin" => c.recycle_bin,
            "window_previews" => c.window_previews,
            "startup" => self.startup,
            "status_area" => c.status_area,
            "clock_seconds" => c.clock_seconds,
            "now_playing" => c.now_playing,
            "now_playing_art" => c.now_playing_art,
            "now_playing_controls" => c.now_playing_controls,
            "now_playing_bar" => c.now_playing_bar,
            "steady_blur" => c.steady_blur,
            "show_in_recordings" => c.show_in_recordings,
            "now_playing_paused" => c.now_playing_paused,
            "now_playing_app_icon" => c.now_playing_app_icon,
            "weather" => c.weather,
            "weather_fahrenheit" => c.weather_fahrenheit,
            "resources" => c.resources,
            "resources_cpu" => c.resources_cpu,
            "resources_memory" => c.resources_memory,
            "resources_gpu" => c.resources_gpu,
            "resources_network" => c.resources_network,
            "stocks" => c.stocks,
            "battery_hub" => c.battery_hub,
            "battery_hub_hidden" => c.battery_hub_hidden,
            "steam_downloads" => c.steam_downloads,
            "downloads_browsers" => c.downloads_browsers,
            "codex_usage" => c.codex_usage,
            "claude_usage" => c.claude_usage,
            "preview_title_bold" => c.preview_title_bold,
            "hide_taskbar" => c.hide_taskbar,
            "magic_lamp" => c.magic_lamp,
            "oled_care" => c.oled_care,
            "auto_update" => c.auto_update,
            "bounce_on_launch" => c.bounce_on_launch,
            "only_this_display_apps" => c.only_this_display_apps,
            "qs_brightness" => c.qs_brightness,
            "qs_brightness_all" => c.qs_brightness_all,
            "qs_volume" => c.qs_volume,
            "qs_mic" => c.qs_mic,
            "qs_devices" => c.qs_devices,
            "qs_battery" => c.qs_battery,
            "reduce_motion" => c.reduce_motion,
            _ => false,
        }
    }

    fn get_num(&self, key: &str) -> f32 {
        let c = &self.cfg;
        match key {
            "icon_size" => c.icon_size,
            "preview_title_size" => c.preview_title_size,
            "liquid_blur" => c.liquid_blur,
            "liquid_vivid" => c.liquid_vivid,
            "liquid_bend" => c.liquid_bend,
            "liquid_rim" => c.liquid_rim,
            "liquid_dark" => c.liquid_dark,
            "magnification" => c.magnification,
            "magnify_range" => c.magnify_range,
            "corner_radius" => c.corner_radius,
            "spacing" => c.spacing,
            "pill_spacing" => c.pill_spacing,
            "bottom_margin" => c.bottom_margin,
            "animation_ms" => c.animation_ms as f32,
            "auto_hide_delay_ms" => c.auto_hide_delay_ms as f32,
            "tip_delay_ms" => c.tip_delay_ms as f32,
            "anim_speed" => c.anim_speed,
            "popup_speed" => c.popup_speed,
            "lamp_speed" => c.lamp_speed,
            "preview_speed" => c.preview_speed,
            "padding" => c.padding,
            "background_opacity" => (crate::config::parse_color(&c.background_color, (0, 0, 0, 0x66)).3 as f32 * 100.0 / 255.0).round(),
            k if k.starts_with("width:") => c.widget_widths.get(&k[6..]).copied().unwrap_or(WIDTH_AUTO).max(WIDTH_AUTO),
            _ => 0.0,
        }
    }

    fn get_text(&self, key: &str) -> String {
        match key {
            "weather_city" => self.cfg.weather_city.clone(),
            "stocks_symbols" => self.cfg.stocks_symbols.clone(),
            _ => String::new(),
        }
    }

    fn get_choice(&self, key: &str) -> String {
        let c = &self.cfg;
        match key {
            "icon_shape" => crate::gfx::IconShape::from_setting(&c.icon_shape).setting().into(),
            "icon_style" => {
                let st = c.effective_icon_style();
                crate::gfx::IconStyle::ALL.iter().find(|s| s.0 == st).map_or("flat", |s| s.1).into()
            }
            "icon_tint" => crate::gfx::IconTint::from_setting(&c.icon_tint).setting().into(),
            "icon_background" => preset(&TILES, if c.icon_background.trim().is_empty() { "auto" } else { &c.icon_background }),
            "indicator_color" => preset(&MARK_COLORS, &c.indicator_color),
            "lamp_style" => if c.lamp_style.trim().eq_ignore_ascii_case("genie") { "genie".into() } else { "scale".into() },
            "indicator_style" => match c.indicator_style.trim().to_lowercase().as_str() {
                "line" | "bar" => "line".into(),
                "none" | "off" | "hidden" => "none".into(),
                _ => "dot".into(),
            },
            // A colour preset is still that preset at another opacity.
            "background" => {
                let rgb = |v: &str| {
                    let v = v.trim();
                    if v.starts_with('#') { v.get(..7).unwrap_or(v).to_ascii_uppercase() } else { v.to_ascii_lowercase() }
                };
                BACKGROUNDS.iter().find(|b| rgb(b.2) == rgb(&c.background_color)).map_or("custom".into(), |b| b.0.to_string())
            }
            "border" => {
                if crate::config::parse_color(&c.border_color, (255, 255, 255, 0x2E)).3 == 0 { "none".into() } else { preset(&OUTLINES, &c.border_color) }
            }
            "startup_mode" => crate::startup::mode(),
            "icon_theme" => match c.icon_theme.trim().to_ascii_lowercase().as_str() {
                "light" => "light".into(),
                "dark" => "dark".into(),
                _ => "auto".into(),
            },
            "display" => {
                let d = c.display.trim().to_lowercase();
                if d == "all" || d.parse::<usize>().is_ok_and(|n| n >= 1 && n <= self.displays.len()) { d } else { "main".into() }
            }
            _ => String::new(),
        }
    }

    /// How setting `key` is set now, as its row shows it: a drop-down's choice, a slider's value.
    fn shown(&self, sections: &[Section], key: &str) -> String {
        let Some(r) = sections.iter().flat_map(|s| s.rows.iter()).find(|r| r.key == key) else { return String::new() };
        match &r.kind {
            Kind::Choice(options) => {
                let cur = self.get_choice(key);
                options.iter().find(|o| o.0 == cur).map_or(cur, |o| o.1.clone())
            }
            Kind::Slider { unit, decimals, .. } => {
                let v = self.get_num(key);
                if key.starts_with("width:") && v <= WIDTH_AUTO { "Auto".into() } else { format!("{v:.prec$}{unit}", prec = *decimals) }
            }
            Kind::Toggle => if self.get_bool(key) { "On" } else { "Off" }.into(),
            Kind::Text(_) => self.get_text(key),
            _ => String::new(),
        }
    }

    /// The parts of `parts` that are switched on, joined with " · " (or `none` if none is).
    fn list(parts: &[(bool, &str)], none: &str) -> String {
        let on: Vec<&str> = parts.iter().filter(|p| p.0).map(|p| p.1).collect();
        if on.is_empty() { none.into() } else { on.join(" · ") }
    }

    /// Page `page`: its cards (each opens its own page), then what's on the page itself.
    fn page(&self, page: usize) -> Page {
        use Kind::*;
        let px = |min: f32, max: f32| Slider { min, max, step: 1.0, unit: " px", decimals: 0 };
        let c = self.cfg;
        let card = |icon: &'static str, title: &'static str, switch: Option<&'static str>, sections: Vec<Section>| Card { icon, title, switch, summary: String::new(), sections };
        let one = |rows: Vec<Row>| vec![Section { header: None, rows }];
        match page {
            0 => {
                let mut backgrounds: Vec<(String, String)> = BACKGROUNDS.iter().map(|b| (b.0.to_string(), b.1.to_string())).collect();
                if self.get_choice("background") == "custom" {
                    backgrounds.push(("custom".into(), "Custom".into()));
                }
                let freeform = c.effective_icon_style() == crate::gfx::IconStyle::Freeform;
                let glyphs = matches!(c.effective_icon_style(), crate::gfx::IconStyle::Mono | crate::gfx::IconStyle::Material);
                let mut icons = card(
                    "\u{E71D}",
                    "Icons",
                    None,
                    one(vec![
                        row("icon_size", "\u{E71D}", "Icon size", "How big the app icons are", px(32.0, 96.0)),
                        row("magnification", "\u{E71E}", "Magnification", "How much the icon under the mouse grows", Slider { min: 1.0, max: 3.0, step: 0.05, unit: "×", decimals: 2 }),
                        row("magnify_range", "\u{E8A9}", "Magnification spread", "How many neighbouring icons grow with it", Slider { min: 1.0, max: 5.0, step: 0.25, unit: " icons", decimals: 2 }),
                        row("icon_style", "\u{E7F7}", "Icon style", "How the tiles are drawn", Choice(crate::gfx::IconStyle::ALL.iter().map(|s| (s.1.to_string(), s.2.to_string())).collect())),
                        row(
                            "icon_theme",
                            "\u{E793}",
                            "Icon theme",
                            "Draw the icons for light or dark mode, or follow Windows",
                            Choice(vec![("auto".into(), "Follow Windows".into()), ("light".into(), "Light".into()), ("dark".into(), "Dark".into())]),
                        ),
                        Row {
                            enabled: glyphs,
                            ..row(
                                "icon_tint",
                                "\u{E2B1}",
                                "Glyph colour",
                                "For Monochrome and Material You: plain, the Windows accent colour, or each app's own colour",
                                Choice(crate::gfx::IconTint::ALL.iter().map(|t| (t.1.to_string(), t.2.to_string())).collect()),
                            )
                        },
                        Row {
                            enabled: !freeform,
                            ..row(
                                "icon_shape",
                                "\u{E790}",
                                "Icon shape",
                                "Give every app icon the same outline",
                                Choice(crate::gfx::IconShape::ALL.iter().map(|s| (s.1.to_string(), s.2.to_string())).collect()),
                            )
                        },
                        Row { enabled: !freeform, ..row("icon_background", "\u{E771}", "Tile colour", "The colour behind each icon", Choice(choices(&TILES, &self.get_choice("icon_background")))) },
                        row("show_labels", "\u{E8EC}", "Show app names", "Show the name above the icon under the mouse", Toggle),
                    ]),
                );
                let shape = if freeform { String::new() } else { format!(" · {}", self.shown(&icons.sections, "icon_shape")) };
                icons.summary = format!("{} · {}{shape}", self.shown(&icons.sections, "icon_size"), self.shown(&icons.sections, "icon_style"));
                let mut mark = card(
                    "\u{E7C8}",
                    "Running app mark",
                    None,
                    one(vec![
                        row(
                            "indicator_style",
                            "\u{E7C8}",
                            "Running app mark",
                            "What shows under apps that are open",
                            Choice(vec![("dot".into(), "Dot".into()), ("line".into(), "Line".into()), ("none".into(), "None".into())]),
                        ),
                        Row {
                            enabled: self.get_choice("indicator_style") != "none",
                            ..row("indicator_color", "\u{E790}", "Mark colour", "", Choice(choices(&MARK_COLORS, &self.get_choice("indicator_color"))))
                        },
                    ]),
                );
                mark.summary = if self.get_choice("indicator_style") == "none" {
                    "None".into()
                } else {
                    format!("{} · {}", self.shown(&mark.sections, "indicator_style"), self.shown(&mark.sections, "indicator_color"))
                };
                let mut background = vec![Section {
                    header: None,
                    rows: vec![
                        row("background", "\u{E771}", "Dock background", "Glass blurs what's behind the dock. Acrylic is frosted like Windows' menus, Mica shows your wallpaper softly. Liquid glass bends what's behind it", Choice(backgrounds)),
                        Row {
                            enabled: c.background_blur && self.get_choice("background") != "liquid",
                            ..row("steady_blur", "\u{E7B3}", "Steady blur", "Not Another Dock draws the blur itself, so it never flickers to see-through", Toggle)
                        },
                        Row {
                            enabled: self.get_choice("background") == "liquid" || (c.background_blur && c.steady_blur),
                            ..row("show_in_recordings", "\u{E714}", "Show the dock in recordings", "Steady blur and Liquid glass hide the dock from screenshots and recordings. On: the dock shows, and its glass shows what's just above it", Toggle)
                        },
                        Row {
                            enabled: c.background_color.trim().starts_with('#'),
                            ..row(
                                "background_opacity",
                                "\u{E706}",
                                "Background opacity",
                                "Lower lets more of what's behind the dock show through",
                                Slider { min: 0.0, max: 100.0, step: 1.0, unit: " %", decimals: 0 },
                            )
                        },
                    ],
                }];
                // Fine-tuning for liquid glass, while it's the chosen background.
                if self.get_choice("background") == "liquid" {
                    let pct = Slider { min: 0.0, max: 100.0, step: 1.0, unit: " %", decimals: 0 };
                    background.push(Section {
                        header: Some("Liquid glass"),
                        rows: vec![
                            row("liquid_bend", "\u{E7AD}", "Edge bending", "How strongly the glass bends what's behind its edges", Slider { min: 0.0, max: 40.0, step: 1.0, unit: " px", decimals: 0 }),
                            row("liquid_blur", "\u{E7B3}", "Blur", "0 = crystal clear", Slider { min: 0.0, max: 12.0, step: 0.2, unit: " px", decimals: 1 }),
                            row("liquid_vivid", "\u{E790}", "Colour boost", "How vivid things behind the glass look (1 = as they are)", Slider { min: 0.5, max: 2.5, step: 0.05, unit: "×", decimals: 2 }),
                            row("liquid_dark", "\u{E706}", "Darkness", "Darken the glass so the clock and icons stand out", Slider { min: 0.0, max: 80.0, step: 1.0, unit: " %", decimals: 0 }),
                            row("liquid_rim", "\u{E7E6}", "Edge highlight", "How bright the light along the glass edge is", pct),
                        ],
                    });
                }
                let mut background = card("\u{E771}", "Background", None, background);
                background.summary = self.shown(&background.sections, "background");
                let mut shape = card(
                    "\u{E81E}",
                    "Shape & spacing",
                    None,
                    one(vec![
                        row("border", "\u{E81E}", "Outline", "The thin line around the dock", Choice(choices(&OUTLINES, &self.get_choice("border")))),
                        row("corner_radius", "\u{E81E}", "Corner roundness", "", px(0.0, 40.0)),
                        row("padding", "\u{E740}", "Dock thickness", "Space between the icons and the dock's edge", px(0.0, 30.0)),
                        row("spacing", "\u{E7C4}", "Space between icons", "", px(0.0, 30.0)),
                        row("pill_spacing", "\u{E7C4}", "Space between pills", "Set to 0 to join the dock sections", px(0.0, Config::MAX_PILL_SPACING)),
                        row("bottom_margin", "\u{E740}", "Gap below the dock", "Distance from the bottom of the screen", px(0.0, 60.0)),
                    ]),
                );
                shape.summary = format!("Corners {} · Outline {}", self.shown(&shape.sections, "corner_radius"), self.shown(&shape.sections, "border").to_lowercase());
                Page { cards: vec![icons, mark, background, shape], sections: Vec::new() }
            }
            1 => {
                let auto = c.auto_hide;
                let mut hiding = card(
                    "\u{E7C4}",
                    "Hiding",
                    Some("auto_hide"),
                    one(vec![
                        row("auto_hide", "\u{E7C4}", "Automatically hide the dock", "Push the mouse to the bottom edge of the screen to bring it back", Toggle),
                        Row { enabled: auto, ..row("smart_hide", "\u{E7C4}", "Only hide when a window is in the way", "When nothing covers the dock, it stays visible", Toggle) },
                        Row {
                            enabled: auto,
                            ..row("auto_hide_delay_ms", "\u{E916}", "Hide delay", "How long to wait after the mouse leaves", Slider { min: 0.0, max: 2000.0, step: 50.0, unit: " ms", decimals: 0 })
                        },
                        row("hide_in_fullscreen", "\u{E740}", "Hide during full-screen apps", "Games and videos get the whole screen", Toggle),
                    ]),
                );
                hiding.summary = match (auto, c.smart_hide) {
                    (false, _) => "Always shown".into(),
                    (true, true) => "Hides when a window is in the way".into(),
                    (true, false) => "Hides when the mouse leaves".into(),
                };
                let mut apps = card(
                    "\u{E890}",
                    "Apps & previews",
                    None,
                    one(vec![
                        row("show_running_apps", "\u{E71D}", "Show open apps that aren't pinned", "They appear after a divider", Toggle),
                        row("drag_to_pin", "\u{E718}", "Drag to pin", "Drop a file, shortcut or app from Explorer, the desktop or Start onto the dock to keep it there", Toggle),
                        row("recycle_bin", "\u{E74D}", "Recycle Bin", "At the end of the dock. Drop files on it to recycle them; right-click to empty it", Toggle),
                        row("window_previews", "\u{E890}", "Window previews", "Rest the mouse on an open app to see each of its windows", Toggle),
                        row("preview_title_size", "\u{E8D2}", "Preview title size", "How big window names are over the previews", Slider { min: 9.0, max: 20.0, step: 1.0, unit: " pt", decimals: 0 }),
                        row("preview_title_bold", "\u{E8DD}", "Bold preview titles", "Window names over the previews in bold", Toggle),
                    ]),
                );
                apps.summary = Self::list(&[(c.show_running_apps, "Open apps shown"), (c.window_previews, "Window previews")], "Pinned apps only");
                let mut starting = card(
                    "\u{E7E8}",
                    "Starting",
                    if cfg!(feature = "store") { None } else { Some("startup") },
                    one(if cfg!(feature = "store") {
                        vec![row("store_startup", "\u{E7E8}", "Start with Windows", "Manage Not Another Dock in Windows Startup apps", Button("Open"))]
                    } else { vec![
                        row("startup", "\u{E7E8}", "Start with Windows", "Open Not Another Dock when you sign in", Toggle),
                        Row {
                            enabled: self.startup,
                            ..row(
                                "startup_mode",
                                "\u{E945}",
                                "How it starts",
                                crate::startup::MODES.iter().find(|m| m.0 == crate::startup::mode()).map_or("", |m| m.3),
                                Choice(crate::startup::MODES.iter().map(|m| (m.0.to_string(), m.1.to_string())).collect()),
                            )
                        },
                        row(
                            "startup_tips",
                            "\u{E946}",
                            "About the ways to start",
                            "Normal starts with your other startup apps. Early starts first, without their wait. Service starts the dock the moment you sign in, before anything else. Early and Service may show a Windows prompt asking for your OK.",
                            Note,
                        ),
                    ] }),
                );
                starting.summary = if cfg!(feature = "store") {
                    "Managed by Windows".into()
                } else if self.startup {
                    format!("Starts with Windows · {}", self.shown(&starting.sections, "startup_mode"))
                } else {
                    "Doesn't start with Windows".into()
                };
                let mut options = vec![("main".to_string(), "Main display".to_string()), ("all".to_string(), "All displays".to_string())];
                for (i, name) in self.displays.iter().enumerate() {
                    options.push(((i + 1).to_string(), name.clone()));
                }
                let all = self.get_choice("display") == "all" && self.displays.len() > 1;
                let mut displays = card(
                    "\u{E7F4}",
                    "Displays",
                    None,
                    one(vec![
                        row("display", "\u{E7F4}", "Show the dock on", "", Choice(options)),
                        Row { enabled: all, ..row("only_this_display_apps", "\u{E7F4}", "Each dock shows only apps on its display", "With the dock on all displays", Toggle) },
                    ]),
                );
                displays.summary = self.shown(&displays.sections, "display");
                let oled = Card {
                    summary: "Drifts and dims so the dock can't burn into an OLED screen".into(),
                    ..card(
                        "\u{E706}",
                        "OLED care",
                        Some("oled_care"),
                        one(vec![row(
                            "oled_care",
                            "\u{E706}",
                            "OLED care",
                            "The dock drifts a few pixels every couple of minutes and dims when you're away, so it can't burn into an OLED screen",
                            Toggle,
                        )]),
                    )
                };
                Page { cards: vec![hiding, apps, starting, displays, oled], sections: Vec::new() }
            }
            2 => {
                let reduce = c.reduce_motion;
                let speed = Slider { min: 50.0, max: 200.0, step: 5.0, unit: " %", decimals: 0 };
                let effects = Card {
                    summary: if reduce { "Reduced motion".into() } else { Self::list(&[(c.magic_lamp, "Magic lamp"), (c.bounce_on_launch, "Bounce")], "No effects") },
                    ..card(
                        "\u{E945}",
                        "Effects",
                        None,
                        one(vec![
                            Row {
                                enabled: !reduce,
                                ..row("magic_lamp", "\u{E945}", "Magic-lamp minimize", "Windows pour into their dock icon when minimized, and back out when restored", Toggle)
                            },
                            Row {
                                enabled: !reduce && c.magic_lamp,
                                ..row(
                                    "lamp_style",
                                    "\u{E945}",
                                    "Minimize style",
                                    "Scale: the window shrinks straight into its icon. Genie: it bends into a funnel and pours in",
                                    Choice(vec![("scale".into(), "Scale".into()), ("genie".into(), "Genie".into())]),
                                )
                            },
                            Row { enabled: !reduce, ..row("bounce_on_launch", "\u{E768}", "Bounce when launching an app", "", Toggle) },
                            row("reduce_motion", "\u{E7B3}", "Reduce motion", "Short fades instead of big moves: pop-ups fade in place, no magic lamp, no bouncing", Toggle),
                        ]),
                    )
                };
                let mut speeds = card(
                    "\u{EC4A}",
                    "Speed",
                    None,
                    one(vec![
                        row("anim_speed", "\u{EC4A}", "Overall speed", "Every animation at once. Higher is faster: 200 % takes half the time", speed.clone()),
                        row("animation_ms", "\u{E916}", "Dock icons", "How long icons take to grow, slide and settle. Lower is snappier, 0 turns it off", Slider { min: 0.0, max: 400.0, step: 10.0, unit: " ms", decimals: 0 }),
                        row("popup_speed", "\u{E8A7}", "Pop-ups", "Quick Settings, the calendar and menus opening and closing", speed.clone()),
                        Row { enabled: !reduce && c.magic_lamp, ..row("lamp_speed", "\u{E945}", "Magic lamp", "Windows minimizing into the dock and coming back", speed.clone()) },
                        row("preview_speed", "\u{E890}", "Window previews", "Previews opening, closing and gliding between apps", speed),
                    ]),
                );
                speeds.summary = format!("Overall {}", self.shown(&speeds.sections, "anim_speed"));
                Page { cards: vec![effects, speeds], sections: Vec::new() }
            }
            3 => Page {
                cards: Vec::new(),
                sections: vec![
                    Section {
                        header: None,
                        rows: vec![
                            row("status_area", "\u{E823}", "Show clock and tray icons", "Time, date, tray icons, network, sound and battery at the right end of the dock", Toggle),
                            row("clock_seconds", "\u{E916}", "Show seconds", "The clock shows seconds too", Toggle),
                            row("tip_delay_ms", "\u{E823}", "Label delay", "How long to rest the mouse on the clock or a tray icon before its label shows", Slider { min: 0.0, max: 2000.0, step: 50.0, unit: " ms", decimals: 0 }),
                            row("hide_taskbar", "\u{E7C4}", "Hide the Windows taskbar", "It comes back when you quit Not Another Dock", Toggle),
                        ],
                    },
                    Section {
                        header: Some("Tips"),
                        rows: vec![row(
                            "tips",
                            "\u{E946}",
                            "Using the clock and tray",
                            "Click the clock for notifications and the calendar. Click the network or volume icons for Quick Settings, or scroll over them to change the volume. Right-click either one for more.",
                            Note,
                        )],
                    },
                ],
            },
            4 => {
                let bright = c.qs_brightness;
                let sound = c.qs_volume || c.qs_mic;
                Page {
                    cards: Vec::new(),
                    sections: vec![
                        Section {
                            header: Some("Sliders"),
                            rows: vec![
                                row("qs_brightness", "\u{E706}", "Brightness", "For screens whose brightness can be set from Windows", Toggle),
                                Row { enabled: bright, ..row("qs_brightness_all", "\u{E7F4}", "A slider for every display", "Off: only the display Quick Settings opens on", Toggle) },
                                row("qs_volume", "\u{E995}", "Volume", "", Toggle),
                                row("qs_mic", "\u{E720}", "Microphone", "Its level; click its icon to mute it", Toggle),
                                Row { enabled: sound, ..row("qs_devices", "\u{E76C}", "Choose the sound device", "An arrow by the volume and microphone sliders to pick the speakers or microphone", Toggle) },
                            ],
                        },
                        Section {
                            header: Some("Bottom bar"),
                            rows: vec![row("qs_battery", "\u{EBA7}", "Battery", "On PCs with a battery", Toggle)],
                        },
                        Section {
                            header: Some("Tips"),
                            rows: vec![row(
                                "qs_tips",
                                "\u{E946}",
                                "Choosing the tiles",
                                "Click the pencil at the bottom of Quick Settings to add or take away tiles. Drag a tile to move it.",
                                Note,
                            )],
                        },
                    ],
                }
            }
            5 => {
                let width = |key: &'static str| row(key, "\u{E9A6}", "Width", "Or drag its outer edge on the dock. All the way left: Auto (fits what it shows)", Slider { min: WIDTH_AUTO, max: 520.0, step: 10.0, unit: " px", decimals: 0 });
                let sub = |on: bool, r: Row| Row { enabled: on, ..r };
                let widget = |icon: &'static str, id: crate::widgets::WidgetId, switch: &'static str, summary: String, rows: Vec<Row>| Card { summary, ..card(icon, id.title(), Some(switch), one(rows)) };
                use crate::widgets::WidgetId as W;
                let city = c.weather_city.trim();
                let unit = if c.weather_fahrenheit { "°F" } else { "°C" };
                let symbols = c.stocks_symbols.trim();
                Page {
                    cards: vec![
                        widget(
                            "\u{E8D6}",
                            W::Music,
                            "now_playing",
                            "The song from any music app".into(),
                            vec![
                                row("now_playing", "\u{E8D6}", "Show what's playing", "The song from any music app (Spotify, a browser, Apple Music…) on the dock", Toggle),
                                sub(c.now_playing, row("now_playing_art", "\u{EB9F}", "Album art", "The cover next to the song", Toggle)),
                                sub(c.now_playing, row("now_playing_app_icon", "\u{ECAA}", "App logo", "A small logo of the app that's playing, on the cover", Toggle)),
                                sub(c.now_playing, row("now_playing_controls", "\u{E768}", "Play buttons", "Previous, play/pause and next", Toggle)),
                                sub(c.now_playing, row("now_playing_bar", "\u{E9D2}", "Progress bar", "A thin bar showing how far through the song it is", Toggle)),
                                sub(c.now_playing, row("now_playing_paused", "\u{E769}", "Keep it when paused", "Off: it goes away when the music stops", Toggle)),
                                sub(c.now_playing, width("width:music")),
                            ],
                        ),
                        widget(
                            "\u{E9CA}",
                            W::Weather,
                            "weather",
                            format!("{} · {unit}", if city.is_empty() { "Where you are" } else { city }),
                            vec![
                                row("weather", "\u{E9CA}", "Show the weather", "The temperature and sky where you are", Toggle),
                                sub(c.weather, row("weather_city", "\u{E707}", "City", "Where to show the weather for", Text("Type a city, like London"))),
                                sub(c.weather, row("weather_fahrenheit", "\u{E9CA}", "Fahrenheit", "Off: Celsius", Toggle)),
                                sub(c.weather, width("width:weather")),
                            ],
                        ),
                        widget(
                            "\u{E9D9}",
                            W::Resources,
                            "resources",
                            Self::list(&[(c.resources_cpu, "Processor"), (c.resources_memory, "Memory"), (c.resources_gpu, "Graphics"), (c.resources_network, "Network")], "Nothing chosen"),
                            vec![
                                row("resources", "\u{E9D9}", "Show resources", "How busy your PC is", Toggle),
                                sub(c.resources, row("resources_cpu", "\u{E950}", "Processor", "CPU use", Toggle)),
                                sub(c.resources, row("resources_memory", "\u{E964}", "Memory", "How much memory is in use", Toggle)),
                                sub(c.resources, row("resources_gpu", "\u{E7F4}", "Graphics", "GPU use", Toggle)),
                                sub(c.resources, row("resources_network", "\u{E839}", "Network", "Download and upload speed", Toggle)),
                                sub(c.resources, width("width:resources")),
                            ],
                        ),
                        widget(
                            "\u{E9D2}",
                            W::Stocks,
                            "stocks",
                            if symbols.is_empty() { "No symbols yet".into() } else { symbols.to_string() },
                            vec![
                                row("stocks", "\u{E9D2}", "Show stocks", "Prices and how much they moved today", Toggle),
                                sub(c.stocks, row("stocks_symbols", "\u{E8EC}", "Symbols", "Separated by commas", Text("AAPL, MSFT"))),
                                sub(c.stocks, width("width:stocks")),
                            ],
                        ),
                        widget(
                            "\u{E83F}",
                            W::Battery,
                            "battery_hub",
                            "Your wireless devices, from the BatteryHub app".into(),
                            vec![
                                row("battery_hub", "\u{E83F}", "Show device batteries", "Your wireless keyboard, mouse and headset, from the BatteryHub app", Toggle),
                                sub(c.battery_hub, row("battery_hub_hidden", "\u{E7B3}", "Include devices hidden in BatteryHub", "Show them here even if BatteryHub keeps them out of the taskbar", Toggle)),
                                sub(c.battery_hub, width("width:battery")),
                            ],
                        ),
                        widget(
                            "\u{E896}",
                            W::Steam,
                            "steam_downloads",
                            "Only while something downloads".into(),
                            vec![
                                row("steam_downloads", "\u{E896}", "Show downloads", "Only while Steam or a browser downloads something", Toggle),
                                sub(c.steam_downloads, row("downloads_browsers", "\u{E774}", "Browser downloads", "Files coming into your Downloads folder. Off: Steam only", Toggle)),
                                sub(c.steam_downloads, width("width:steam")),
                            ],
                        ),
                        widget(
                            "\u{E943}",
                            W::CodexUsage,
                            "codex_usage",
                            "Rate limits for the ChatGPT account used by Codex CLI".into(),
                            vec![
                                row("codex_usage", "\u{E943}", "Show Codex usage", "Reads usage windows from your signed-in Codex CLI", Toggle),
                                row("codex_usage_setup", "\u{E897}", "Codex CLI setup", "Install Codex CLI and sign in with ChatGPT", Button("Open guide")),
                                sub(c.codex_usage, width("width:codex_usage")),
                            ],
                        ),
                        widget(
                            "\u{E9D9}",
                            W::ClaudeUsage,
                            "claude_usage",
                            "Rate limits from the Claude Code status line".into(),
                            vec![
                                row("claude_usage", "\u{E9D9}", "Show Claude usage", "Reads the usage the Claude app saves on this PC, or your Claude Code status line", Toggle),
                                row("claude_usage_setup", "\u{E897}", "Claude Code setup", "Configure the optional local status line helper", Button("Open guide")),
                                sub(c.claude_usage, width("width:claude_usage")),
                            ],
                        ),
                    ],
                    sections: vec![Section {
                        header: Some("Tips"),
                        rows: vec![
                            row(
                                "widgets_tips",
                                "\u{E946}",
                                "Moving and sizing widgets",
                                "Drag a widget on the dock to move it to either side of the apps. Drag its outer edge to make it wider or narrower. Right-click it for its options.",
                                Note,
                            ),
                            row(
                                "widgets_tips2",
                                "\u{E946}",
                                "Using Now playing",
                                "Click the song to go to the app that's playing it. It works with any app that shows in Windows' own media controls.",
                                Note,
                            ),
                        ],
                    }],
                }
            }
            _ => Page {
                cards: Vec::new(),
                sections: vec![
                    Section {
                        header: None,
                        rows: vec![row("about", "\u{E946}", &format!("Not Another Dock {}", env!("CARGO_PKG_VERSION")), "A lightweight macOS-style dock for Windows", Note)],
                    },
                    Section {
                        header: Some("Updates"),
                        rows: if cfg!(feature = "store") {
                            vec![row("store_updates", "\u{E896}", "Microsoft Store updates", "Manage Not Another Dock updates in the Microsoft Store", Note)]
                        } else { vec![
                            row(
                                "auto_update",
                                "\u{E896}",
                                if crate::update::can_auto_install() { "Automatic updates" } else { "Check for updates automatically" },
                                if crate::update::can_auto_install() {
                                    "Download signed updates in the background and install them when you're away"
                                } else {
                                    "Check GitHub in the background. Install new releases manually."
                                },
                                Toggle,
                            ),
                            row("check_update", "\u{E895}", "Check for updates", &crate::update::status_text(), Button("Check now")),
                        ] },
                    },
                    Section {
                        header: Some("Diagnostics"),
                        rows: {
                            use crate::diagnostics::Delivery;
                            let (recording, has_report, delivery) = crate::diagnostics::status();
                            let can_send = crate::diagnostics::delivery_available();
                            let report_status = match delivery {
                                Delivery::Sending => "Sending the support log…",
                                Delivery::Sent => "Support log sent to the private GitHub inbox.",
                                Delivery::Failed => "Delivery could not be confirmed. You can still copy the support log.",
                                Delivery::Empty => "No events captured. Reproduce the issue during recording.",
                                Delivery::Idle => "Review the report before sharing it.",
                            };
                            vec![
                                Row {
                                    enabled: delivery != Delivery::Sending,
                                    ..row(
                                        "diagnostics_record", "\u{E9D9}",
                                        if can_send { "Record and send diagnostics" } else { "Record diagnostics" },
                                        if recording { "Recording. Reproduce the issue in Not Another Dock." }
                                        else if can_send { "When you stop, Not Another Dock sends app and Windows versions, app events and error codes to its private GitHub inbox." }
                                        else { "Opt in to a local support log. It is cleared when Not Another Dock quits." },
                                        Button(if recording { "Stop" } else if can_send { "Opt in" } else { "Start" }),
                                    )
                                },
                                Row {
                                    enabled: has_report,
                                    ..row("diagnostics_copy", "\u{E8C8}", "Copy support log", report_status, Button("Copy"))
                                },
                                Row {
                                    enabled: recording,
                                    ..row("diagnostics_discard", "\u{E74D}", "Discard recording", "Clear the current recording without sending a report.", Button("Discard"))
                                },
                            ]
                        },
                    },
                    Section {
                        header: Some("More"),
                        rows: vec![
                            row("setup", "\u{E8FC}", "Run setup again", "The short guide from the first start: look, taskbar and extras", Button("Open")),
                            row("open_file", "\u{E8E5}", "Settings file", "Every option, including your pinned apps, is in config.json", Button("Open")),
                            row("quit", "\u{E7E8}", "Quit Not Another Dock", "The Windows taskbar comes back", Button("Quit")),
                        ],
                    },
                ],
            },
        }
    }
}

/// A setting found by the search box: where it lives, and its row.
struct Found {
    page: usize,
    card: Option<usize>,
    key: &'static str,
    icon: &'static str,
    title: String,
    /// "Page › Card".
    place: String,
}

/// The settings whose name (or, after those, description) has every word of `query`.
fn search(v: &View, query: &str) -> Vec<Found> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_lowercase()).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let has_all = |t: &str| {
        let t = t.to_lowercase();
        words.iter().all(|w| t.contains(w.as_str()))
    };
    let mut found: Vec<(u8, Found)> = Vec::new();
    for p in 0..PAGES.len() {
        let page = v.page(p);
        let mut groups: Vec<(Option<usize>, String, Vec<Section>)> = vec![(None, PAGES[p].1.to_string(), page.sections)];
        for (k, c) in page.cards.into_iter().enumerate() {
            groups.push((Some(k), format!("{} › {}", PAGES[p].1, c.title), c.sections));
        }
        for (card, place, sections) in groups {
            for r in sections.into_iter().flat_map(|s| s.rows) {
                if matches!(r.kind, Kind::Note) {
                    continue;
                }
                let exact = r.title.trim().eq_ignore_ascii_case(query.trim());
                let rank = if exact {
                    0
                } else if has_all(&r.title) {
                    2
                } else if has_all(&format!("{} {}", r.title, r.desc)) {
                    4
                } else {
                    continue;
                };
                found.push((rank + !r.enabled as u8, Found { page: p, card, key: r.key, icon: r.icon, title: r.title, place: place.clone() }));
            }
        }
    }
    // Stable: in page order within each rank (an exact name first, then names, then
    // descriptions; greyed-out settings after the ones you can change).
    found.sort_by_key(|f| f.0);
    found.into_iter().map(|f| f.1).collect()
}

impl Settings {
    // ------------------------------------------------------------------ values

    fn view(&self) -> View<'_> {
        View { cfg: &self.cfg, startup: self.startup, displays: &self.displays }
    }

    fn get_bool(&self, key: &str) -> bool {
        self.view().get_bool(key)
    }

    fn get_num(&self, key: &str) -> f32 {
        self.view().get_num(key)
    }

    fn get_text(&self, key: &str) -> String {
        if key == "search" {
            return self.query.clone();
        }
        self.view().get_text(key)
    }

    fn get_choice(&self, key: &str) -> String {
        self.view().get_choice(key)
    }

    fn set_bool(&mut self, key: &str, v: bool) {
        let c = &mut self.cfg;
        match key {
            "show_labels" => c.show_labels = v,
            "auto_hide" => c.auto_hide = v,
            "smart_hide" => c.smart_hide = v,
            "hide_in_fullscreen" => c.hide_in_fullscreen = v,
            "show_running_apps" => c.show_running_apps = v,
            "drag_to_pin" => c.drag_to_pin = v,
            "recycle_bin" => c.recycle_bin = v,
            "window_previews" => c.window_previews = v,
            "status_area" => c.status_area = v,
            "clock_seconds" => c.clock_seconds = v,
            "now_playing" => c.now_playing = v,
            "now_playing_art" => c.now_playing_art = v,
            "now_playing_controls" => c.now_playing_controls = v,
            "now_playing_bar" => c.now_playing_bar = v,
            "steady_blur" => c.steady_blur = v,
            "show_in_recordings" => c.show_in_recordings = v,
            "now_playing_paused" => c.now_playing_paused = v,
            "now_playing_app_icon" => c.now_playing_app_icon = v,
            "weather" => c.weather = v,
            "weather_fahrenheit" => c.weather_fahrenheit = v,
            "resources" => c.resources = v,
            "resources_cpu" => c.resources_cpu = v,
            "resources_memory" => c.resources_memory = v,
            "resources_gpu" => c.resources_gpu = v,
            "resources_network" => c.resources_network = v,
            "stocks" => c.stocks = v,
            "battery_hub" => c.battery_hub = v,
            "battery_hub_hidden" => c.battery_hub_hidden = v,
            "steam_downloads" => c.steam_downloads = v,
            "downloads_browsers" => c.downloads_browsers = v,
            "codex_usage" => c.codex_usage = v,
            "claude_usage" => c.claude_usage = v,
            "preview_title_bold" => c.preview_title_bold = v,
            "hide_taskbar" => c.hide_taskbar = v,
            "magic_lamp" => c.magic_lamp = v,
            "oled_care" => c.oled_care = v,
            "auto_update" => c.auto_update = v,
            "bounce_on_launch" => c.bounce_on_launch = v,
            "only_this_display_apps" => c.only_this_display_apps = v,
            "reduce_motion" => c.reduce_motion = v,
            "qs_brightness" => c.qs_brightness = v,
            "qs_brightness_all" => c.qs_brightness_all = v,
            "qs_volume" => c.qs_volume = v,
            "qs_mic" => c.qs_mic = v,
            "qs_devices" => c.qs_devices = v,
            "qs_battery" => c.qs_battery = v,
            "startup" => {
                crate::dock::set_startup(v);
                // As it is now (unchanged if the last change is still being made).
                self.startup = crate::dock::startup_enabled();
                return;
            }
            _ => return,
        }
        self.save(false);
    }

    fn set_num(&mut self, key: &str, v: f32) {
        let c = &mut self.cfg;
        match key {
            // A widget's width (dock pixels at 100%); at the left end, back to fitting what it shows.
            k if k.starts_with("width:") => {
                if v <= WIDTH_AUTO {
                    c.widget_widths.remove(&k[6..]);
                } else {
                    c.widget_widths.insert(k[6..].to_string(), v);
                }
            }
            "icon_size" => c.icon_size = v,
            "preview_title_size" => c.preview_title_size = v,
            "liquid_blur" => c.liquid_blur = v,
            "liquid_vivid" => c.liquid_vivid = v,
            "liquid_bend" => c.liquid_bend = v,
            "liquid_rim" => c.liquid_rim = v,
            "liquid_dark" => c.liquid_dark = v,
            "magnification" => c.magnification = v,
            "magnify_range" => c.magnify_range = v,
            "corner_radius" => c.corner_radius = v,
            "spacing" => c.spacing = v,
            "pill_spacing" => c.pill_spacing = v,
            "bottom_margin" => c.bottom_margin = v,
            "animation_ms" => c.animation_ms = v as u32,
            "auto_hide_delay_ms" => c.auto_hide_delay_ms = v as u32,
            "tip_delay_ms" => c.tip_delay_ms = v as u32,
            "anim_speed" => c.anim_speed = v,
            "popup_speed" => c.popup_speed = v,
            "lamp_speed" => c.lamp_speed = v,
            "preview_speed" => c.preview_speed = v,
            "padding" => c.padding = v,
            "background_opacity" => {
                // Only for a colour background (the system and liquid ones have their own).
                let (r, g, b, _) = crate::config::parse_color(&c.background_color, (0x1C, 0x1C, 0x1E, 0x66));
                if c.background_color.trim().starts_with('#') {
                    c.background_color = format!("#{r:02X}{g:02X}{b:02X}{:02X}", (v.clamp(0.0, 100.0) * 2.55).round() as u8);
                }
            }
            _ => {}
        }
    }

    fn set_text(&mut self, key: &str, v: &str) {
        if key == "search" {
            self.query = v.to_string();
            return;
        }
        let v = v.trim().to_string();
        match key {
            "weather_city" => self.cfg.weather_city = v,
            "stocks_symbols" => self.cfg.stocks_symbols = v,
            _ => return,
        }
        self.save(false);
    }

    fn set_choice(&mut self, key: &str, v: &str) {
        match key {
            "icon_shape" => self.cfg.icon_shape = v.into(),
            "icon_style" => self.cfg.select_icon_style(v),
            "icon_tint" => self.cfg.icon_tint = v.into(),
            "indicator_style" => self.cfg.indicator_style = v.into(),
            "lamp_style" => self.cfg.lamp_style = v.into(),
            "icon_background" => {
                let Some(t) = TILES.iter().find(|t| t.0 == v) else { return };
                self.cfg.icon_background = t.2.into();
            }
            "indicator_color" => {
                let Some(t) = MARK_COLORS.iter().find(|t| t.0 == v) else { return };
                self.cfg.indicator_color = t.2.into();
            }
            "background" => {
                let Some(b) = BACKGROUNDS.iter().find(|b| b.0 == v) else { return };
                self.cfg.background_color = b.2.into();
                self.cfg.background_blur = b.3;
            }
            "border" => {
                let Some(t) = OUTLINES.iter().find(|t| t.0 == v) else { return };
                self.cfg.border_color = t.2.into();
            }
            "display" => self.cfg.display = v.into(),
            "icon_theme" => self.cfg.icon_theme = v.into(),
            "startup_mode" => {
                // Not in the settings file: it's how Windows starts the dock (see `startup`).
                crate::startup::set_mode(v);
                return;
            }
            _ => return,
        }
        self.save(false);
    }

    /// Saves the settings. While a slider is dragged (`throttle`): at most every 120 ms, and
    /// without waiting for the disk; letting go saves for good. Nothing changed: no write.
    fn save(&mut self, throttle: bool) {
        if throttle && self.last_save.elapsed().as_millis() < 120 {
            if !self.save_pending {
                self.save_pending = true;
                unsafe {
                    SetTimer(self.hwnd, TIMER_SAVE, 130, None);
                }
            }
            return;
        }
        self.save_pending = false;
        if self.cfg == self.saved_cfg && (throttle || !self.unsynced) {
            return;
        }
        self.last_save = Instant::now();
        // The first quick save of a drag: remember the file as it was, for the backup.
        if throttle && !self.unsynced {
            self.committed = std::fs::read_to_string(crate::config::config_path()).ok();
        }
        let saved = if throttle {
            self.cfg.save_quick()
        } else if self.unsynced {
            self.cfg.save_after_quick(self.committed.as_deref())
        } else {
            self.cfg.save()
        };
        match saved {
            Ok(_) => {
                self.saved_cfg = self.cfg.clone();
                self.unsynced = throttle;
                if !throttle {
                    self.committed = None;
                }
            }
            Err(error) if !throttle && self.dragging.is_none() => {
                self.cfg = self.saved_cfg.clone();
                crate::config::report_save_error(self.hwnd, &error);
            }
            Err(_) => {}
        }
    }

    // ------------------------------------------------------------------ pages

    /// The search box's text as it is now (while typing in it too).
    fn query_now(&self) -> String {
        match &self.editing {
            Some(("search", t)) => t.text(),
            _ => self.query.clone(),
        }
    }

    fn sections(&self) -> Vec<Section> {
        // Searching: what's found, instead of the page.
        let query = self.query_now();
        if !query.trim().is_empty() {
            let rows: Vec<Row> = search(&self.view(), &query)
                .into_iter()
                .map(|f| row(f.key, f.icon, &f.title, &f.place, Kind::Jump { page: f.page, card: f.card }))
                .collect();
            if rows.is_empty() {
                return vec![Section { header: None, rows: vec![row("none", "\u{E721}", "Nothing found", "Try another word, like \"blur\" or \"weather\"", Kind::Note)] }];
            }
            return vec![Section { header: None, rows }];
        }
        let page = self.view().page(self.page);
        // A card's own page.
        if let Some(k) = self.sub.filter(|k| *k < page.cards.len()) {
            return page.cards.into_iter().nth(k).map(|c| c.sections).unwrap_or_default();
        }
        let mut sections = Vec::new();
        if !page.cards.is_empty() {
            let rows = page
                .cards
                .iter()
                .enumerate()
                .map(|(k, c)| row(c.switch.unwrap_or("card"), c.icon, c.title, &c.summary, Kind::Open { card: k, switch: c.switch.is_some() }))
                .collect();
            sections.push(Section { header: None, rows });
        }
        sections.extend(page.sections);
        // Every page of settings ends with a way back to how they started.
        if self.page < PAGES.len() - 1 {
            sections.push(Section {
                header: None,
                rows: vec![row("reset", "\u{E777}", "Reset this page", "Put the settings on this page back to how they started", Kind::Button("Reset"))],
            });
        }
        sections
    }

    /// Puts the settings on the open page back to how they started (asking first).
    fn reset_page(&mut self) {
        let name = PAGES[self.page].1;
        let ask = HSTRING::from(format!("Put the {name} settings back to how they started?"));
        if unsafe { MessageBoxW(self.hwnd, &ask, w!("Not Another Dock"), MB_YESNO | MB_ICONQUESTION) } != IDYES {
            return;
        }
        let d = Config::default();
        let c = &mut self.cfg;
        match self.page {
            0 => {
                c.icon_size = d.icon_size;
                c.magnification = d.magnification;
                c.magnify_range = d.magnify_range;
                c.icon_style = d.icon_style;
                c.icon_theme = d.icon_theme;
                c.icon_tint = d.icon_tint;
                c.icon_shape = d.icon_shape;
                c.icon_background = d.icon_background;
                c.indicator_style = d.indicator_style;
                c.indicator_color = d.indicator_color;
                c.background_color = d.background_color;
                c.background_blur = d.background_blur;
                c.steady_blur = d.steady_blur;
                c.show_in_recordings = d.show_in_recordings;
                c.border_color = d.border_color;
                c.corner_radius = d.corner_radius;
                c.spacing = d.spacing;
                c.pill_spacing = d.pill_spacing;
                c.padding = d.padding;
                c.bottom_margin = d.bottom_margin;
                c.show_labels = d.show_labels;
                c.liquid_blur = d.liquid_blur;
                c.liquid_vivid = d.liquid_vivid;
                c.liquid_bend = d.liquid_bend;
                c.liquid_rim = d.liquid_rim;
                c.liquid_dark = d.liquid_dark;
            }
            1 => {
                c.auto_hide = d.auto_hide;
                c.smart_hide = d.smart_hide;
                c.auto_hide_delay_ms = d.auto_hide_delay_ms;
                c.hide_in_fullscreen = d.hide_in_fullscreen;
                c.show_running_apps = d.show_running_apps;
                c.drag_to_pin = d.drag_to_pin;
                c.recycle_bin = d.recycle_bin;
                c.window_previews = d.window_previews;
                c.preview_title_size = d.preview_title_size;
                c.preview_title_bold = d.preview_title_bold;
                c.oled_care = d.oled_care;
                c.display = d.display.clone();
                c.only_this_display_apps = d.only_this_display_apps;
            }
            3 => {
                c.status_area = d.status_area;
                c.clock_seconds = d.clock_seconds;
                c.tip_delay_ms = d.tip_delay_ms;
                c.hide_taskbar = d.hide_taskbar;
            }
            2 => {
                c.magic_lamp = d.magic_lamp;
                c.lamp_style = d.lamp_style.clone();
                c.bounce_on_launch = d.bounce_on_launch;
                c.reduce_motion = d.reduce_motion;
                c.animation_ms = d.animation_ms;
                c.anim_speed = d.anim_speed;
                c.popup_speed = d.popup_speed;
                c.lamp_speed = d.lamp_speed;
                c.preview_speed = d.preview_speed;
            }
            4 => {
                c.qs_brightness = d.qs_brightness;
                c.qs_brightness_all = d.qs_brightness_all;
                c.qs_volume = d.qs_volume;
                c.qs_mic = d.qs_mic;
                c.qs_devices = d.qs_devices;
                c.qs_battery = d.qs_battery;
            }
            5 => {
                c.now_playing = d.now_playing;
                c.now_playing_art = d.now_playing_art;
                c.now_playing_controls = d.now_playing_controls;
                c.now_playing_bar = d.now_playing_bar;
                c.now_playing_paused = d.now_playing_paused;
                c.now_playing_app_icon = d.now_playing_app_icon;
                c.weather = d.weather;
                c.weather_city = d.weather_city.clone();
                c.weather_fahrenheit = d.weather_fahrenheit;
                c.resources = d.resources;
                c.resources_cpu = d.resources_cpu;
                c.resources_memory = d.resources_memory;
                c.resources_gpu = d.resources_gpu;
                c.resources_network = d.resources_network;
                c.stocks = d.stocks;
                c.stocks_symbols = d.stocks_symbols.clone();
                c.battery_hub = d.battery_hub;
                c.battery_hub_hidden = d.battery_hub_hidden;
                c.steam_downloads = d.steam_downloads;
                c.downloads_browsers = d.downloads_browsers;
                c.codex_usage = d.codex_usage;
                c.claude_usage = d.claude_usage;
                c.widget_widths = d.widget_widths.clone();
                c.widget_order = d.widget_order.clone();
                self.editing = None;
            }
            _ => return,
        }
        self.save(false);
        self.enter_page();
    }

    // ------------------------------------------------------------------ layout

    /// The search box, above the pages.
    fn search_rect(&self) -> D2D_RECT_F {
        let s = self.s;
        rect(10.0 * s, 10.0 * s, NAV_W * s - 10.0 * s, 42.0 * s)
    }

    fn nav_rect(&self, i: usize) -> D2D_RECT_F {
        let s = self.s;
        let top =  56.0 * s + i as f32 * 40.0 * s;
        rect(6.0 * s, top, NAV_W * s - 6.0 * s, top + 36.0 * s)
    }

    fn resize(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
            self.s = GetDpiForWindow(self.hwnd).max(96) as f32 / 96.0;
        }
        self.w = (rc.right - rc.left).max(1) as f32;
        self.h = (rc.bottom - rc.top).max(1) as f32;
        let _ = self.surface.Resize(SizeInt32 { Width: self.w as i32, Height: self.h as i32 });
    }

    fn ensure_fonts(&mut self) -> Result<()> {
        if self.fonts.as_ref().is_some_and(|f| f.scale == self.s) {
            return Ok(());
        }
        let s = self.s;
        let mk = |family: PCWSTR, weight: DWRITE_FONT_WEIGHT, size: f32| unsafe {
            self.dwrite.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * s, w!("en-us"))
        };
        let text = w!("Segoe UI Variable Text");
        let icons = w!("Segoe Fluent Icons");
        self.fonts = Some(Fonts {
            scale: s,
            body: mk(text, DWRITE_FONT_WEIGHT_NORMAL, 14.0)?,
            caption: mk(text, DWRITE_FONT_WEIGHT_NORMAL, 12.0)?,
            title: mk(w!("Segoe UI Variable Display"), DWRITE_FONT_WEIGHT_SEMI_BOLD, 28.0)?,
            section: mk(text, DWRITE_FONT_WEIGHT_SEMI_BOLD, 14.0)?,
            nav_icon: mk(icons, DWRITE_FONT_WEIGHT_NORMAL, 16.0)?,
            card_icon: mk(icons, DWRITE_FONT_WEIGHT_NORMAL, 20.0)?,
            chevron: mk(icons, DWRITE_FONT_WEIGHT_NORMAL, 12.0)?,
        });
        Ok(())
    }

    fn measure(&self, text: &str, f: &IDWriteTextFormat, width: f32) -> f32 {
        unsafe {
            let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            let Ok(layout) = self.dwrite.CreateTextLayout(&wide(text), f, width.max(1.0), 10_000.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            m.height
        }
    }

    fn layout(&mut self) {
        let s = self.s;
        let sections = self.sections();
        let left = NAV_W * s + 40.0 * s;
        let card_w = (self.w - left - 40.0 * s).clamp(240.0 * s, 1000.0 * s);
        let mut y = 28.0 * s + 40.0 * s + 20.0 * s;
        let mut placed = Vec::new();
        let mut headers = Vec::new();
        let Some(fonts) = self.fonts.as_ref() else { return };
        for (k, sec) in sections.into_iter().enumerate() {
            if let Some(hd) = sec.header {
                if k > 0 {
                    y += 18.0 * s;
                }
                headers.push((hd, y));
                y += 28.0 * s;
            }
            for r in sec.rows {
                let ctl_w = match r.kind {
                    Kind::Toggle => 110.0,
                    Kind::Slider { .. } => 300.0,
                    Kind::Choice(_) => 240.0,
                    Kind::Button(_) => 140.0,
                    Kind::Text(_) => 240.0,
                    Kind::Note => 0.0,
                    Kind::Open { switch, .. } => if switch { 110.0 + 28.0 } else { 28.0 },
                    Kind::Jump { .. } => 28.0,
                } * s;
                let text_w = card_w - 58.0 * s - 16.0 * s - ctl_w - if ctl_w > 0.0 { 24.0 * s } else { 0.0 };
                let title_h = self.measure(&r.title, &fonts.body, text_w);
                let desc_h = if r.desc.is_empty() { 0.0 } else { self.measure(&r.desc, &fonts.caption, text_w) };
                let text_h = title_h + if desc_h > 0.0 { desc_h + s } else { 0.0 };
                let card_h = (text_h + 28.0 * s).max(if desc_h > 0.0 { 68.0 } else { 56.0 } * s).round();
                let card = rect(left, y, left + card_w, y + card_h);
                let (cy, xr) = (y + card_h / 2.0, card.right - 16.0 * s);
                let ctl = match r.kind {
                    Kind::Toggle => rect(xr - 110.0 * s, cy - 16.0 * s, xr, cy + 16.0 * s),
                    Kind::Slider { .. } => rect(xr - 200.0 * s, cy - 16.0 * s, xr, cy + 16.0 * s),
                    Kind::Choice(_) => rect(xr - 240.0 * s, cy - 16.0 * s, xr, cy + 16.0 * s),
                    Kind::Text(_) => rect(xr - 240.0 * s, cy - 16.0 * s, xr, cy + 16.0 * s),
                    Kind::Button(_) => rect(xr - 120.0 * s, cy - 16.0 * s, xr, cy + 16.0 * s),
                    Kind::Note => rect(0.0, 0.0, 0.0, 0.0),
                    Kind::Open { switch, .. } => if switch { rect(xr - 138.0 * s, cy - 16.0 * s, xr - 28.0 * s, cy + 16.0 * s) } else { rect(xr - 28.0 * s, cy, xr - 28.0 * s, cy) },
                    Kind::Jump { .. } => rect(xr - 28.0 * s, cy, xr - 28.0 * s, cy),
                };
                placed.push(Placed { row: r, card, ctl, title_h, desc_h });
                y += card_h + 4.0 * s;
            }
        }
        self.placed = placed;
        self.crumb = self.find_breadcrumb();
        self.headers = headers;
        self.content_h = y + 36.0 * s;
        self.max_scroll = (self.content_h - self.h).max(0.0);
        self.scroll_to = self.scroll_to.clamp(0.0, self.max_scroll);
        self.scroll = self.scroll.clamp(0.0, self.max_scroll);
    }

    /// The scroll bar: its top, its length, and the track's length (None: the page fits).
    fn bar(&self) -> Option<(f32, f32, f32)> {
        if self.max_scroll <= 0.0 || self.content_h <= 0.0 {
            return None;
        }
        let s = self.s;
        let track = self.h - 8.0 * s;
        let bar = (track * self.h / self.content_h).max(24.0 * s).min(track);
        let y = 4.0 * s + (track - bar) * (self.scroll / self.max_scroll);
        Some((y, bar, track))
    }

    /// Over the scroll bar's strip, at the window's right edge.
    fn on_bar_strip(&self, x: f32) -> bool {
        self.bar().is_some() && x >= self.w - 14.0 * self.s
    }

    /// Scrolls so the bar's top is at `top`.
    fn bar_to(&mut self, top: f32) {
        let Some((_, bar, track)) = self.bar() else { return };
        let room = (track - bar).max(1.0);
        let v = ((top - 4.0 * self.s) / room * self.max_scroll).clamp(0.0, self.max_scroll);
        self.scroll = v;
        self.scroll_to = v;
    }

    /// On a card's own page: the card's name, and how wide the page's name before it is.
    fn find_breadcrumb(&self) -> Option<(&'static str, f32)> {
        if !self.query_now().trim().is_empty() {
            return None;
        }
        let k = self.sub?;
        let title = self.view().page(self.page).cards.get(k)?.title;
        let f = self.fonts.as_ref()?;
        Some((title, self.text_width(PAGES[self.page].1, &f.title)))
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let s = self.s;
        if x < NAV_W * s {
            if inside(&self.search_rect(), x, y) {
                return Some(Hit::Search);
            }
            return (0..PAGES.len()).find(|&i| inside(&self.nav_rect(i), x, y)).map(Hit::Nav);
        }
        if let Some((_, parent_w)) = self.crumb {
            let left = NAV_W * s + 40.0 * s;
            let back = shifted(&rect(left, 28.0 * s, left + 48.0 * s + parent_w, 68.0 * s), -self.scroll + self.entrance(0).0);
            if inside(&back, x, y) && self.entrance_x(0).abs() < 1.0 {
                return Some(Hit::Back);
            }
        }
        self.placed.iter().enumerate().find_map(|(i, p)| {
            let (entrance_y, opacity) = self.entrance(i + 1);
            if opacity <= 0.0 || !p.row.enabled || matches!(p.row.kind, Kind::Note) || self.entrance_x(i + 1).abs() >= 1.0 {
                return None;
            }
            if matches!(p.row.kind, Kind::Jump { .. }) {
                return inside(&shifted(&p.card, -self.scroll + entrance_y), x, y).then_some(Hit::Open(i));
            }
            // A card: its switch switches, anywhere else on it opens its page.
            if let Kind::Open { switch, .. } = p.row.kind {
                if switch && inside(&shifted(&p.ctl, -self.scroll + entrance_y), x, y) {
                    return Some(Hit::Row(i));
                }
                return inside(&shifted(&p.card, -self.scroll + entrance_y), x, y).then_some(Hit::Open(i));
            }
            let mut r = shifted(&p.ctl, -self.scroll + entrance_y);
            if matches!(p.row.kind, Kind::Slider { .. }) {
                r.left -= 8.0 * s;
                r.right += 8.0 * s;
            }
            inside(&r, x, y).then_some(Hit::Row(i))
        })
    }

    // ------------------------------------------------------------------ input

    fn on_move(&mut self, x: f32, y: f32) {
        if !self.tracking {
            self.tracking = true;
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        if let Some(i) = self.dragging {
            self.slide_to(i, x);
            self.save(true);
            self.draw();
            return;
        }
        if let Some(grab) = self.bar_drag {
            self.bar_to(y - grab);
            self.draw();
            return;
        }
        let over_bar = self.on_bar_strip(x);
        if over_bar != self.bar_hover {
            self.bar_hover = over_bar;
            self.draw();
        }
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            self.start_anim();
            self.repaint();
        }
    }

    fn on_leave(&mut self) {
        self.tracking = false;
        if self.bar_drag.is_none() && self.bar_hover {
            self.bar_hover = false;
            self.repaint();
        }
        if self.dragging.is_none() && self.hover.is_some() {
            self.hover = None;
            self.start_anim();
            self.repaint();
        }
    }

    /// Shows page `page`, or its card `sub`'s own page, coming in from `slide` (see
    /// [`Settings::slide`]). Back from a card's page, the page is scrolled where it was.
    fn go(&mut self, page: usize, sub: Option<usize>, slide: f32) {
        self.commit_text();
        // A slider or the scroll bar held: let go of it first (its row is about to go).
        if self.dragging.take().is_some() || self.bar_drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.save(false);
        }
        // From search results there's no page scroll to come back to.
        let searched = !self.query.is_empty();
        self.query.clear();
        let same = page == self.page;
        let y = if same && sub.is_none() && self.sub.is_some() { self.parent_scroll } else { 0.0 };
        self.parent_scroll = if same && sub.is_some() && self.sub.is_none() && !searched { self.scroll_to } else if searched { 0.0 } else if sub.is_some() { self.parent_scroll } else { 0.0 };
        self.page = page;
        self.sub = sub;
        self.slide = slide;
        self.scroll = y;
        self.scroll_to = y;
        self.hover = None;
        self.pressed = None;
        self.glows.retain(|g| matches!(g.0, Hit::Nav(_)));
        self.enter_page();
        self.start_anim();
    }

    /// A search result was clicked: show setting `key` where it lives, lit up for a moment.
    fn jump(&mut self, page: usize, card: Option<usize>, key: &'static str) {
        self.go(page, card, 0.0);
        self.draw();
        if let Some(p) = self.placed.iter().find(|p| p.row.key == key) {
            // Only as far as it takes to show it (the title and back arrow stay in view if they can).
            let y = (p.card.bottom + 24.0 * self.s - self.h).clamp(0.0, self.max_scroll);
            self.scroll = y;
            self.scroll_to = y;
        }
        self.flash = Some((key, Instant::now()));
        self.start_anim();
    }

    /// Empties the search box (the page shows again). False if it was empty.
    fn clear_search(&mut self) -> bool {
        if self.query.is_empty() {
            return false;
        }
        self.pressed = None;
        self.query.clear();
        self.scroll = 0.0;
        self.scroll_to = 0.0;
        self.hover = None;
        self.draw();
        true
    }

    /// Back from a card's own page to the page it's on.
    fn back(&mut self) -> bool {
        if self.sub.is_none() {
            return false;
        }
        self.go(self.page, None, -1.0);
        self.draw();
        true
    }

    /// The page on show comes in: its title and cards slide up and fade in, one after another.
    fn enter_page(&mut self) {
        if self.cfg.animation_ms > 0 {
            self.entered = Some(Instant::now());
            self.start_anim();
        }
    }

    /// How far card `i` (0 = the page title) has come in: (how far below its place it still
    /// is, in pixels; how opaque it is).
    fn entrance(&self, i: usize) -> (f32, f32) {
        let e = self.entered_by(i);
        // Sideways pages come in level.
        let rise = if self.slide == 0.0 { (1.0 - e) * 28.0 * self.s } else { 0.0 };
        (rise, e)
    }

    /// How far card `i` still is to the side of its place, sliding in (pixels).
    fn entrance_x(&self, i: usize) -> f32 {
        (1.0 - self.entered_by(i)) * 48.0 * self.s * self.slide
    }

    /// How far card `i` has come in, eased (0..1).
    fn entered_by(&self, i: usize) -> f32 {
        let Some(t0) = self.entered else { return 1.0 };
        let ms = t0.elapsed().as_secs_f32() * 1000.0 - (i.min(12) as f32) * ENTER_STAGGER_MS;
        let p = (ms / ENTER_MS).clamp(0.0, 1.0);
        1.0 - (1.0 - p).powi(3)
    }

    /// How lit the hover highlight of `hit` is (0..1), fading in and out.
    fn glow(&self, hit: Hit) -> f32 {
        self.glows.iter().find(|g| g.0 == hit).map_or(if self.hover == Some(hit) { 1.0 } else { 0.0 }, |g| g.1)
    }

    /// How wide `t` is on one line.
    fn text_width(&self, t: &str, f: &IDWriteTextFormat) -> f32 {
        unsafe {
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let Ok(layout) = self.dwrite.CreateTextLayout(&wide(t), f, 10_000.0, 100.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            m.widthIncludingTrailingWhitespace
        }
    }

    /// Text box `i`: where its text starts (window pixels, as drawn now) and how far it's
    /// scrolled left (so the caret stays in view).
    fn text_view(&self, i: usize) -> (f32, f32) {
        let s = self.s;
        let p = &self.placed[i];
        let (entrance_y, _) = self.entrance(i + 1);
        let ctl = shifted(&p.ctl, -self.scroll + entrance_y);
        let (left, room) = (ctl.left + 10.0 * s, ctl.right - ctl.left - 22.0 * s);
        let shift = match (&self.editing, self.fonts.as_ref()) {
            (Some((key, t)), Some(f)) if *key == p.row.key => (self.text_width(&t.before(t.caret()), &f.body) - room).max(0.0),
            _ => 0.0,
        };
        (left, shift)
    }

    /// Typing finished (Enter, a click elsewhere, the window losing focus): keep what's typed.
    fn commit_text(&mut self) {
        if let Some((key, t)) = self.editing.take() {
            self.set_text(key, &t.text());
            self.draw();
        }
    }

    /// A click in text box `i` at `x`: start typing there, the caret where it was clicked.
    fn click_text(&mut self, i: usize, x: f32) {
        let key = self.placed[i].row.key;
        if self.editing.as_ref().map(|e| e.0) != Some(key) {
            self.commit_text();
            self.editing = Some((key, crate::textedit::TextEdit::new(&self.get_text(key))));
            unsafe {
                let _ = SetFocus(self.hwnd);
            }
        }
        let (left, shift) = self.text_view(i);
        let Some(f) = self.fonts.as_ref() else { return };
        let Some((_, t)) = self.editing.as_ref() else { return };
        let n = t.text().chars().count();
        // The text gets wider with each character: find the place by halving (a long text
        // would otherwise be measured once per character).
        let x_of = |a: usize| left - shift + self.text_width(&t.before(a), &f.body);
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if x_of(mid) < x {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        // `lo` is the first place at or past the click: it, or the one before, is nearer.
        let at = Some(if lo > 0 && (x - x_of(lo - 1)).abs() <= (x_of(lo) - x).abs() { lo - 1 } else { lo });
        let extend = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        if let (Some(at), Some((_, t))) = (at, self.editing.as_mut()) {
            t.place(at, extend);
        }
    }

    /// A click in the search box: type there, the caret at the end.
    fn click_search(&mut self, x: f32) {
        if !matches!(self.editing, Some(("search", _))) {
            self.commit_text();
            let mut t = crate::textedit::TextEdit::new(&self.query);
            t.end(false);
            self.editing = Some(("search", t));
            unsafe {
                let _ = SetFocus(self.hwnd);
            }
        }
        // Already typing there: the caret goes where it was clicked (as the box draws it).
        let s = self.s;
        let r = self.search_rect();
        let Some(f) = self.fonts.as_ref() else { return };
        let Some(("search", t)) = self.editing.as_ref() else { return };
        let room = r.right - r.left - 48.0 * s;
        let shift = (self.text_width(&t.before(t.caret()), &f.body) - room).max(0.0);
        let x_of = |a: usize| r.left + 10.0 * s - shift + self.text_width(&t.before(a), &f.body);
        // The first place at or past the click, by halving (each place is measured once).
        let (mut lo, mut hi) = (0usize, t.text().chars().count());
        while lo < hi {
            let mid = (lo + hi) / 2;
            if x_of(mid) < x {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let at = if lo > 0 && (x - x_of(lo - 1)).abs() <= (x_of(lo) - x).abs() { lo - 1 } else { lo };
        let extend = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        if let Some((_, t)) = self.editing.as_mut() {
            t.place(at, extend);
        }
    }

    /// A typed character (WM_CHAR) while a text box has the caret. False if none has it.
    fn on_char(&mut self, c: u32) -> bool {
        let hwnd = self.hwnd;
        let Some((key, t)) = self.editing.as_mut() else { return false };
        let searching = *key == "search";
        match c {
            0x08 => t.backspace(),
            0x0D if searching => {
                // Enter in the search box: go to the best match (nothing found: keep typing).
                let q = t.text();
                if let Some(f) = search(&self.view(), &q).into_iter().next() {
                    self.commit_text();
                    self.jump(f.page, f.card, f.key);
                }
                self.draw();
                return true;
            }
            0x0D => {
                self.commit_text();
                return true;
            }
            0x1B => {
                // Esc: leave it as it was (the search box: empty it).
                self.editing = None;
                if searching {
                    self.query.clear();
                    self.scroll = 0.0;
                    self.scroll_to = 0.0;
                }
            }
            0x01 => t.select_all(),
            0x03 => {
                let s = t.selected();
                if !s.is_empty() {
                    crate::textedit::set_clipboard(hwnd, &s);
                }
            }
            0x18 => {
                // Taken out only once it's safely on the clipboard.
                let s = t.selected();
                if !s.is_empty() && crate::textedit::set_clipboard(hwnd, &s) {
                    t.cut();
                }
            }
            0x16 => {
                if let Some(s) = crate::textedit::clipboard_text() {
                    t.insert(&s);
                }
            }
            c if c >= 0x20 => {
                if let Some(ch) = char::from_u32(c) {
                    t.insert(&ch.to_string());
                }
            }
            _ => return true,
        }
        // What's found changes as you type: start from the top.
        if searching {
            self.scroll = 0.0;
            self.scroll_to = 0.0;
            self.hover = None;
        }
        self.draw();
        true
    }

    /// A key (WM_KEYDOWN) while a text box has the caret: arrows, Home, End, Delete.
    fn on_key(&mut self, vk: u16) -> bool {
        let extend = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let Some((key, t)) = self.editing.as_mut() else { return false };
        let searching = *key == "search";
        match VIRTUAL_KEY(vk) {
            VK_LEFT => t.left(extend),
            VK_RIGHT => t.right(extend),
            VK_HOME => t.home(extend),
            VK_END => t.end(extend),
            VK_DELETE => {
                t.delete();
                // What's found changes: start from the top.
                if searching {
                    self.scroll = 0.0;
                    self.scroll_to = 0.0;
                    self.hover = None;
                }
            }
            _ => return false,
        }
        self.draw();
        true
    }

    fn on_down(&mut self, x: f32, y: f32) {
        // The scroll bar: grab it where it was pressed, or (on the track) jump there.
        if self.on_bar_strip(x) {
            if let Some((top, bar, _)) = self.bar() {
                let grab = if y >= top && y <= top + bar { y - top } else { bar / 2.0 };
                self.bar_drag = Some(grab);
                self.bar_to(y - grab);
                self.commit_text();
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.draw();
                return;
            }
        }
        self.pressed = self.hit(x, y);
        match self.pressed {
            Some(Hit::Row(i)) if matches!(self.placed[i].row.kind, Kind::Text(_)) => self.click_text(i, x),
            Some(Hit::Search) => self.click_search(x),
            _ => self.commit_text(),
        }
        if let Some(Hit::Row(i)) = self.pressed {
            if matches!(self.placed[i].row.kind, Kind::Slider { .. }) {
                self.dragging = Some(i);
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.slide_to(i, x);
            }
        }
        self.draw();
    }

    fn on_up(&mut self, x: f32, y: f32) -> Option<Action> {
        if self.bar_drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.bar_hover = self.on_bar_strip(x);
            self.draw();
            return None;
        }
        let pressed = self.pressed.take();
        if self.dragging.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.save(false);
            self.hover = self.hit(x, y);
            self.draw();
            return None;
        }
        let mut action = None;
        if pressed.is_some() && pressed == self.hit(x, y) {
            match pressed {
                Some(Hit::Nav(i)) if i != self.page || self.sub.is_some() || !self.query.is_empty() => {
                    self.go(i, None, 0.0);
                    self.hover = Some(Hit::Nav(i));
                }
                Some(Hit::Open(i)) => match self.placed[i].row.kind {
                    Kind::Open { card, .. } => self.go(self.page, Some(card), 1.0),
                    Kind::Jump { page, card } => self.jump(page, card, self.placed[i].row.key),
                    _ => {}
                },
                Some(Hit::Search) => {}
                Some(Hit::Back) => {
                    self.back();
                }
                Some(Hit::Row(i)) => {
                    let (key, kind, ctl) = (self.placed[i].row.key, self.placed[i].row.kind.clone(), self.placed[i].ctl);
                    match kind {
                        Kind::Toggle | Kind::Open { switch: true, .. } => {
                            let was = self.get_bool(key);
                            if !self.knobs.iter().any(|k| k.0 == key) {
                                self.knobs.push((key, was as u8 as f32));
                            }
                            self.set_bool(key, !was);
                            self.start_anim();
                        }
                        Kind::Choice(options) => {
                            let (entrance_y, _) = self.entrance(i + 1);
                            let r = shifted(&ctl, -self.scroll + entrance_y);
                            let mut bottom_right = POINT { x: r.right as i32, y: r.bottom as i32 };
                            let mut top_left = POINT { x: r.left as i32, y: r.top as i32 };
                            unsafe {
                                let _ = ClientToScreen(self.hwnd, &mut bottom_right);
                                let _ = ClientToScreen(self.hwnd, &mut top_left);
                            }
                            // A click on the box while its menu shows closes the menu (the
                            // press already did): don't open it again.
                            let screen_box = RECT { left: top_left.x, top: top_left.y, right: bottom_right.x, bottom: bottom_right.y };
                            if !crate::menu::just_closed_by_press_in(screen_box) {
                                let min_w = (r.right - r.left) / self.s;
                                action = Some(Action::Choose { key, options, current: self.get_choice(key), anchor: screen_box, min_w });
                            }
                        }
                        Kind::Button(_) => action = Some(Action::Button(key)),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        self.draw();
        action
    }

    fn slide_to(&mut self, i: usize, x: f32) {
        let p = &self.placed[i];
        let Kind::Slider { min, max, step, .. } = p.row.kind else { return };
        let (x0, x1) = (p.ctl.left + 10.0 * self.s, p.ctl.right - 10.0 * self.s);
        let frac = ((x - x0) / (x1 - x0)).clamp(0.0, 1.0);
        let v = ((min + frac * (max - min)) / step).round() * step;
        let key = p.row.key;
        self.set_num(key, v.clamp(min, max));
    }

    fn on_wheel(&mut self, delta: i16) {
        self.scroll_to = (self.scroll_to - delta as f32 / 120.0 * 96.0 * self.s).clamp(0.0, self.max_scroll);
        self.start_anim();
    }

    fn start_anim(&self) {
        self.frames.start(self.hwnd, WM_APP_FRAME);
    }

    /// One animation frame: knobs slide, the selection pill glides, scrolling eases.
    fn tick(&mut self) {
        // Eases by time, not frames, so it feels the same at any refresh rate: each 1/64 s
        // closes 28% of the gap.
        let now = Instant::now();
        let dt = self.anim_last.map_or(1000.0 / 240.0, |t| now.duration_since(t).as_secs_f32() * 1000.0).min(50.0);
        self.anim_last = Some(now);
        let k = 1.0 - (1.0f32 - 0.28).powf(dt / 15.625);
        let mut busy = false;
        let mut ease = |v: &mut f32, target: f32, snap: f32| {
            let d = target - *v;
            if d.abs() < snap {
                *v = target;
            } else {
                *v += d * k;
                busy = true;
            }
        };
        let targets: Vec<f32> = self.knobs.iter().map(|k| self.get_bool(k.0) as u8 as f32).collect();
        for (k, t) in self.knobs.iter_mut().zip(targets) {
            ease(&mut k.1, t, 0.01);
        }
        let pill = self.nav_rect(self.page).top + 10.0 * self.s;
        ease(&mut self.indicator, pill, 0.5);
        ease(&mut self.scroll, self.scroll_to, 0.5);
        self.knobs.retain(|k| k.1 != 0.0 && k.1 != 1.0);
        // Hover highlights fade in and out (a little quicker than the rest).
        if let Some(h) = self.hover {
            if !self.glows.iter().any(|g| g.0 == h) {
                self.glows.push((h, 0.0));
            }
        }
        let quick = 1.0 - (1.0f32 - 0.40).powf(dt / 15.625);
        for g in self.glows.iter_mut() {
            let target = if self.hover == Some(g.0) { 1.0 } else { 0.0 };
            let d = target - g.1;
            if d.abs() < 0.01 {
                g.1 = target;
            } else {
                g.1 += d * quick;
                busy = true;
            }
        }
        let hover = self.hover;
        self.glows.retain(|g| g.1 > 0.0 || Some(g.0) == hover);
        // A setting found by search, lit up.
        if let Some((_, t0)) = self.flash {
            if t0.elapsed().as_secs_f32() * 1000.0 >= FLASH_MS {
                self.flash = None;
            } else {
                busy = true;
            }
        }
        // The page coming in.
        if let Some(t0) = self.entered {
            let total = ENTER_MS + 12.0 * ENTER_STAGGER_MS;
            if t0.elapsed().as_secs_f32() * 1000.0 >= total {
                self.entered = None;
            } else {
                busy = true;
            }
        }
        self.repaint();
        if !busy {
            self.frames.stop();
            self.anim_last = None;
        }
    }

    fn knob(&self, key: &str) -> f32 {
        self.knobs.iter().find(|k| k.0 == key).map_or(self.get_bool(key) as u8 as f32, |k| k.1)
    }

    // ------------------------------------------------------------------ drawing

    fn draw(&mut self) {
        if self.ensure_fonts().is_err() {
            return;
        }
        self.layout();
        let _ = self.paint();
    }

    /// Only the hover, a knob or the scroll position moved: paint again without measuring
    /// every row's text again.
    fn repaint(&mut self) {
        if self.placed.is_empty() {
            self.draw();
        } else {
            let _ = self.paint();
        }
    }

    fn paint(&self) -> Result<()> {
        let s = self.s;
        let pal = palette(self.dark, self.accent);
        let Some(f) = self.fonts.as_ref() else { return Ok(()) };
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
            ctx.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
            let result = (|| -> Result<()> {
                let brush = |c: D2D1_COLOR_F, a: f32| ctx.CreateSolidColorBrush(&D2D1_COLOR_F { a: c.a * a, ..c }, None);
                let fill_rr = |r: D2D_RECT_F, rad: f32, c: D2D1_COLOR_F, a: f32| -> Result<()> {
                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: rad, radiusY: rad }, &brush(c, a)?);
                    Ok(())
                };
                let stroke_rr = |r: D2D_RECT_F, rad: f32, c: D2D1_COLOR_F, a: f32| -> Result<()> {
                    let h = 0.5 * s.max(1.0).round();
                    let r = rect(r.left + h, r.top + h, r.right - h, r.bottom - h);
                    ctx.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: rad, radiusY: rad }, &brush(c, a)?, s.max(1.0).round(), None);
                    Ok(())
                };
                let circle = |x: f32, y: f32, r: f32, c: D2D1_COLOR_F, a: f32| -> Result<()> {
                    ctx.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x, y }, radiusX: r, radiusY: r }, &brush(c, a)?);
                    Ok(())
                };
                let text = |t: &str, fmt: &IDWriteTextFormat, r: D2D_RECT_F, c: D2D1_COLOR_F, a: f32, align: DWRITE_TEXT_ALIGNMENT, centre_v: bool| -> Result<()> {
                    fmt.SetTextAlignment(align)?;
                    fmt.SetParagraphAlignment(if centre_v { DWRITE_PARAGRAPH_ALIGNMENT_CENTER } else { DWRITE_PARAGRAPH_ALIGNMENT_NEAR })?;
                    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
                    ctx.DrawText(&wide(t), fmt, &r, &brush(c, a)?, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    Ok(())
                };
                let lead = DWRITE_TEXT_ALIGNMENT_LEADING;
                let centre = DWRITE_TEXT_ALIGNMENT_CENTER;
                let trail = DWRITE_TEXT_ALIGNMENT_TRAILING;

                // The search box, like Windows Settings' "Find a setting".
                {
                    let r = self.search_rect();
                    let typing = match &self.editing {
                        Some(("search", t)) => Some(t),
                        _ => None,
                    };
                    fill_rr(r, 4.0 * s, pal.ctl, 1.0)?;
                    if typing.is_none() {
                        fill_rr(r, 4.0 * s, pal.subtle, self.glow(Hit::Search) * 0.6)?;
                    }
                    stroke_rr(r, 4.0 * s, pal.ctl_stroke, 1.0)?;
                    if typing.is_some() {
                        fill_rr(rect(r.left + 1.0 * s, r.bottom - 2.0 * s, r.right - 1.0 * s, r.bottom), 1.0 * s, pal.accent, 1.0)?;
                    }
                    text("\u{E721}", &f.chevron, rect(r.right - 34.0 * s, r.top, r.right - 8.0 * s, r.bottom), pal.text2, 1.0, centre, true)?;
                    let inner = rect(r.left + 8.0 * s, r.top + 2.0 * s, r.right - 36.0 * s, r.bottom - 2.0 * s);
                    let fmt = &f.body;
                    let room = inner.right - inner.left - 4.0 * s;
                    let shift = typing.map_or(0.0, |t| (self.text_width(&t.before(t.caret()), fmt) - room).max(0.0));
                    let x0 = r.left + 10.0 * s - shift;
                    let cy = (r.top + r.bottom) / 2.0;
                    ctx.PushAxisAlignedClip(&inner, D2D1_ANTIALIAS_MODE_ALIASED);
                    if let Some(t) = typing {
                        let (sa, sb) = t.selection();
                        if sa != sb {
                            let (xa, xb) = (x0 + self.text_width(&t.before(sa), fmt), x0 + self.text_width(&t.before(sb), fmt));
                            fill_rr(rect(xa, cy - 10.0 * s, xb, cy + 10.0 * s), 2.0 * s, pal.accent, 0.45)?;
                        }
                    }
                    let value = self.query_now();
                    let (shown, colour) = if value.is_empty() && typing.is_none() { ("Find a setting".to_string(), pal.text2) } else { (value, pal.text) };
                    fmt.SetTextAlignment(lead)?;
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    ctx.DrawText(&wide(&shown), fmt, &rect(x0, r.top, x0 + 10_000.0, r.bottom), &brush(colour, 1.0)?, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    if let Some(t) = typing {
                        let cx = (x0 + self.text_width(&t.before(t.caret()), fmt)).round();
                        fill_rr(rect(cx, cy - 9.0 * s, cx + (1.5 * s).max(1.0), cy + 9.0 * s), 0.0, pal.text, 1.0)?;
                    }
                    ctx.PopAxisAlignedClip();
                }
                // Navigation pane, straight on the Mica.
                for (i, (icon, name, colour)) in PAGES.iter().enumerate() {
                    let r = self.nav_rect(i);
                    // The hover highlight fades in and out; the page on show keeps it.
                    let lit = if i == self.page { 1.0 } else { self.glow(Hit::Nav(i)) };
                    if lit > 0.0 {
                        let c = if self.pressed == Some(Hit::Nav(i)) { pal.subtle_press } else { pal.subtle };
                        fill_rr(r, 4.0 * s, c, lit)?;
                    }
                    // Pressed: the icon nudges in, like WinUI's.
                    let nudge = if self.pressed == Some(Hit::Nav(i)) { 2.0 * s } else { 0.0 };
                    // The icon, white on a small square in the page's own colour (like Windows 11's).
                    let (cx, cy) = (r.left + 24.0 * s + nudge, (r.top + r.bottom) / 2.0);
                    let tile = rect(cx - 13.0 * s, cy - 13.0 * s, cx + 13.0 * s, cy + 13.0 * s);
                    fill_rr(tile, 6.0 * s, rgba(colour.0, colour.1, colour.2, 1.0), 1.0)?;
                    text(icon, &f.nav_icon, tile, rgba(1.0, 1.0, 1.0, 1.0), 1.0, centre, true)?;
                    text(name, &f.body, rect(r.left + 48.0 * s, r.top, r.right, r.bottom), pal.text, 1.0, lead, true)?;
                }
                // The selection pill stretches while it glides to another page, and settles back.
                let pill_x = self.nav_rect(0).left;
                let gap = ((self.nav_rect(self.page).top + 10.0 * s) - self.indicator).abs();
                let pill_h = 16.0 * s + gap.min(40.0 * s) * 0.6;
                let pill_mid = self.indicator + 8.0 * s;
                fill_rr(rect(pill_x, pill_mid - pill_h / 2.0, pill_x + 3.0 * s, pill_mid + pill_h / 2.0), 1.5 * s, pal.accent, 1.0)?;

                // The content layer, with WinUI's rounded top-left corner.
                let nav_w = NAV_W * s;
                let layer = rect(nav_w, 0.0, self.w + 16.0 * s, self.h + 16.0 * s);
                fill_rr(layer, 8.0 * s, pal.layer, 1.0)?;
                stroke_rr(layer, 8.0 * s, pal.layer_stroke, 1.0)?;
                ctx.PushAxisAlignedClip(&rect(nav_w + 1.0, 1.0, self.w, self.h), D2D1_ANTIALIAS_MODE_ALIASED);
                let dy = -self.scroll;
                let left = nav_w + 40.0 * s;
                let (ty0, ta) = self.entrance(0);
                // Sliding in sideways (a card's page opening, or back from one).
                let slide_to = |i: usize| ctx.SetTransform(&Matrix3x2::translation(off.x as f32 + self.entrance_x(i), off.y as f32));
                slide_to(0);
                let (t0, t1) = (28.0 * s + dy + ty0, 68.0 * s + dy + ty0);
                match self.crumb {
                    // On a card's own page: a back arrow, then "Page › Card".
                    Some((child, parent_w)) => {
                        let lit = self.glow(Hit::Back);
                        let arrow = rect(left, t0 + 2.0 * s, left + 36.0 * s, t1 - 2.0 * s);
                        if lit > 0.0 {
                            let c = if self.pressed == Some(Hit::Back) { pal.subtle_press } else { pal.subtle };
                            fill_rr(arrow, 4.0 * s, c, lit * ta)?;
                        }
                        text("\u{E72B}", &f.nav_icon, arrow, pal.text, ta, centre, true)?;
                        let x = left + 48.0 * s;
                        text(PAGES[self.page].1, &f.title, rect(x, t0, x + parent_w + 4.0 * s, t1), if lit > 0.5 { pal.text } else { pal.text2 }, ta, lead, true)?;
                        let x = x + parent_w;
                        text("\u{E76C}", &f.nav_icon, rect(x + 6.0 * s, t0 + 4.0 * s, x + 34.0 * s, t1), pal.text2, ta, centre, true)?;
                        text(child, &f.title, rect(x + 40.0 * s, t0, self.w, t1), pal.text, ta, lead, true)?;
                    }
                    None => {
                        let title = if self.query_now().trim().is_empty() { PAGES[self.page].1 } else { "Search results" };
                        text(title, &f.title, rect(left, t0, self.w, t1), pal.text, ta, lead, true)?
                    }
                }
                for (hd, y) in &self.headers {
                    // A section header comes in with the card under it.
                    let below = self.placed.iter().position(|p| p.card.top > *y).unwrap_or(self.placed.len());
                    slide_to(below + 1);
                    let (hy, ha) = self.entrance(below + 1);
                    text(hd, &f.section, rect(left, y + dy + hy, self.w, y + 20.0 * s + dy + hy), pal.text, ha, lead, false)?;
                }
                for (i, p) in self.placed.iter().enumerate() {
                    let (ey, ea) = self.entrance(i + 1);
                    slide_to(i + 1);
                    let card = shifted(&p.card, dy + ey);
                    if card.bottom < 0.0 || card.top > self.h {
                        continue;
                    }
                    let a = if p.row.enabled { 1.0 } else { 0.4 } * ea;
                    fill_rr(card, 4.0 * s, pal.card, ea)?;
                    // Cards you can use light up softly under the mouse.
                    let g = if p.row.enabled && !matches!(p.row.kind, Kind::Note) { self.glow(Hit::Row(i)).max(self.glow(Hit::Open(i))) } else { 0.0 };
                    if self.pressed == Some(Hit::Open(i)) {
                        fill_rr(card, 4.0 * s, pal.subtle_press, ea)?;
                    } else if g > 0.0 {
                        fill_rr(card, 4.0 * s, pal.subtle, g * 0.7 * ea)?;
                    }
                    stroke_rr(card, 4.0 * s, pal.card_stroke, ea)?;
                    // Just found by search: lit up in the accent colour, then fading.
                    if let Some(lit) = self.flash.filter(|f| f.0 == p.row.key).map(|f| 1.0 - ((f.1.elapsed().as_secs_f32() * 1000.0 - FLASH_MS / 2.0) / (FLASH_MS / 2.0)).clamp(0.0, 1.0)) {
                        fill_rr(card, 4.0 * s, pal.accent, 0.14 * lit * ea)?;
                        stroke_rr(card, 4.0 * s, pal.accent, lit * ea)?;
                    }
                    text(p.row.icon, &f.card_icon, rect(card.left + 14.0 * s, card.top, card.left + 44.0 * s, card.bottom), pal.text, a, centre, true)?;
                    let ctl = shifted(&p.ctl, dy + ey);
                    let text_right = if matches!(p.row.kind, Kind::Note) { card.right - 16.0 * s } else { ctl.left - 24.0 * s };
                    let text_right = match p.row.kind {
                        Kind::Slider { .. } => text_right - 90.0 * s,
                        _ => text_right,
                    };
                    let text_h = p.title_h + if p.desc_h > 0.0 { p.desc_h + s } else { 0.0 };
                    let ty = card.top + ((card.bottom - card.top) - text_h) / 2.0;
                    text(&p.row.title, &f.body, rect(card.left + 58.0 * s, ty, text_right, ty + p.title_h + 2.0), pal.text, a, lead, false)?;
                    if p.desc_h > 0.0 {
                        let dy2 = ty + p.title_h + s;
                        text(&p.row.desc, &f.caption, rect(card.left + 58.0 * s, dy2, text_right, dy2 + p.desc_h + 2.0), pal.text2, a, lead, false)?;
                    }
                    let pressed = self.pressed == Some(Hit::Row(i));
                    let cy = (ctl.top + ctl.bottom) / 2.0;
                    // A card that opens its own page: an arrow at its right end.
                    if matches!(p.row.kind, Kind::Open { .. } | Kind::Jump { .. }) {
                        text("\u{E76C}", &f.chevron, rect(card.right - 40.0 * s, card.top, card.right - 16.0 * s, card.bottom), pal.text2, a, centre, true)?;
                    }
                    match &p.row.kind {
                        Kind::Toggle | Kind::Open { switch: true, .. } => {
                            let on = self.get_bool(p.row.key);
                            let t = self.knob(p.row.key);
                            let sw = rect(ctl.right - 40.0 * s, cy - 10.0 * s, ctl.right, cy + 10.0 * s);
                            text(if on { "On" } else { "Off" }, &f.body, rect(ctl.left, ctl.top, sw.left - 12.0 * s, ctl.bottom), pal.text, a, trail, true)?;
                            // The track's colour blends from off to on as the knob slides over.
                            if t < 1.0 {
                                fill_rr(sw, 10.0 * s, pal.subtle, g * a * (1.0 - t))?;
                                stroke_rr(sw, 10.0 * s, pal.strong, a * (1.0 - t))?;
                            }
                            if t > 0.0 {
                                fill_rr(sw, 10.0 * s, pal.accent, a * t)?;
                            }
                            // The knob swells a little under the mouse, and stretches while pressed.
                            let r = (6.0 + g) * s + if pressed { 0.5 * s } else { 0.0 };
                            let kx = sw.left + 10.0 * s + t * 20.0 * s;
                            let knob = if t > 0.5 { pal.knob_on } else { pal.knob_off };
                            if pressed {
                                let stretch = 3.0 * s;
                                fill_rr(rect(kx - r - stretch * (1.0 - t), cy - r, kx + r + stretch * t, cy + r), r, knob, a)?;
                            } else {
                                circle(kx, cy, r, knob, a)?;
                            }
                        }
                        Kind::Slider { min, max, unit, decimals, .. } => {
                            let v = self.get_num(p.row.key);
                            let label = if p.row.key.starts_with("width:") && v <= WIDTH_AUTO { "Auto".to_string() } else { format!("{v:.prec$}{unit}", prec = *decimals) };
                            text(&label, &f.body, rect(ctl.left - 100.0 * s, ctl.top, ctl.left - 12.0 * s, ctl.bottom), pal.text2, a, trail, true)?;
                            let (x0, x1) = (ctl.left + 10.0 * s, ctl.right - 10.0 * s);
                            let frac = ((v - min) / (max - min)).clamp(0.0, 1.0);
                            let tx = x0 + frac * (x1 - x0);
                            fill_rr(rect(x0, cy - 2.0 * s, x1, cy + 2.0 * s), 2.0 * s, pal.strong, a)?;
                            fill_rr(rect(x0, cy - 2.0 * s, tx, cy + 2.0 * s), 2.0 * s, pal.accent, a)?;
                            circle(tx, cy, 10.0 * s, pal.thumb_stroke, a)?;
                            circle(tx, cy, 9.0 * s, pal.thumb, a)?;
                            let dragging = self.dragging == Some(i);
                            let inner = if dragging || pressed { 5.0 } else { 6.0 + g } * s;
                            circle(tx, cy, inner, pal.accent, a)?;
                        }
                        Kind::Choice(options) => {
                            if pressed {
                                fill_rr(ctl, 4.0 * s, pal.ctl_press, a)?;
                            } else {
                                fill_rr(ctl, 4.0 * s, pal.ctl, a)?;
                                fill_rr(ctl, 4.0 * s, pal.subtle, g * 0.6 * a)?;
                            }
                            stroke_rr(ctl, 4.0 * s, pal.ctl_stroke, a)?;
                            let cur = self.get_choice(p.row.key);
                            let label = options.iter().find(|o| o.0 == cur).map_or(cur.clone(), |o| o.1.clone());
                            // On one line, cut short with "…" if it doesn't fit.
                            let fmt = &f.body;
                            fmt.SetTextAlignment(lead)?;
                            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                            let sign = self.dwrite.CreateEllipsisTrimmingSign(fmt).ok();
                            let cut = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                            fmt.SetTrimming(&cut, sign.as_ref())?;
                            ctx.DrawText(&wide(&label), fmt, &rect(ctl.left + 12.0 * s, ctl.top, ctl.right - 36.0 * s, ctl.bottom), &brush(pal.text, a)?, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                            let none = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_NONE, delimiter: 0, delimiterCount: 0 };
                            fmt.SetTrimming(&none, None::<&IDWriteInlineObject>)?;
                            // The chevron dips while pressed, as if the list is about to drop.
                            let dip = if pressed { 2.0 * s } else { 0.0 };
                            text("\u{E70D}", &f.chevron, rect(ctl.right - 36.0 * s, ctl.top + dip, ctl.right - 8.0 * s, ctl.bottom + dip), pal.text2, a, centre, true)?;
                        }
                        Kind::Text(placeholder) => {
                            let editing = self.editing.as_ref().filter(|e| e.0 == p.row.key).map(|e| &e.1);
                            fill_rr(ctl, 4.0 * s, pal.ctl, a)?;
                            if editing.is_none() {
                                fill_rr(ctl, 4.0 * s, pal.subtle, g * 0.6 * a)?;
                            }
                            stroke_rr(ctl, 4.0 * s, pal.ctl_stroke, a)?;
                            // Typing in it: an accent line along the bottom, like Windows' own boxes.
                            if editing.is_some() {
                                fill_rr(rect(ctl.left + 1.0 * s, ctl.bottom - 2.0 * s, ctl.right - 1.0 * s, ctl.bottom), 1.0 * s, pal.accent, a)?;
                            }
                            let (_, shift) = self.text_view(i);
                            let inner = rect(ctl.left + 8.0 * s, ctl.top + 2.0 * s, ctl.right - 8.0 * s, ctl.bottom - 2.0 * s);
                            ctx.PushAxisAlignedClip(&inner, D2D1_ANTIALIAS_MODE_ALIASED);
                            let fmt = &f.body;
                            let x0 = ctl.left + 10.0 * s - shift;
                            let value = editing.map_or_else(|| self.get_text(p.row.key), |t| t.text());
                            if let Some(t) = editing {
                                let (sa, sb) = t.selection();
                                if sa != sb {
                                    let (xa, xb) = (x0 + self.text_width(&t.before(sa), fmt), x0 + self.text_width(&t.before(sb), fmt));
                                    fill_rr(rect(xa, cy - 10.0 * s, xb, cy + 10.0 * s), 2.0 * s, pal.accent, 0.45 * a)?;
                                }
                            }
                            let (shown, colour) = if value.is_empty() && editing.is_none() { (placeholder.to_string(), pal.text2) } else { (value, pal.text) };
                            fmt.SetTextAlignment(lead)?;
                            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                            ctx.DrawText(&wide(&shown), fmt, &rect(x0, ctl.top, x0 + 10_000.0, ctl.bottom), &brush(colour, a)?, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                            if let Some(t) = editing {
                                let cx = (x0 + self.text_width(&t.before(t.caret()), fmt)).round();
                                fill_rr(rect(cx, cy - 9.0 * s, cx + (1.5 * s).max(1.0), cy + 9.0 * s), 0.0, pal.text, a)?;
                            }
                            ctx.PopAxisAlignedClip();
                        }
                        Kind::Button(label) => {
                            if pressed {
                                fill_rr(ctl, 4.0 * s, pal.ctl_press, a)?;
                            } else {
                                fill_rr(ctl, 4.0 * s, pal.ctl, a)?;
                                fill_rr(ctl, 4.0 * s, pal.subtle, g * 0.6 * a)?;
                            }
                            stroke_rr(ctl, 4.0 * s, pal.ctl_stroke, a)?;
                            text(label, &f.body, ctl, if pressed { pal.text2 } else { pal.text }, a, centre, true)?;
                        }
                        Kind::Note | Kind::Open { .. } | Kind::Jump { .. } => {}
                    }
                }
                ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
                // A slim scroll bar when the page is taller than the window.
                // Thin until the mouse is near it, then wide enough to grab (like Windows 11's).
                if let Some((y, bar, _)) = self.bar() {
                    let wide = self.bar_hover || self.bar_drag.is_some();
                    let bw = if wide { 6.0 } else { 2.0 } * s;
                    let right = self.w - 4.0 * s;
                    fill_rr(rect(right - bw, y, right, y + bar), bw / 2.0, pal.strong, if wide { 0.9 } else { 0.8 })?;
                }
                ctx.PopAxisAlignedClip();
                Ok(())
            })();
            drawing.end()?;
            result
        }
    }
}

/// Shows a drop-down's choices in the dock's own glass menu, dropping down from the box;
/// returns the one picked.
fn choose(hwnd: HWND, options: &[(String, String)], current: &str, anchor: RECT, min_w: f32) -> Option<String> {
    let engine = with(|s| s._gfx.engine())?;
    let entries = options.iter().enumerate().map(|(k, (value, label))| crate::menu::Entry::tick(k + 1, label, value == current)).collect();
    let picked = crate::menu::drop_down(&engine, hwnd, entries, anchor, min_w)?;
    picked.checked_sub(1).and_then(|k| options.get(k)).map(|o| o.0.clone())
}

fn run(hwnd: HWND, action: Action) {
    match action {
        Action::Choose { key, options, current, anchor, min_w } => {
            if let Some(v) = choose(hwnd, &options, &current, anchor, min_w) {
                with(|s| {
                    s.set_choice(key, &v);
                    s.draw();
                });
            }
        }
        Action::Button("open_file") => crate::apps::launch(&crate::apps::system_program("notepad.exe"), &format!("\"{}\"", crate::config::config_path().display())),
        Action::Button("setup") => crate::open_setup(),
        Action::Button("check_update") => crate::update::check_now(),
        Action::Button("codex_usage_setup") => crate::widgets::usage::open_setup(crate::widgets::WidgetId::CodexUsage),
        Action::Button("claude_usage_setup") => crate::widgets::usage::open_setup(crate::widgets::WidgetId::ClaudeUsage),
        Action::Button("store_startup") => crate::apps::launch("ms-settings:startupapps", ""),
        Action::Button("diagnostics_record") => {
            crate::diagnostics::toggle(crate::controller());
            diagnostics_changed();
        }
        Action::Button("diagnostics_discard") => {
            crate::diagnostics::discard();
            diagnostics_changed();
        }
        Action::Button("diagnostics_copy") => {
            if let Some(report) = crate::diagnostics::report() {
                let copied = crate::textedit::set_local_clipboard(hwnd, &report);
                let (message, flags) = if copied {
                    (w!("Support log copied. Review it before sharing."), MB_OK | MB_ICONINFORMATION)
                } else {
                    (w!("Couldn't copy the support log. Try again when the clipboard is free."), MB_OK | MB_ICONWARNING)
                };
                unsafe { MessageBoxW(hwnd, message, w!("Not Another Dock Diagnostics"), flags) };
            }
        }
        Action::Button("quit") => unsafe { PostQuitMessage(0) },
        Action::Button("reset") => {
            with(|s| {
                s.reset_page();
                s.draw();
            });
        }
        Action::Button(_) => {}
    }
}

fn xy(lp: LPARAM) -> (f32, f32) {
    ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                with(|s| {
                    s.resize();
                    s.draw();
                });
                // Minimized or back: the dock shows it.
                crate::refresh_soon();
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = xy(lp);
                with(|s| s.on_move(x, y));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with(|s| s.on_leave());
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = xy(lp);
                with(|s| s.on_down(x, y));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = xy(lp);
                if let Some(action) = with(|s| s.on_up(x, y)).flatten() {
                    run(hwnd, action);
                }
                LRESULT(0)
            }
            WM_CHAR => {
                if with(|s| s.on_char(wp.0 as u32)) == Some(true) {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_KEYDOWN => {
                if with(|s| s.on_key(wp.0 as u16)) == Some(true) {
                    return LRESULT(0);
                }
                // Esc (when not typing) or the keyboard's Back key: back from a card's page.
                let vk = VIRTUAL_KEY(wp.0 as u16);
                if (vk == VK_ESCAPE || vk == VK_BROWSER_BACK) && with(|s| s.editing.is_none() && (s.clear_search() || s.back())) == Some(true) {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            // Alt+Left: back, like a browser.
            WM_SYSKEYDOWN if VIRTUAL_KEY(wp.0 as u16) == VK_LEFT => {
                if with(|s| s.back()) == Some(true) {
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            // The mouse's back button.
            WM_XBUTTONUP => {
                if ((wp.0 >> 16) & 0xFFFF) as u16 == XBUTTON1 {
                    with(|s| s.back());
                }
                LRESULT(1)
            }
            // Another window took the keyboard: keep what was typed.
            WM_KILLFOCUS => {
                with(|s| s.commit_text());
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
                with(|s| s.on_wheel(delta));
                LRESULT(0)
            }
            WM_APP_FRAME => {
                with(|s| {
                    if s.frames.arrived(hwnd, WM_APP_FRAME, wp.0) {
                        s.tick();
                    }
                });
                LRESULT(0)
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_SAVE => {
                        let _ = KillTimer(hwnd, TIMER_SAVE);
                        with(|s| {
                            if s.save_pending {
                                let dragging = s.dragging.is_some();
                                s.save(dragging);
                            }
                        });
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
                // Light/dark theme or accent colour changed.
                with(|s| {
                    let (dark, accent) = theme();
                    s.dark = dark;
                    s.accent = accent;
                    apply_window_theme(hwnd, dark);
                    s.draw();
                });
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                LRESULT(0)
            }
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                let s = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
                mmi.ptMinTrackSize = POINT { x: (760.0 * s) as i32, y: (480.0 * s) as i32 };
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_DESTROY => {
                with(|s| s.commit_text());
                crate::refresh_soon();
                let old = WIN.with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.take()));
                drop(old);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every setting the window had before the pages were split into cards.
    const ALL_KEYS: &[&str] = &[
        "icon_size", "magnification", "magnify_range", "icon_style", "icon_theme", "icon_tint", "icon_shape", "icon_background", "indicator_style", "indicator_color",
        "background", "steady_blur", "show_in_recordings", "background_opacity", "border", "corner_radius", "padding", "spacing", "pill_spacing", "bottom_margin", "show_labels", "liquid_bend",
        "liquid_blur", "liquid_vivid", "liquid_dark", "liquid_rim", "auto_hide", "smart_hide", "auto_hide_delay_ms", "hide_in_fullscreen", "show_running_apps", "drag_to_pin", "recycle_bin",
        "window_previews", "preview_title_size", "preview_title_bold", "startup", "startup_mode", "startup_tips", "oled_care", "status_area", "clock_seconds",
        "tip_delay_ms", "hide_taskbar", "tips", "magic_lamp", "lamp_style", "bounce_on_launch", "reduce_motion", "anim_speed", "animation_ms", "popup_speed", "lamp_speed",
        "preview_speed", "display", "only_this_display_apps", "qs_brightness", "qs_brightness_all", "qs_volume", "qs_mic", "qs_devices", "qs_battery", "qs_tips",
        "now_playing", "now_playing_art", "now_playing_app_icon", "now_playing_controls", "now_playing_bar", "now_playing_paused", "width:music", "weather",
        "weather_city", "weather_fahrenheit", "width:weather", "resources", "resources_cpu", "resources_memory", "resources_gpu", "resources_network",
        "width:resources", "stocks", "stocks_symbols", "width:stocks", "battery_hub", "battery_hub_hidden", "width:battery", "steam_downloads", "downloads_browsers", "width:steam", "codex_usage",
        "codex_usage_setup", "width:codex_usage", "claude_usage", "claude_usage_setup", "width:claude_usage", "widgets_tips", "widgets_tips2", "about", "auto_update", "check_update", "diagnostics_record",
        "diagnostics_copy", "diagnostics_discard", "setup", "open_file", "quit",
    ];

    fn liquid() -> Config {
        Config { background_color: "liquid".into(), ..Config::default() }
    }

    #[test]
    fn every_setting_is_on_exactly_one_page_or_card() {
        let cfg = liquid();
        let v = View { cfg: &cfg, startup: true, displays: &["Display 1".into(), "Display 2".into()] };
        let mut seen: Vec<&str> = Vec::new();
        for p in 0..PAGES.len() {
            let page = v.page(p);
            seen.extend(page.sections.iter().flat_map(|s| s.rows.iter().map(|r| r.key)));
            for card in &page.cards {
                seen.extend(card.sections.iter().flat_map(|s| s.rows.iter().map(|r| r.key)));
            }
        }
        let mut sorted = seen.clone();
        sorted.sort();
        let mut want = ALL_KEYS.to_vec();
        if cfg!(feature = "store") {
            want.retain(|key| !matches!(*key, "startup" | "startup_mode" | "startup_tips" | "auto_update" | "check_update"));
            want.extend(["store_startup", "store_updates"]);
        }
        want.sort();
        assert_eq!(sorted, want);
    }

    #[test]
    fn a_cards_switch_is_also_its_first_row() {
        let cfg = liquid();
        let v = View { cfg: &cfg, startup: true, displays: &[] };
        for p in 0..PAGES.len() {
            for card in v.page(p).cards {
                if let Some(key) = card.switch {
                    assert_eq!(card.sections[0].rows[0].key, key, "{}", card.title);
                    assert!(matches!(card.sections[0].rows[0].kind, Kind::Toggle));
                }
            }
        }
    }

    #[test]
    fn long_pages_are_cards_and_short_ones_stay_flat() {
        let cfg = liquid();
        let v = View { cfg: &cfg, startup: true, displays: &[] };
        let titles = |p: usize| v.page(p).cards.iter().map(|c| c.title).collect::<Vec<_>>();
        assert_eq!(titles(0), ["Icons", "Running app mark", "Background", "Shape & spacing"]);
        assert_eq!(titles(1), ["Hiding", "Apps & previews", "Starting", "Displays", "OLED care"]);
        assert_eq!(titles(2), ["Effects", "Speed"]);
        assert!(titles(3).is_empty() && titles(4).is_empty() && titles(6).is_empty());
        // One card per widget, in the dock's own order, each with its switch.
        let widgets = v.page(WIDGETS_PAGE).cards;
        assert_eq!(widgets.len(), crate::widgets::WidgetId::ALL.len());
        for (card, id) in widgets.iter().zip(crate::widgets::WidgetId::ALL) {
            assert_eq!(card.title, id.title());
            assert!(card.switch.is_some());
        }
    }

    #[test]
    fn search_finds_titles_first_then_descriptions_and_skips_tips() {
        let cfg = liquid();
        let v = View { cfg: &cfg, startup: true, displays: &[] };
        // Found in a card, with where it lives.
        let hits = search(&v, "Corner");
        assert_eq!((hits[0].key, hits[0].page, hits[0].card), ("corner_radius", 0, Some(3)));
        // Descriptions count too, whatever the case.
        assert!(search(&v, "cpu").iter().any(|h| h.key == "resources_cpu"));
        // Every title match comes before any description-only match.
        let hits = search(&v, "windows");
        let in_title: Vec<bool> = hits.iter().map(|h| h.title.to_lowercase().contains("windows")).collect();
        assert!(in_title.contains(&true) && in_title.contains(&false));
        assert!(in_title.windows(2).all(|w| w[0] || !w[1]), "{in_title:?}");
        // Tips are not settings.
        assert!(search(&v, "using the clock").is_empty());
        // Every word has to be there, in any order.
        assert!(search(&v, "speed overall").iter().any(|h| h.key == "anim_speed"));
        assert!(search(&v, "   ").is_empty());
        // An exact name wins, and settings you can change come before greyed-out ones.
        assert_eq!(search(&v, "blur")[0].key, "liquid_blur");
    }
}
