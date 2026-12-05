//! The dock's own calendar: a glass panel that rises out of the dock above the clock, with your
//! notifications on top, then the month with today marked, and buttons for Windows'
//! notification centre and date & time settings.
//!
//! Windows' own calendar lives inside its notification centre, which slides in from the right
//! and can't be animated from outside smoothly, so the dock draws this one itself.

use crate::gfx::{Engine, Gfx, ms, v2, v3};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Graphics::SizeInt32;
use windows::UI::Color;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

// Layout, in DIPs.
const W: f32 = 312.0;
/// The calendar part; the notifications above it add their own height.
const H: f32 = 426.0;
const SIDE: f32 = 16.0;
const CELL: f32 = 40.0;
const TITLE_Y: f32 = 12.0;
const MONTH_Y: f32 = 52.0;
const DAYS_Y: f32 = 96.0;
const GRID_Y: f32 = 124.0;
const FOOT_Y: f32 = 380.0;
const RADIUS: f32 = 8.0;
// The notifications part.
const NOTE_HEAD: f32 = 44.0;
const CARD_H: f32 = 66.0;
const CARD_GAP: f32 = 6.0;
const MAX_CARDS: usize = 3;
const MORE_H: f32 = 30.0;
const EMPTY_H: f32 = 34.0;
const NOTE_PAD: f32 = 12.0;
/// Posted to the panel when the notifications have been read.
const WM_APP_NOTES: u32 = WM_APP + 41;

const RISE_MS: u32 = 300;
const SINK_MS: u32 = 180;
const TIMER_HIDE: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    Prev,
    Next,
    Notifications,
    Settings,
    Day(usize),
    ClearAll,
    Note(usize),
    Dismiss(usize),
    /// "N more" (opens Windows' notification centre), or the note that reading is turned off.
    More,
}

#[derive(Clone, Copy, PartialEq)]
struct Date {
    y: i32,
    m: u32,
    d: u32,
}

struct Calendar {
    hwnd: HWND,
    gfx: Gfx,
    panel: ContainerVisual,
    surface: CompositionDrawingSurface,
    /// The rounded outline, rebuilt for each size.
    border: Option<ShapeVisual>,
    ease_in: CubicBezierEasingFunction,
    ease_out: CubicBezierEasingFunction,
    dwrite: IDWriteFactory,
    /// The month on show.
    year: i32,
    month: u32,
    selected: Option<Date>,
    hover: Option<Hit>,
    tracking: bool,
    /// The clock on screen: clicks there toggle the panel.
    zone: RECT,
    s: f32,
    /// Shown, and not on its way out.
    open: bool,
    /// Your notifications, newest first (kept from last time while a fresh read runs), and
    /// whether Windows lets the dock read them.
    notes: Vec<crate::notes::Note>,
    notes_allowed: bool,
    /// Height of the notifications part (DIPs), and where the dock's top is.
    nh: f32,
    dock_top: i32,
}

thread_local! {
    static WIN: RefCell<Option<Calendar>> = const { RefCell::new(None) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
}

fn with<R>(f: impl FnOnce(&mut Calendar) -> R) -> Option<R> {
    WIN.with(|w| {
        let mut b = w.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

pub fn is_open() -> bool {
    WIN.with(|w| w.try_borrow().ok().is_some_and(|w| w.as_ref().is_some_and(|c| c.open)))
}

/// The clock was clicked.
pub fn toggle(engine: &Rc<Engine>, zone: RECT, dock_top: i32) {
    if is_open() {
        close();
    } else {
        open(engine, zone, dock_top);
    }
}

fn today() -> Date {
    let t = unsafe { GetLocalTime() };
    Date { y: t.wYear as i32, m: t.wMonth as u32, d: t.wDay as u32 }
}

/// Days since 1970-01-01.
fn days(d: Date) -> i64 {
    let (y, m) = if d.m <= 2 { (d.y as i64 - 1, d.m as i64 + 9) } else { (d.y as i64, d.m as i64 - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d.d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn from_days(z: i64) -> Date {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    Date { y: (yoe + era * 400 + (m <= 2) as i64) as i32, m, d }
}

/// 0 = Monday … 6 = Sunday.
fn weekday(d: Date) -> usize {
    (days(d) + 3).rem_euclid(7) as usize
}

/// The first day of the week where you live (0 = Monday).
fn first_weekday() -> usize {
    let mut buf = [0u16; 8];
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), 0x100C, Some(&mut buf)) };
    if n > 1 { (buf[0].wrapping_sub(b'0' as u16) as usize).min(6) } else { 0 }
}

/// The shortest names of the days, Monday first ("Mo", "Tu", …).
fn day_names() -> Vec<String> {
    (0..7)
        .map(|i| {
            let mut buf = [0u16; 32];
            let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), 0x60 + i, Some(&mut buf)) };
            String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
        })
        .collect()
}

/// Formats a date with a pattern such as "MMMM yyyy", in your language.
fn format(d: Date, pattern: &str) -> String {
    let st = windows::Win32::Foundation::SYSTEMTIME { wYear: d.y as u16, wMonth: d.m as u16, wDay: d.d as u16, ..Default::default() };
    let pat: Vec<u16> = pattern.encode_utf16().chain(Some(0)).collect();
    let mut buf = [0u16; 128];
    let n = unsafe { GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), Some(&st), PCWSTR(pat.as_ptr()), Some(&mut buf), PCWSTR::null()) };
    String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
}

