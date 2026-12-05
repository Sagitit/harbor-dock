//! The tray overflow: the small acrylic panel above the dock's "^" button with the tray icons
//! Windows doesn't show next to the clock, like the taskbar's "Show hidden icons".

use crate::gfx::{Engine, Gfx, v2};
use std::cell::{Cell, RefCell};
use std::mem::ManuallyDrop;
use std::rc::Rc;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Graphics::SizeInt32;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::UI::Color;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const CELL: f32 = 40.0;
const PAD: f32 = 8.0;
const TIP_H: f32 = 30.0;
const MAX_COLS: usize = 5;
const WM_MOUSELEAVE: u32 = 0x02A3;

struct Overflow {
    hwnd: HWND,
    _gfx: Gfx,
    surface: CompositionDrawingSurface,
    _sprite: SpriteVisual,
    dwrite: IDWriteFactory,
    icons: Vec<crate::tray::Shown>,
    hover: Option<usize>,
    pressed: Option<usize>,
    /// The "^" button on screen: clicks there belong to it (it toggles the panel).
    zone: RECT,
    dock_top: i32,
    s: f32,
    cols: usize,
    tracking: bool,
    /// Where the left button went down (window pixels).
    down: Option<(f32, f32)>,
    /// The icon being dragged out (to show it next to the clock).
    dragging: Option<String>,
}

thread_local! {
    static WIN: RefCell<Option<Overflow>> = const { RefCell::new(None) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
}

fn with<R>(f: impl FnOnce(&mut Overflow) -> R) -> Option<R> {
    WIN.with(|w| {
        let mut b = w.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

pub fn is_open() -> bool {
    WIN.with(|w| w.try_borrow().ok().is_some_and(|w| w.as_ref().is_some_and(|o| unsafe { IsWindowVisible(o.hwnd) }.as_bool())))
}

/// The "^" button was clicked.
pub fn toggle(engine: &Rc<Engine>, zone: RECT, dock_top: i32) {
    if is_open() {
        close();
    } else {
        open(engine, zone, dock_top);
    }
}

/// The tray icons changed: show the new set if the panel is open.
pub fn refresh() {
    if is_open() {
        with(|o| {
            o.icons = hidden_icons();
            if o.icons.is_empty() {
                unsafe {
                    let _ = PostMessageW(o.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return;
            }
            o.layout();
            o.draw();
        });
    }
}

fn hidden_icons() -> Vec<crate::tray::Shown> {
    crate::tray::visible().into_iter().filter(|t| !t.promoted).collect()
}

pub fn close() {
    let h = WIN.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|o| o.hwnd)));
    if let Some(h) = h {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
    hook(false);
    // The dock redraws its arrow.
    crate::tray::changed();
}

fn open(engine: &Rc<Engine>, zone: RECT, dock_top: i32) {
    let icons = hidden_icons();
    if icons.is_empty() {
        return;
    }
    if WIN.with(|w| w.borrow().is_none()) {
        let Some(o) = create(engine) else { return };
        WIN.with(|w| *w.borrow_mut() = Some(o));
    }
    let hwnd = with(|o| {
        o.icons = icons;
        o.zone = zone;
        o.dock_top = dock_top;
        o.hover = None;
        o.pressed = None;
        o.layout();
        o.draw();
        o.hwnd
    });
    let Some(hwnd) = hwnd else { return };
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        // With the keyboard it can close itself when you click elsewhere or press Esc.
        let _ = SetForegroundWindow(hwnd);
    }
    hook(true);
    crate::tray::changed();
}

fn create(engine: &Rc<Engine>) -> Option<Overflow> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockTrayOverflow"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
            w!("HarborDockTrayOverflow"),
            w!("Hidden icons"),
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
        // Rounded corners and a soft shadow from Windows; the glass itself is the dock's
        // (blurred desktop + tint + hairline border), so it stays acrylic even without focus.
        let (dark, _) = crate::settings::theme();
        let v = BOOL(dark as i32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const _ as *const _, 4);
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, 4);
        let gfx = Gfx::new(engine, hwnd).ok()?;
        let c = &gfx.compositor;
        if let Ok(backdrop) = c.CreateHostBackdropBrush() {
            let blur = c.CreateSpriteVisual().ok()?;
            let _ = blur.SetBrush(&backdrop);
            let _ = blur.SetRelativeSizeAdjustment(v2(1.0, 1.0));
            gfx.root.Children().ok()?.InsertAtTop(&blur).ok()?;
        }
        let tint = if dark { Color { A: 150, R: 32, G: 32, B: 32 } } else { Color { A: 150, R: 243, G: 243, B: 243 } };
        let fill = c.CreateSpriteVisual().ok()?;
        let _ = fill.SetBrush(&c.CreateColorBrushWithColor(tint).ok()?);
        let _ = fill.SetRelativeSizeAdjustment(v2(1.0, 1.0));
        gfx.root.Children().ok()?.InsertAtTop(&fill).ok()?;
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
        Some(Overflow {
            hwnd,
            _gfx: gfx,
            surface,
            _sprite: sprite,
            dwrite,
            icons: Vec::new(),
            hover: None,
            pressed: None,
            zone: RECT::default(),
            dock_top: 0,
            s: 1.0,
            cols: 1,
            tracking: false,
            down: None,
            dragging: None,
        })
    }
}

