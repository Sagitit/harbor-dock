//! The dock's own right-click menus: a glass panel that rises out of the dock, in the same
//! style as the calendar and Quick Settings, instead of Windows' plain menu.
//!
//! `run` shows the menu and waits (like Windows' TrackPopupMenu) until you pick something or
//! dismiss it, then returns the id of what you picked.

use crate::gfx::{Engine, Gfx, ms, v2, v3};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Graphics::SizeInt32;
use windows::UI::Color;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

// Layout, in DIPs.
const PAD: f32 = 5.0;
const ROW_H: f32 = 34.0;
const SEP_H: f32 = 9.0;
const HEAD_H: f32 = 38.0;
const LABEL_H: f32 = 26.0;
const INSET: f32 = 5.0;
const GLYPH_W: f32 = 36.0;
const TRAIL_W: f32 = 56.0;
const INDENT: f32 = 16.0;
const FONT: f32 = 13.0;
const RADIUS: f32 = 8.0;
const MIN_W: f32 = 220.0;
const MAX_W: f32 = 420.0;

const RISE_MS: u32 = 200;
const SINK_MS: u32 = 120;
const RISE_BY: f32 = 14.0;
const TIMER_HIDE: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;

/// What to put after an item's text.
#[derive(Clone, Copy, PartialEq)]
pub enum Mark {
    None,
    /// An on/off switch.
    Switch(bool),
    /// One choice out of several: a tick when chosen.
    Tick(bool),
}

#[derive(Clone)]
pub enum Entry {
    Item { id: usize, text: String, glyph: Option<char>, mark: Mark, enabled: bool, indent: bool },
    /// A group that unfolds in place when clicked.
    Group { text: String, glyph: Option<char>, entries: Vec<Entry> },
    /// A title at the top, such as the app's name.
    Header(String),
    /// A small title over a few items, such as "Recent".
    Label(String),
    Separator,
}