/// The 42 days the month's grid shows, starting on the week's first day.
fn grid(year: i32, month: u32) -> Vec<Date> {
    let first = Date { y: year, m: month, d: 1 };
    let lead = (weekday(first) + 7 - first_weekday()) % 7;
    let start = days(first) - lead as i64;
    (0..42).map(|i| from_days(start + i)).collect()
}

pub fn close() {
    let hwnd = with(|c| {
        if !c.open {
            return None;
        }
        c.open = false;
        c.animate(false);
        Some(c.hwnd)
    })
    .flatten();
    if let Some(h) = hwnd {
        unsafe {
            SetTimer(h, TIMER_HIDE, SINK_MS + 10, None);
        }
    }
    hook(false);
}

fn open(engine: &Rc<Engine>, zone: RECT, dock_top: i32) {
    if WIN.with(|w| w.borrow().is_none()) {
        let Some(c) = create(engine) else { return };
        WIN.with(|w| *w.borrow_mut() = Some(c));
    }
    let hwnd = with(|c| {
        let t = today();
        c.year = t.y;
        c.month = t.m;
        c.selected = None;
        c.hover = None;
        c.zone = zone;
        c.open = true;
        c.dock_top = dock_top;
        c.nh = c.notes_height();
        c.layout(dock_top);
        crate::notes::fetch(c.hwnd, WM_APP_NOTES);
        c.draw();
        unsafe {
            let _ = KillTimer(c.hwnd, TIMER_HIDE);
        }
        c.animate(true);
        c.hwnd
    });
    let Some(hwnd) = hwnd else { return };
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        // With the keyboard it can close on Esc, and when another window comes to the front.
        let _ = SetForegroundWindow(hwnd);
    }
    hook(true);
}

fn create(engine: &Rc<Engine>) -> Option<Calendar> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockCalendar"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
            w!("HarborDockCalendar"),
            w!("Calendar"),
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
        // No frame or shadow from Windows: the panel draws its own glass, which moves as it opens.
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
        let no_round = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as *const _, 4);
        let gfx = Gfx::new(engine, hwnd).ok()?;
        let c = gfx.compositor.clone();
        let panel = c.CreateContainerVisual().ok()?;
        let _ = panel.SetRelativeSizeAdjustment(v2(1.0, 1.0));
        let (dark, _) = crate::settings::theme();
        if let Ok(backdrop) = c.CreateHostBackdropBrush() {
            let blur = c.CreateSpriteVisual().ok()?;
            let _ = blur.SetBrush(&backdrop);
            let _ = blur.SetRelativeSizeAdjustment(v2(1.0, 1.0));
            panel.Children().ok()?.InsertAtTop(&blur).ok()?;
        }
        let tint = if dark { Color { A: 170, R: 32, G: 32, B: 32 } } else { Color { A: 170, R: 243, G: 243, B: 243 } };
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
        panel.Children().ok()?.InsertAtTop(&sprite).ok()?;
        gfx.root.Children().ok()?.InsertAtTop(&panel).ok()?;
        // WinUI's curves: "decelerate" to arrive, "accelerate" to leave.
        let ease_out = c.CreateCubicBezierEasingFunction(v2(0.1, 0.9), v2(0.2, 1.0)).ok()?;
        let ease_in = c.CreateCubicBezierEasingFunction(v2(0.7, 0.0), v2(1.0, 0.5)).ok()?;
        let dwrite = gfx.dwrite();
        let t = today();
        Some(Calendar {
            hwnd,
            gfx,
            panel,
            surface,
            border: None,
            ease_in,
            ease_out,
            dwrite,
            year: t.y,
            month: t.m,
            selected: None,
            hover: None,
            tracking: false,
            zone: RECT::default(),
            s: 1.0,
            open: false,
            notes: Vec::new(),
            notes_allowed: true,
            nh: NOTE_HEAD + EMPTY_H + NOTE_PAD,
            dock_top: 0,
        })
    }
}