impl Overflow {
    /// Sizes the panel for its icons and puts it centred above the "^" button.
    fn layout(&mut self) {
        unsafe {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(MonitorFromRect(&self.zone, MONITOR_DEFAULTTONEAREST), &mut mi);
            let screen = mi.rcMonitor;
            // Scale of the display the dock is on (the window may still be on another one).
            let probe = WindowFromPoint(POINT { x: (self.zone.left + self.zone.right) / 2, y: (self.zone.top + self.zone.bottom) / 2 });
            self.s = GetDpiForWindow(probe).max(96) as f32 / 96.0;
            let s = self.s;
            let n = self.icons.len().max(1);
            self.cols = n.min(MAX_COLS);
            let rows = n.div_ceil(self.cols);
            let w = ((PAD * 2.0 + CELL * self.cols as f32) * s).max(170.0 * s).round() as i32;
            let h = ((PAD * 2.0 + CELL * rows as f32 + TIP_H) * s).round() as i32;
            let centre = (self.zone.left + self.zone.right) / 2;
            let x = (centre - w / 2).clamp(screen.left + 4, screen.right - w - 4);
            let y = self.dock_top - (10.0 * s) as i32 - h;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
            let _ = self.surface.Resize(SizeInt32 { Width: w, Height: h });
        }
    }

    fn grid_left(&self, w: f32) -> f32 {
        (w - CELL * self.s * self.cols as f32) / 2.0
    }

    fn cell_rect(&self, i: usize, w: f32) -> D2D_RECT_F {
        let s = self.s;
        let (col, row) = (i % self.cols, i / self.cols);
        let l = self.grid_left(w) + col as f32 * CELL * s;
        let t = PAD * s + row as f32 * CELL * s;
        D2D_RECT_F { left: l, top: t, right: l + CELL * s, bottom: t + CELL * s }
    }

    fn size(&self) -> (f32, f32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        ((rc.right - rc.left) as f32, (rc.bottom - rc.top) as f32)
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let (w, _) = self.size();
        (0..self.icons.len()).find(|&i| {
            let r = self.cell_rect(i, w);
            x >= r.left && x < r.right && y >= r.top && y < r.bottom
        })
    }

    fn draw(&self) {
        let _ = self.paint();
    }