impl Entry {
    pub fn item(id: usize, text: &str, glyph: Option<char>) -> Entry {
        Entry::Item { id, text: text.to_string(), glyph, mark: Mark::None, enabled: true, indent: false }
    }
    pub fn switch(id: usize, text: &str, on: bool) -> Entry {
        Entry::Item { id, text: text.to_string(), glyph: None, mark: Mark::Switch(on), enabled: true, indent: false }
    }
    pub fn tick(id: usize, text: &str, on: bool) -> Entry {
        Entry::Item { id, text: text.to_string(), glyph: None, mark: Mark::Tick(on), enabled: true, indent: false }
    }
    pub fn group(text: &str, glyph: Option<char>, entries: Vec<Entry>) -> Entry {
        Entry::Group { text: text.to_string(), glyph, entries }
    }
    /// Greyed out and not clickable unless `on`.
    pub fn enabled(mut self, on: bool) -> Entry {
        if let Entry::Item { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }
    /// Shown a step in, under the item it belongs to.
    pub fn indented(mut self) -> Entry {
        if let Entry::Item { indent, .. } = &mut self {
            *indent = true;
        }
        self
    }
}

/// One line of the menu as shown: an entry, how deep, and where (DIPs from the top).
#[derive(Clone, Copy)]
struct Row {
    /// Index into the top-level entries, and into a group's entries when inside one.
    at: (usize, Option<usize>),
    top: f32,
    h: f32,
}

struct Menu {
    hwnd: HWND,
    gfx: Gfx,
    panel: ContainerVisual,
    surface: CompositionDrawingSurface,
    border: Option<ShapeVisual>,
    ease_in: CubicBezierEasingFunction,
    ease_out: CubicBezierEasingFunction,
    dwrite: IDWriteFactory,
    entries: Vec<Entry>,
    /// The group unfolded, if any (top-level index).
    unfolded: Option<usize>,
    rows: Vec<Row>,
    hover: Option<usize>,
    tracking: bool,
    /// Where it sits: centred over `centre_x`, its bottom at `bottom`.
    centre_x: i32,
    bottom: i32,
    s: f32,
    w: f32,
    h: f32,
    open: bool,
}

thread_local! {
    static WIN: RefCell<Option<Menu>> = const { RefCell::new(None) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
    /// Set when the menu is done: Some(picked id) or Some(None) for dismissed.
    static DONE: Cell<Option<Option<usize>>> = const { Cell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Menu) -> R) -> Option<R> {
    WIN.with(|w| {
        let mut b = w.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

/// Shows the menu centred above `centre_x` with its bottom just above `dock_top` (screen
/// pixels), and waits until something is picked (its id) or the menu is dismissed (None).
/// `owner` is the dock's window (for its DPI).
pub fn run(engine: &Rc<Engine>, owner: HWND, entries: Vec<Entry>, centre_x: i32, dock_top: i32) -> Option<usize> {
    if WIN.with(|w| w.borrow().is_none()) {
        let m = create(engine)?;
        WIN.with(|w| *w.borrow_mut() = Some(m));
    }
    DONE.with(|d| d.set(None));
    let s = unsafe { GetDpiForWindow(owner) }.max(96) as f32 / 96.0;
    let hwnd = with(|m| {
        m.s = s;
        m.entries = entries;
        m.unfolded = None;
        m.hover = None;
        m.centre_x = centre_x;
        m.bottom = dock_top - (10.0 * s) as i32;
        m.open = true;
        m.layout();
        m.draw();
        unsafe {
            let _ = KillTimer(m.hwnd, TIMER_HIDE);
        }
        m.animate(true);
        m.hwnd
    })?;
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    hook(true);
    // Wait here, handling messages, until the menu is done.
    let mut msg = MSG::default();
    let picked = loop {
        if let Some(done) = DONE.with(|d| d.take()) {
            break done;
        }
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            // Quitting: let the main loop see it too.
            unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            finish(None);
            break None;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    };
    picked
}

/// Ends the menu: it sinks back into the dock, and `run` returns `picked`.
fn finish(picked: Option<usize>) {
    let h = with(|m| {
        if !m.open {
            return None;
        }
        m.open = false;
        m.animate(false);
        Some(m.hwnd)
    })
    .flatten();
    if let Some(h) = h {
        unsafe {
            SetTimer(h, TIMER_HIDE, SINK_MS + 10, None);
        }
    }
    hook(false);
    if DONE.with(|d| d.get()).is_none() {
        DONE.with(|d| d.set(Some(picked)));
    }
}

fn create(engine: &Rc<Engine>) -> Option<Menu> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockMenu"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
            w!("HarborDockMenu"),
            w!("Menu"),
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
        let ease_out = c.CreateCubicBezierEasingFunction(v2(0.1, 0.9), v2(0.2, 1.0)).ok()?;
        let ease_in = c.CreateCubicBezierEasingFunction(v2(0.7, 0.0), v2(1.0, 0.5)).ok()?;
        let dwrite = gfx.dwrite();
        Some(Menu {
            hwnd,
            gfx,
            panel,
            surface,
            border: None,
            ease_in,
            ease_out,
            dwrite,
            entries: Vec::new(),
            unfolded: None,
            rows: Vec::new(),
            hover: None,
            tracking: false,
            centre_x: 0,
            bottom: 0,
            s: 1.0,
            w: 0.0,
            h: 0.0,
            open: false,
        })
    }
}

impl Menu {
    fn entry(&self, at: (usize, Option<usize>)) -> Option<&Entry> {
        let top = self.entries.get(at.0)?;
        match (top, at.1) {
            (_, None) => Some(top),
            (Entry::Group { entries, .. }, Some(j)) => entries.get(j),
            _ => None,
        }
    }

    fn text_width(&self, txt: &str, weight: DWRITE_FONT_WEIGHT) -> f32 {
        let run = || -> Result<f32> {
            let fmt = unsafe { self.dwrite.CreateTextFormat(w!("Segoe UI Variable Text"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, FONT, w!("en-us"))? };
            let wide: Vec<u16> = txt.encode_utf16().collect();
            let layout = unsafe { self.dwrite.CreateTextLayout(&wide, &fmt, 10_000.0, 100.0)? };
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe { layout.GetMetrics(&mut m)? };
            Ok(m.widthIncludingTrailingWhitespace)
        };
        run().unwrap_or(txt.chars().count() as f32 * 7.0)
    }

    /// Works out the rows, the size, and puts the window in place.
    fn layout(&mut self) {
        let mut rows = Vec::new();
        let mut y = PAD;
        let mut widest: f32 = 0.0;
        for (i, e) in self.entries.iter().enumerate() {
            let h = match e {
                Entry::Separator => SEP_H,
                Entry::Header(_) => HEAD_H,
                Entry::Label(_) => LABEL_H,
                _ => ROW_H,
            };
            rows.push(Row { at: (i, None), top: y, h });
            y += h;
            match e {
                Entry::Item { text, indent, .. } => widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_NORMAL) + if *indent { INDENT } else { 0.0 }),
                Entry::Header(text) => widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_SEMI_BOLD) - GLYPH_W + 12.0),
                Entry::Group { text, entries, .. } => {
                    widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_NORMAL));
                    for sub in entries {
                        if let Entry::Item { text, .. } = sub {
                            widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_NORMAL) + INDENT);
                        }
                    }
                    if self.unfolded == Some(i) {
                        for (j, sub) in entries.iter().enumerate() {
                            let h = if matches!(sub, Entry::Separator) { SEP_H } else { ROW_H };
                            rows.push(Row { at: (i, Some(j)), top: y, h });
                            y += h;
                        }
                    }
                }
                Entry::Label(text) => widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_SEMI_BOLD) - GLYPH_W + 12.0),
                Entry::Separator => {}
            }
        }
        self.rows = rows;
        let w = (INSET * 2.0 + GLYPH_W + widest + TRAIL_W).clamp(MIN_W, MAX_W);
        let h = y + PAD;
        self.w = w;
        self.h = h;
        unsafe {
            let s = self.s;
            let (pw, ph) = ((w * s).round() as i32, (h * s).round() as i32);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromPoint(POINT { x: self.centre_x, y: self.bottom }, MONITOR_DEFAULTTONEAREST), &mut mi);
            let screen = mi.rcMonitor;
            let margin = (8.0 * s) as i32;
            let x = (self.centre_x - pw / 2).clamp(screen.left + margin, screen.right - pw - margin);
            let y = (self.bottom - ph).max(screen.top + margin);
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, pw, ph, SWP_NOACTIVATE);
            let _ = self.surface.Resize(SizeInt32 { Width: pw, Height: ph });
            let c = &self.gfx.compositor;
            let (wf, hf, r) = (pw as f32, ph as f32, RADIUS * s);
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

    fn animate(&self, up: bool) {
        let c = &self.gfx.compositor;
        let by = RISE_BY * self.s;
        let run = || -> Result<()> {
            let (from, to, ease, dur) = if up { (by, 0.0, &self.ease_out, RISE_MS) } else { (0.0, by, &self.ease_in, SINK_MS) };
            let a = c.CreateVector3KeyFrameAnimation()?;
            a.InsertKeyFrame(0.0, v3(0.0, from, 0.0))?;
            a.InsertKeyFrameWithEasingFunction(1.0, v3(0.0, to, 0.0), ease)?;
            a.SetDuration(ms(dur))?;
            self.panel.StartAnimation(&HSTRING::from("Offset"), &a)?;
            let f = c.CreateScalarKeyFrameAnimation()?;
            f.InsertKeyFrame(0.0, if up { 0.0 } else { 1.0 })?;
            f.InsertKeyFrameWithEasingFunction(1.0, if up { 1.0 } else { 0.0 }, ease)?;
            f.SetDuration(ms(dur))?;
            self.panel.StartAnimation(&HSTRING::from("Opacity"), &f)?;
            Ok(())
        };
        let _ = run();
    }

    /// Can this row be hovered and clicked?
    fn active(&self, row: usize) -> bool {
        self.rows.get(row).and_then(|r| self.entry(r.at)).is_some_and(|e| match e {
            Entry::Item { enabled, .. } => *enabled,
            Entry::Group { .. } => true,
            _ => false,
        })
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let (x, y) = (x / self.s, y / self.s);
        if x < INSET || x >= self.w - INSET {
            return None;
        }
        self.rows.iter().position(|r| y >= r.top && y < r.top + r.h).filter(|&i| self.active(i))
    }

    fn draw(&self) {
        let _ = self.paint();
    }

    fn paint(&self) -> Result<()> {
        let s = self.s;
        let (dark, accent) = crate::settings::theme();
        let ink = if dark { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) };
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
                    let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                    let _ = fmt.SetTrimming(&trim, None);
                    let wide: Vec<u16> = txt.encode_utf16().collect();
                    ctx.DrawText(&wide, &fmt, &r, b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    Ok(())
                };
                let ui = w!("Segoe UI Variable Text");
                let icons = w!("Segoe Fluent Icons");
                let accent_brush = ctx.CreateSolidColorBrush(&accent, None)?;
                let on_accent = ctx.CreateSolidColorBrush(&if dark { D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 } } else { D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 } }, None)?;
                let w = self.w;
                for (i, row) in self.rows.iter().enumerate() {
                    let Some(e) = self.entry(row.at) else { continue };
                    let rect = |l: f32, r: f32| D2D_RECT_F { left: l * s, top: row.top * s, right: r * s, bottom: (row.top + row.h) * s };
                    let nested = row.at.1.is_some();
                    if self.hover == Some(i) {
                        let hl = D2D1_ROUNDED_RECT { rect: rect(INSET, w - INSET), radiusX: 4.0 * s, radiusY: 4.0 * s };
                        ctx.FillRoundedRectangle(&hl, &brush(if dark { 0.08 } else { 0.06 })?);
                    }
                    match e {
                        Entry::Separator => {
                            let y = (row.top + row.h / 2.0) * s;
                            ctx.FillRectangle(&D2D_RECT_F { left: 0.0, top: y.floor(), right: w * s, bottom: y.floor() + 1.0 }, &brush(if dark { 0.09 } else { 0.08 })?);
                        }
                        Entry::Header(t) => {
                            text(t, rect(INSET + 12.0, w - INSET - 12.0), 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.95)?.cast()?, ui)?;
                        }
                        Entry::Label(t) => {
                            text(t, D2D_RECT_F { top: (row.top + 4.0) * s, ..rect(INSET + 12.0, w - INSET - 12.0) }, 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.6)?.cast()?, ui)?;
                        }
                        Entry::Item { text: t, glyph, mark, enabled, indent, .. } => {
                            let alpha = if *enabled { 0.92 } else { 0.38 };
                            let shift = if *indent || nested { INDENT } else { 0.0 };
                            if let Some(g) = glyph {
                                text(&g.to_string(), rect(INSET + shift, INSET + shift + GLYPH_W), 14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(alpha * 0.9)?.cast()?, icons)?;
                            }
                            text(t, rect(INSET + shift + GLYPH_W, w - INSET - TRAIL_W + 8.0), FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(alpha)?.cast()?, ui)?;
                            match mark {
                                Mark::Switch(on) => {
                                    // A small toggle switch, like Windows Settings.
                                    let (sw, sh) = (36.0 * s, 18.0 * s);
                                    let cx = (w - INSET - 12.0) * s - sw;
                                    let cy = (row.top + row.h / 2.0) * s - sh / 2.0;
                                    let pill = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: cx, top: cy, right: cx + sw, bottom: cy + sh }, radiusX: sh / 2.0, radiusY: sh / 2.0 };
                                    let knob_r = if *on { 6.0 * s } else { 5.0 * s };
                                    let knob_x = if *on { cx + sw - sh / 2.0 } else { cx + sh / 2.0 };
                                    let knob = D2D1_ELLIPSE { point: D2D_POINT_2F { x: knob_x, y: cy + sh / 2.0 }, radiusX: knob_r, radiusY: knob_r };
                                    if *on {
                                        if *enabled {
                                            ctx.FillRoundedRectangle(&pill, &accent_brush);
                                            ctx.FillEllipse(&knob, &on_accent);
                                        } else {
                                            ctx.FillRoundedRectangle(&pill, &brush(0.25)?);
                                            ctx.FillEllipse(&knob, &brush(0.5)?);
                                        }
                                    } else {
                                        ctx.DrawRoundedRectangle(&pill, &brush(alpha * 0.7)?, 1.0 * s, None);
                                        ctx.FillEllipse(&knob, &brush(alpha * 0.8)?);
                                    }
                                }
                                Mark::Tick(true) => {
                                    text("\u{E73E}", rect(w - INSET - 40.0, w - INSET - 8.0), 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &accent_brush.cast()?, icons)?;
                                }
                                _ => {}
                            }
                        }
                        Entry::Group { text: t, glyph, .. } => {
                            if let Some(g) = glyph {
                                text(&g.to_string(), rect(INSET, INSET + GLYPH_W), 14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.85)?.cast()?, icons)?;
                            }
                            text(t, rect(INSET + GLYPH_W, w - INSET - 40.0), FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.92)?.cast()?, ui)?;
                            let open = self.unfolded == Some(row.at.0);
                            let chevron = if open { "\u{E70E}" } else { "\u{E70D}" };
                            text(chevron, rect(w - INSET - 40.0, w - INSET - 8.0), 10.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.7)?.cast()?, icons)?;
                        }
                    }
                }
                Ok(())
            })();
            interop.EndDraw()?;
            result
        }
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

    /// Clicks (or Enter on) a row: an item's id, or a group unfolds / folds.
    fn press(&mut self, row: usize) -> Option<usize> {
        let at = self.rows.get(row)?.at;
        match self.entry(at)? {
            Entry::Item { id, enabled: true, .. } => Some(*id),
            Entry::Group { .. } => {
                self.unfolded = if self.unfolded == Some(at.0) { None } else { Some(at.0) };
                self.layout();
                self.hover = self.rows.iter().position(|r| r.at == at);
                self.draw();
                None
            }
            _ => None,
        }
    }

    /// Up/down arrows move the highlight between rows that can be clicked.
    fn step(&mut self, by: isize) {
        let n = self.rows.len() as isize;
        if n == 0 {
            return;
        }
        let mut i = self.hover.map(|h| h as isize).unwrap_or(if by > 0 { -1 } else { n });
        for _ in 0..n {
            i = (i + by).rem_euclid(n);
            if self.active(i as usize) {
                self.hover = Some(i as usize);
                self.draw();
                return;
            }
        }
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
                with(|m| m.on_move(x, y));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with(|m| {
                    m.tracking = false;
                    m.hover = None;
                    m.draw();
                });
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let (x, y) = xy(lp);
                if let Some(Some(id)) = with(|m| m.hit(x, y).and_then(|r| m.press(r))) {
                    finish(Some(id));
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_HIDE => {
                let _ = KillTimer(hwnd, TIMER_HIDE);
                if !with(|m| m.open).unwrap_or(false) {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    finish(None);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_ESCAPE => finish(None),
                    VK_UP => {
                        with(|m| m.step(-1));
                    }
                    VK_DOWN => {
                        with(|m| m.step(1));
                    }
                    VK_RETURN | VK_SPACE | VK_RIGHT | VK_LEFT => {
                        if let Some(Some(id)) = with(|m| m.hover.and_then(|r| m.press(r))) {
                            finish(Some(id));
                        }
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                finish(None);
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

/// A press anywhere outside the menu dismisses it.
unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
            let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
            let mine = WIN.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|m| m.hwnd)));
            if let Some(h) = mine {
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                let inside = pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
                if !inside {
                    SetTimer(None, 0, 1, Some(dismiss_soon));
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

unsafe extern "system" fn dismiss_soon(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    finish(None);
}