impl Calendar {
    /// Puts the window centred above the clock, its bottom just above the dock, and fits the
    /// glass's rounded corners and outline to it.
    fn layout(&mut self, dock_top: i32) {
        unsafe {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromRect(&self.zone, MONITOR_DEFAULTTONEAREST), &mut mi);
            let screen = mi.rcMonitor;
            let probe = WindowFromPoint(POINT { x: (self.zone.left + self.zone.right) / 2, y: (self.zone.top + self.zone.bottom) / 2 });
            self.s = GetDpiForWindow(probe).max(96) as f32 / 96.0;
            let s = self.s;
            let (w, h) = ((W * s).round() as i32, ((self.nh + H) * s).round() as i32);
            let centre = (self.zone.left + self.zone.right) / 2;
            let x = (centre - w / 2).clamp(screen.left + (8.0 * s) as i32, screen.right - w - (8.0 * s) as i32);
            let y = dock_top - (10.0 * s) as i32 - h;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
            let _ = self.surface.Resize(SizeInt32 { Width: w, Height: h });
            let c = &self.gfx.compositor;
            let (wf, hf, r) = (w as f32, h as f32, RADIUS * s);
            let _ = self.panel.SetSize(v2(wf, hf));
            if let Ok(clip) = c.CreateRectangleClipWithSidesAndRadius(0.0, 0.0, wf, hf, v2(r, r), v2(r, r), v2(r, r), v2(r, r)) {
                let _ = self.panel.SetClip(&clip);
            }
            if let Some(old) = self.border.take() {
                if let Ok(kids) = self.panel.Children() {
                    let _ = kids.Remove(&old);
                }
            }
            let (dark, _) = crate::settings::theme();
            let edge = if dark { Color { A: 40, R: 255, G: 255, B: 255 } } else { Color { A: 30, R: 0, G: 0, B: 0 } };
            let thick = s.max(1.0).round();
            let border = (|| -> Result<ShapeVisual> {
                let geo = c.CreateRoundedRectangleGeometry()?;
                geo.SetCornerRadius(v2(r - thick / 2.0, r - thick / 2.0))?;
                geo.SetOffset(v2(thick / 2.0, thick / 2.0))?;
                geo.SetSize(v2(wf - thick, hf - thick))?;
                let shape = c.CreateSpriteShapeWithGeometry(&geo)?;
                shape.SetStrokeBrush(&c.CreateColorBrushWithColor(edge)?)?;
                shape.SetStrokeThickness(thick)?;
                let sv = c.CreateShapeVisual()?;
                sv.Shapes()?.Append(&shape)?;
                sv.SetSize(v2(wf, hf))?;
                self.panel.Children()?.InsertAtTop(&sv)?;
                Ok(sv)
            })();
            self.border = border.ok();
        }
    }

    /// Rises out of the dock (`true`) or sinks back into it.
    fn animate(&self, up: bool) {
        let c = &self.gfx.compositor;
        let h = (self.nh + H) * self.s;
        let run = || -> Result<()> {
            let (from, to, ease, dur) = if up { (h, 0.0, &self.ease_out, RISE_MS) } else { (0.0, h, &self.ease_in, SINK_MS) };
            let a = c.CreateVector3KeyFrameAnimation()?;
            a.InsertKeyFrame(0.0, v3(0.0, from, 0.0))?;
            a.InsertKeyFrameWithEasingFunction(1.0, v3(0.0, to, 0.0), ease)?;
            a.SetDuration(ms(dur))?;
            self.panel.StartAnimation(&HSTRING::from("Offset"), &a)?;
            let f = c.CreateScalarKeyFrameAnimation()?;
            f.InsertKeyFrame(0.0, if up { 0.0 } else { 1.0 })?;
            f.InsertKeyFrameWithEasingFunction(1.0, if up { 1.0 } else { 0.0 }, ease)?;
            f.SetDuration(ms(if up { dur * 2 / 3 } else { dur }))?;
            self.panel.StartAnimation(&HSTRING::from("Opacity"), &f)?;
            Ok(())
        };
        let _ = run();
    }

    /// How many notification cards show, and how many more there are.
    fn cards(&self) -> (usize, usize) {
        let n = self.notes.len().min(MAX_CARDS);
        (n, self.notes.len() - n)
    }

    /// Height of the notifications part, in DIPs.
    fn notes_height(&self) -> f32 {
        let (n, more) = self.cards();
        if !self.notes_allowed || n == 0 {
            return NOTE_HEAD + EMPTY_H + NOTE_PAD;
        }
        NOTE_HEAD + n as f32 * (CARD_H + CARD_GAP) - CARD_GAP + if more > 0 { MORE_H } else { 0.0 } + NOTE_PAD
    }

    fn cell(&self, i: usize) -> D2D_RECT_F {
        let s = self.s;
        let (col, row) = ((i % 7) as f32, (i / 7) as f32);
        let l = (SIDE + col * CELL) * s;
        let t = (self.nh + GRID_Y + row * CELL) * s;
        D2D_RECT_F { left: l, top: t, right: l + CELL * s, bottom: t + CELL * s }
    }

    fn button(&self, hit: Hit) -> D2D_RECT_F {
        let s = self.s;
        let r = |l: f32, t: f32, w: f32, h: f32| D2D_RECT_F { left: l * s, top: t * s, right: (l + w) * s, bottom: (t + h) * s };
        let top = self.nh;
        let card = |i: usize| (SIDE - 6.0, NOTE_HEAD + i as f32 * (CARD_H + CARD_GAP), W - 2.0 * SIDE + 12.0);
        match hit {
            Hit::Prev => r(W - SIDE - 72.0, top + MONTH_Y + 4.0, 32.0, 32.0),
            Hit::Next => r(W - SIDE - 36.0, top + MONTH_Y + 4.0, 32.0, 32.0),
            Hit::Notifications => r(SIDE - 4.0, top + FOOT_Y, 140.0, 36.0),
            Hit::Settings => r(W - SIDE - 36.0, top + FOOT_Y, 36.0, 36.0),
            Hit::Day(i) => self.cell(i),
            Hit::ClearAll => r(W - SIDE - 74.0, 8.0, 78.0, 30.0),
            Hit::Note(i) => {
                let (l, t, w) = card(i);
                r(l, t, w, CARD_H)
            }
            Hit::Dismiss(i) => {
                let (l, t, w) = card(i);
                r(l + w - 34.0, t + 4.0, 30.0, 26.0)
            }
            Hit::More => {
                let (n, _) = self.cards();
                let t = if self.notes_allowed && n > 0 { NOTE_HEAD + n as f32 * (CARD_H + CARD_GAP) - CARD_GAP + 2.0 } else { NOTE_HEAD };
                r(SIDE - 6.0, t, W - 2.0 * SIDE + 12.0, if n > 0 { MORE_H - 4.0 } else { EMPTY_H })
            }
        }
    }

    /// What's clickable right now.
    fn hits(&self) -> Vec<Hit> {
        let mut v = vec![Hit::Prev, Hit::Next, Hit::Notifications, Hit::Settings];
        let (n, more) = self.cards();
        if self.notes_allowed && n > 0 {
            v.push(Hit::ClearAll);
            v.extend((0..n).map(Hit::Dismiss));
            v.extend((0..n).map(Hit::Note));
        }
        if !self.notes_allowed || more > 0 {
            v.push(Hit::More);
        }
        v.extend((0..42).map(Hit::Day));
        v
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let inside = |r: D2D_RECT_F| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        self.hits().into_iter().find(|&h| inside(self.button(h)))
    }

    /// Picks up a finished read of your notifications, resizing the panel to fit.
    fn on_notes(&mut self) {
        let Some(result) = crate::notes::take() else { return };
        match result {
            Some(list) => {
                self.notes = list;
                self.notes_allowed = true;
            }
            None => {
                self.notes.clear();
                self.notes_allowed = false;
            }
        }
        self.refit();
    }

    /// After the list changed: new height (the bottom stays put above the dock), then redraw.
    fn refit(&mut self) {
        let nh = self.notes_height();
        if (nh - self.nh).abs() > 0.5 {
            self.nh = nh;
            self.hover = None;
            if self.open {
                self.layout(self.dock_top);
            }
        }
        self.draw();
    }

    fn draw(&self) {
        let _ = self.paint();
    }

    fn paint(&self) -> Result<()> {
        let s = self.s;
        let (w, _) = (W * s, H * s);
        let (dark, accent) = crate::settings::theme();
        let ink = if dark { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) };
        let t = today();
        let days = grid(self.year, self.month);
        let names = day_names();
        let first = first_weekday();
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
            let mut off = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let result = (|| -> Result<()> {
                let brush = |a: f32| ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: ink.0, g: ink.1, b: ink.2, a }, None);
                let text = |txt: &str, r: D2D_RECT_F, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT, b: &ID2D1Brush, font: PCWSTR| -> Result<()> {
                    let fmt = self.dwrite.CreateTextFormat(font, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * s, w!("en-us"))?;
                    fmt.SetTextAlignment(align)?;
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    let wide: Vec<u16> = txt.encode_utf16().collect();
                    ctx.DrawText(&wide, &fmt, &r, b, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    Ok(())
                };
                let ui = w!("Segoe UI Variable Text");
                let icons = w!("Segoe Fluent Icons");
                let nrow = |l: f32, top: f32, r: f32, h: f32| D2D_RECT_F { left: l * s, top: top * s, right: r * s, bottom: (top + h) * s };
                // The calendar part sits below the notifications.
                let row = |l: f32, top: f32, r: f32, h: f32| nrow(l, self.nh + top, r, h);
                // Hover highlight.
                if let Some(hv) = self.hover {
                    if !matches!(hv, Hit::Day(_) | Hit::Note(_) | Hit::Dismiss(_)) {
                        let r = self.button(hv);
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: 4.0 * s, radiusY: 4.0 * s }, &brush(if dark { 0.08 } else { 0.05 })?);
                    }
                }
                // Text cut off with "…" when it doesn't fit.
                let clipped = |txt: &str, r: D2D_RECT_F, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT, b: &ID2D1Brush| -> Result<()> {
                    let fmt = self.dwrite.CreateTextFormat(ui, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * s, w!("en-us"))?;
                    fmt.SetTextAlignment(align)?;
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    let sign = self.dwrite.CreateEllipsisTrimmingSign(&fmt)?;
                    fmt.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 }, &sign)?;
                    let wide: Vec<u16> = txt.encode_utf16().collect();
                    ctx.DrawText(&wide, &fmt, &r, b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    Ok(())
                };
                // Notifications, newest first.
                text("Notifications", nrow(SIDE, 8.0, W - SIDE - 80.0, 30.0), 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.95)?.cast()?, ui)?;
                let (n, more) = self.cards();
                if !self.notes_allowed {
                    clipped("Turned off for apps in Windows: click to allow", self.button(Hit::More), 12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.6)?.cast()?)?;
                } else if n == 0 {
                    text("No new notifications", nrow(SIDE, NOTE_HEAD, W - SIDE, EMPTY_H), 12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.6)?.cast()?, ui)?;
                } else {
                    text("Clear all", self.button(Hit::ClearAll), 12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.8)?.cast()?, ui)?;
                    for (i, note) in self.notes.iter().take(n).enumerate() {
                        let r = self.button(Hit::Note(i));
                        let hot = matches!(self.hover, Some(Hit::Note(k)) | Some(Hit::Dismiss(k)) if k == i);
                        let card = D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0 * s, radiusY: 6.0 * s };
                        ctx.FillRoundedRectangle(&card, &brush(if hot { if dark { 0.11 } else { 0.08 } } else if dark { 0.06 } else { 0.04 })?);
                        let (l, rr, t) = (r.left + 10.0 * s, r.right - 10.0 * s, r.top);
                        let line_at = |dy: f32, h: f32, right: f32| D2D_RECT_F { left: l, top: t + dy * s, right, bottom: t + (dy + h) * s };
                        // App and time (the time makes room for × on hover).
                        let app = if note.app.is_empty() { "Notification" } else { note.app.as_str() };
                        clipped(app, line_at(6.0, 18.0, rr - 70.0 * s), 11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.65)?.cast()?)?;
                        if hot {
                            let x = self.button(Hit::Dismiss(i));
                            if self.hover == Some(Hit::Dismiss(i)) {
                                ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: x, radiusX: 4.0 * s, radiusY: 4.0 * s }, &brush(if dark { 0.1 } else { 0.07 })?);
                            }
                            text("\u{E711}", x, 10.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.85)?.cast()?, icons)?;
                        } else {
                            clipped(&note.when, line_at(6.0, 18.0, rr), 11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, &brush(0.55)?.cast()?)?;
                        }
                        clipped(&note.title, line_at(24.0, 20.0, rr), 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.95)?.cast()?)?;
                        if !note.body.is_empty() {
                            clipped(&note.body, line_at(43.0, 18.0, rr), 12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.75)?.cast()?)?;
                        }
                    }
                    if more > 0 {
                        let label = if more == 1 { "1 more in the notification centre".to_string() } else { format!("{more} more in the notification centre") };
                        text(&label, self.button(Hit::More), 12.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.7)?.cast()?, ui)?;
                    }
                }
                ctx.FillRectangle(&nrow(0.0, self.nh - 1.0, W, 1.0 / s), &brush(if dark { 0.09 } else { 0.08 })?);
                // Today's date, in full.
                text(&format(t, "dddd, d MMMM"), row(SIDE, TITLE_Y, W - SIDE, 36.0), 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.95)?.cast()?, ui)?;
                let line = brush(if dark { 0.09 } else { 0.08 })?;
                ctx.FillRectangle(&row(0.0, MONTH_Y - 2.0, W, 1.0 / s), &line);
                // The month on show, and arrows to the previous and next.
                let shown = Date { y: self.year, m: self.month, d: 1 };
                text(&format(shown, "MMMM yyyy"), row(SIDE, MONTH_Y, W - SIDE - 80.0, 40.0), 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.95)?.cast()?, ui)?;
                text("\u{E70E}", self.button(Hit::Prev), 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.8)?.cast()?, icons)?;
                text("\u{E70D}", self.button(Hit::Next), 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.8)?.cast()?, icons)?;
                // Day names, starting where your week starts.
                for col in 0..7 {
                    let name = names.get((first + col) % 7).cloned().unwrap_or_default();
                    let l = SIDE + col as f32 * CELL;
                    text(&name, row(l, DAYS_Y, l + CELL, 28.0), 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.85)?.cast()?, ui)?;
                }
                // The days.
                let accent_brush = ctx.CreateSolidColorBrush(&accent, None)?;
                let on_accent = ctx.CreateSolidColorBrush(&if dark { D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 } } else { D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 } }, None)?;
                for (i, d) in days.iter().enumerate() {
                    let r = self.cell(i);
                    let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
                    let dot = D2D1_ELLIPSE { point: D2D_POINT_2F { x: cx, y: cy }, radiusX: 17.0 * s, radiusY: 17.0 * s };
                    let is_today = *d == t;
                    if is_today {
                        ctx.FillEllipse(&dot, &accent_brush);
                    } else if self.hover == Some(Hit::Day(i)) {
                        ctx.FillEllipse(&dot, &brush(if dark { 0.08 } else { 0.05 })?);
                    }
                    if self.selected == Some(*d) && !is_today {
                        ctx.DrawEllipse(&dot, &accent_brush, 1.5 * s, None);
                    }
                    let in_month = d.m == self.month;
                    let b: ID2D1Brush = if is_today { on_accent.cast()? } else { brush(if in_month { 0.92 } else { 0.4 })?.cast()? };
                    text(&d.d.to_string(), r, 14.0, if is_today { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL }, DWRITE_TEXT_ALIGNMENT_CENTER, &b, ui)?;
                }
                // Footer: Windows' notifications, and date & time settings.
                ctx.FillRectangle(&row(0.0, FOOT_Y - 8.0, W, 1.0 / s), &line);
                let nb = self.button(Hit::Notifications);
                text("\u{EA8F}", D2D_RECT_F { left: nb.left + 8.0 * s, top: nb.top, right: nb.left + 28.0 * s, bottom: nb.bottom }, 14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.85)?.cast()?, icons)?;
                text("Notifications", D2D_RECT_F { left: nb.left + 34.0 * s, ..nb }, 13.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.9)?.cast()?, ui)?;
                text("\u{E713}", self.button(Hit::Settings), 14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.85)?.cast()?, icons)?;
                let _ = w;
                Ok(())
            })();
            interop.EndDraw()?;
            result
        }
    }

    fn step_month(&mut self, by: i32) {
        let m = self.month as i32 - 1 + by;
        self.year += m.div_euclid(12);
        self.month = m.rem_euclid(12) as u32 + 1;
        self.draw();
    }

    fn on_move(&mut self, x: f32, y: f32) {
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

    /// What a click does (after the panel's own state is updated).
    fn on_click(&mut self, x: f32, y: f32) -> Option<&'static str> {
        match self.hit(x, y)? {
            Hit::Prev => self.step_month(-1),
            Hit::Next => self.step_month(1),
            Hit::Day(i) => {
                let d = grid(self.year, self.month)[i];
                if d.m != self.month {
                    self.year = d.y;
                    self.month = d.m;
                }
                self.selected = Some(d);
                self.draw();
            }
            Hit::Notifications => return Some("ms-actioncenter:"),
            Hit::Settings => return Some("ms-settings:dateandtime"),
            Hit::ClearAll => {
                crate::notes::clear_all();
                self.notes.clear();
                self.refit();
            }
            Hit::Dismiss(i) => {
                if i < self.notes.len() {
                    crate::notes::dismiss(self.notes.remove(i).id);
                    self.refit();
                }
            }
            Hit::Note(i) => {
                if i < self.notes.len() {
                    let note = self.notes.remove(i);
                    crate::notes::open(&note);
                    // Nothing more to open: just close the panel.
                    return Some("");
                }
            }
            Hit::More => return Some(if self.notes_allowed { "ms-actioncenter:" } else { "ms-settings:privacy-notifications" }),
        }
        None
    }
}