    fn paint(&self) -> Result<()> {
        let (w, h) = self.size();
        let s = self.s;
        let (dark, _) = crate::settings::theme();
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
                if let Some(i) = self.hover {
                    let r = self.cell_rect(i, w);
                    let a = if self.pressed == Some(i) { if dark { 0.04 } else { 0.024 } } else if dark { 0.08 } else { 0.05 };
                    let inset = 2.0 * s;
                    ctx.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: r.left + inset, top: r.top + inset, right: r.right - inset, bottom: r.bottom - inset }, radiusX: 4.0 * s, radiusY: 4.0 * s },
                        &brush(a)?,
                    );
                }
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    colorContext: ManuallyDrop::new(None),
                };
                let icon = 20.0 * s;
                for (i, t) in self.icons.iter().enumerate() {
                    let Some(img) = t.image.as_deref() else { continue };
                    let (px, iw, ih) = img;
                    let Ok(bmp) = ctx.CreateBitmap(D2D_SIZE_U { width: *iw, height: *ih }, Some(px.as_ptr() as *const _), iw * 4, &props) else { continue };
                    let r = self.cell_rect(i, w);
                    let (x, y) = ((r.left + r.right - icon) / 2.0, (r.top + r.bottom - icon) / 2.0);
                    ctx.DrawBitmap(&bmp, Some(&D2D_RECT_F { left: x, top: y, right: x + icon, bottom: y + icon }), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                }
                // The hovered icon's name (what the taskbar shows as a tooltip).
                let tip = self.hover.and_then(|i| self.icons.get(i)).map(|t| t.tip.lines().next().unwrap_or("").trim().to_string());
                let (text, alpha) = match tip {
                    Some(t) if !t.is_empty() => (t, 0.95),
                    _ => ("Hidden icons".to_string(), 0.6),
                };
                let fmt = self.dwrite.CreateTextFormat(w!("Segoe UI Variable Text"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 12.0 * s, w!("en-us"))?;
                fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                let _ = fmt.SetTrimming(&trim, None);
                let wide: Vec<u16> = text.encode_utf16().collect();
                ctx.DrawText(&wide, &fmt, &D2D_RECT_F { left: 8.0 * s, top: h - (TIP_H + PAD / 2.0) * s, right: w - 8.0 * s, bottom: h - PAD / 2.0 * s }, &brush(alpha)?, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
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
            if let Some(t) = h.and_then(|i| self.icons.get(i)) {
                crate::tray::click(&t.key, crate::tray::Click::Hover, self.cell_screen(h.unwrap_or(0)));
            }
            self.draw();
        }
    }

    fn cell_screen(&self, i: usize) -> POINT {
        let (w, _) = self.size();
        let r = self.cell_rect(i, w);
        let mut p = POINT { x: ((r.left + r.right) / 2.0) as i32, y: ((r.top + r.bottom) / 2.0) as i32 };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(self.hwnd, &mut p);
        }
        p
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
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                with(|o| {
                    if o.dragging.is_some() {
                        crate::ghost::move_to(pt);
                        return;
                    }
                    // Pulled an icon far enough: it's a drag (drop it on the dock to show it there).
                    if let (Some((dx, dy)), Some(i)) = (o.down, o.pressed) {
                        if (x - dx).hypot(y - dy) > 5.0 * o.s {
                            if let Some(t) = o.icons.get(i) {
                                if let Some(img) = t.image.as_deref() {
                                    crate::ghost::show(img, pt);
                                }
                                o.dragging = Some(t.key.clone());
                                o.hover = None;
                                o.draw();
                                return;
                            }
                        }
                    }
                    o.on_move(x, y)
                });
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with(|o| {
                    o.tracking = false;
                    if o.down.is_none() {
                        o.hover = None;
                        o.pressed = None;
                        o.draw();
                    }
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let (x, y) = xy(lp);
                with(|o| {
                    o.pressed = o.hit(x, y);
                    if msg == WM_LBUTTONDOWN && o.pressed.is_some() {
                        o.down = Some((x, y));
                        let _ = SetCapture(hwnd);
                    }
                    o.draw();
                });
                LRESULT(0)
            }
            WM_LBUTTONUP if with(|o| o.dragging.is_some()) == Some(true) => {
                let _ = ReleaseCapture();
                crate::ghost::hide();
                let key = with(|o| {
                    o.down = None;
                    o.pressed = None;
                    o.dragging.take()
                })
                .flatten();
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                let outside = pt.x < r.left || pt.x >= r.right || pt.y < r.top || pt.y >= r.bottom;
                if let (Some(key), true) = (key, outside) {
                    crate::tray::set_promoted(&key, true);
                } else {
                    with(|o| o.draw());
                }
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                if msg == WM_LBUTTONUP {
                    let _ = ReleaseCapture();
                    with(|o| o.down = None);
                }
                let (x, y) = xy(lp);
                // Close first, so the app's window or menu that opens next gets the front.
                let target = with(|o| {
                    let hit = o.hit(x, y).filter(|&i| o.pressed == Some(i));
                    o.pressed = None;
                    hit.and_then(|i| o.icons.get(i).map(|t| (t.key.clone(), o.cell_screen(i))))
                })
                .flatten();
                if let Some((key, at)) = target {
                    close();
                    let kind = if msg == WM_RBUTTONUP { crate::tray::Click::Right } else { crate::tray::Click::Left };
                    crate::tray::click(&key, kind, at);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                // Another window came to the front: like any flyout, go away.
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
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

/// In case the panel couldn't take the keyboard: a press outside it (and outside "^") closes it.
unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
            let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
            let mine = WIN.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|o| (o.hwnd, o.zone))));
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