fn xy(lp: LPARAM) -> (f32, f32) {
    ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                let (x, y) = xy(lp);
                with(|c| c.on_move(x, y));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with(|c| {
                    c.tracking = false;
                    c.hover = None;
                    c.draw();
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = xy(lp);
                if let Some(Some(uri)) = with(|c| c.on_click(x, y)) {
                    close();
                    if !uri.is_empty() {
                        crate::status::open(uri);
                    }
                }
                LRESULT(0)
            }
            WM_APP_NOTES => {
                with(|c| c.on_notes());
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
                with(|c| c.step_month(if delta > 0 { -1 } else { 1 }));
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_HIDE => {
                let _ = KillTimer(hwnd, TIMER_HIDE);
                if !is_open() {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    close();
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_ESCAPE => close(),
                    VK_LEFT | VK_UP | VK_PRIOR => {
                        with(|c| c.step_month(-1));
                    }
                    VK_RIGHT | VK_DOWN | VK_NEXT => {
                        with(|c| c.step_month(1));
                    }
                    _ => {}
                }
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

/// In case the panel couldn't take the keyboard: a press outside it (and off the clock) closes it.
unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
            let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
            let mine = WIN.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|c| (c.hwnd, c.zone))));
            if let Some((h, zone)) = mine {
                let in_zone = pt.x >= zone.left && pt.x < zone.right && pt.y >= zone.top && pt.y < zone.bottom;
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                let in_panel = pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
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
