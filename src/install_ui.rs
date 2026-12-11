//! The installer's window: one small page in the style of the setup screen (a Mica window, a
//! picture of the dock, an accent button), for installing, updating and uninstalling. It runs on
//! its own thread with its own drawing engine, before the dock itself starts (or instead of it),
//! and does the work on another thread while a progress bar runs.

use crate::gfx::{Engine, Gfx, v2};
use crate::settings::{Pal, apply_window_theme, inside, palette, rect, rgba, theme};
use crate::setup::{Fonts, Painter, make_fonts, on_accent};
use std::cell::RefCell;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Graphics::SizeInt32;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const WM_APP_FRAME: u32 = WM_APP + 60;
/// The work finished (its result is in `Win::outcome`).
const WM_APP_DONE: u32 = WM_APP + 61;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_DONE: usize = 1;
/// The least time the progress shows.
const MIN_WORKING_MS: u32 = 1200;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Install,
    Update,
    Uninstall,
}

/// How it ended.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Choice {
    /// The work was done.
    Done,
    /// "Just run it": run this copy without installing.
    JustRun,
    /// Cancelled, or closed.
    Cancel,
    /// The work failed (the user has seen why).
    Failed,
}

/// The work: gets whether to delete the settings too (uninstall), returns why it failed.
pub type Job = Box<dyn FnOnce(bool) -> std::result::Result<(), String> + Send>;

#[derive(Clone, PartialEq)]
enum View {
    Ask,
    Working,
    Finished,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Primary,
    Secondary,
    Tertiary,
    Check,
}

struct Win {
    hwnd: HWND,
    _gfx: Gfx,
    surface: CompositionDrawingSurface,
    _sprite: SpriteVisual,
    dwrite: IDWriteFactory,
    fonts: Option<Fonts>,
    check_font: Option<IDWriteTextFormat>,
    kind: Kind,
    version: String,
    view: View,
    delete_settings: bool,
    job: Option<Job>,
    outcome: Arc<Mutex<Option<std::result::Result<(), String>>>>,
    choice: Choice,
    started: Instant,
    hover: Option<Target>,
    /// What the keyboard is on (Tab moves it), and whether to show it (only once Tab is used).
    focus: Target,
    focus_shown: bool,
    pressed: Option<Target>,
    hits: RefCell<Vec<(D2D_RECT_F, Target)>>,
    w: f32,
    h: f32,
    s: f32,
    dark: bool,
    accent: D2D1_COLOR_F,
    frames: crate::frames::FrameClock,
    tracking: bool,
}

thread_local! {
    static WIN: RefCell<Option<Win>> = const { RefCell::new(None) };
    /// Keeps the engine alive while the window is open.
    static ENGINE: RefCell<Option<std::rc::Rc<Engine>>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    WIN.with(|w| {
        let mut b = w.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

/// Shows the window and, when the user goes ahead, runs `job`. None if the window couldn't be
/// shown at all (then the caller asks with plain message boxes instead).
pub fn run(kind: Kind, job: Job) -> Option<Choice> {
    std::thread::spawn(move || ui_thread(kind, job)).join().ok().flatten()
}

fn ui_thread(kind: Kind, job: Job) -> Option<Choice> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let engine = Engine::new().ok()?;
        let win = create(&engine, kind, job)?;
        let hwnd = win.hwnd;
        ENGINE.with(|e| *e.borrow_mut() = Some(engine));
        WIN.with(|w| *w.borrow_mut() = Some(win));
        with(|w| {
            w.resize();
            w.paint_now();
        });
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let choice = LAST_CHOICE.with(|c| c.get());
        ENGINE.with(|e| e.borrow_mut().take());
        Some(choice)
    }
}

thread_local! {
    static LAST_CHOICE: std::cell::Cell<Choice> = const { std::cell::Cell::new(Choice::Cancel) };
}

fn create(engine: &std::rc::Rc<Engine>, kind: Kind, job: Job) -> Option<Win> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockInstaller"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(HINSTANCE(instance.0), PCWSTR(1 as *const u16)).unwrap_or_default(),
            ..Default::default()
        });
        let dpi = GetDpiForSystem() as f32 / 96.0;
        let mut wa = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let (w, h) = (((600.0 * dpi) as i32).min(wa.right - wa.left), ((560.0 * dpi) as i32).min(wa.bottom - wa.top));
        let title = match kind {
            Kind::Install => w!("Install Not Another Dock"),
            Kind::Update => w!("Update Not Another Dock"),
            Kind::Uninstall => w!("Uninstall Not Another Dock"),
        };
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            w!("HarborDockInstaller"),
            title,
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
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
        let mica = DWMSBT_MAINWINDOW;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &mica as *const _ as *const _, 4);
        let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 });
        let fail = |hwnd: HWND| {
            let _ = DestroyWindow(hwnd);
            None
        };
        let Ok(gfx) = Gfx::new(engine, hwnd) else { return fail(hwnd) };
        let Ok(surface) = gfx.new_surface(1.0, 1.0) else { return fail(hwnd) };
        let Ok(brush) = gfx.compositor.CreateSurfaceBrushWithSurface(&surface) else { return fail(hwnd) };
        let _ = brush.SetStretch(CompositionStretch::None);
        let _ = brush.SetHorizontalAlignmentRatio(0.0);
        let _ = brush.SetVerticalAlignmentRatio(0.0);
        let Ok(sprite) = gfx.compositor.CreateSpriteVisual() else { return fail(hwnd) };
        let _ = sprite.SetBrush(&brush);
        let _ = sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0));
        if gfx.root.Children().and_then(|c| c.InsertAtTop(&sprite)).is_err() {
            return fail(hwnd);
        }
        let dwrite = gfx.dwrite();
        Some(Win {
            hwnd,
            _gfx: gfx,
            surface,
            _sprite: sprite,
            dwrite,
            fonts: None,
            check_font: None,
            kind,
            version: env!("CARGO_PKG_VERSION").to_string(),
            view: View::Ask,
            delete_settings: false,
            job: Some(job),
            outcome: Arc::new(Mutex::new(None)),
            choice: Choice::Cancel,
            started: Instant::now(),
            hover: None,
            focus: Target::Primary,
            focus_shown: false,
            pressed: None,
            hits: RefCell::new(Vec::new()),
            w: 0.0,
            h: 0.0,
            s: dpi,
            dark,
            accent,
            frames: crate::frames::FrameClock::new(),
            tracking: false,
        })
    }
}

impl Win {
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
        self.fonts = Some(make_fonts(&self.dwrite, self.s)?);
        self.check_font = Some(unsafe {
            self.dwrite.CreateTextFormat(w!("Segoe Fluent Icons"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 12.0 * self.s, w!("en-us"))?
        });
        Ok(())
    }

    fn hit(&self, x: f32, y: f32) -> Option<Target> {
        self.hits.borrow().iter().rev().find(|(r, _)| inside(r, x, y)).map(|(_, t)| *t)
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
            self.paint_now();
        }
    }

    fn on_leave(&mut self) {
        self.tracking = false;
        if self.hover.is_some() {
            self.hover = None;
            self.paint_now();
        }
    }

    /// Tab: the focus moves to the next thing on the page (left to right), or back with Shift.
    fn move_focus(&mut self, back: bool) {
        const ORDER: [Target; 4] = [Target::Check, Target::Tertiary, Target::Secondary, Target::Primary];
        let here: Vec<Target> = ORDER.into_iter().filter(|t| self.hits.borrow().iter().any(|(_, h)| h == t)).collect();
        if here.is_empty() {
            return;
        }
        let i = here.iter().position(|t| *t == self.focus);
        let next = match (i, self.focus_shown) {
            (Some(i), true) if back => (i + here.len() - 1) % here.len(),
            (Some(i), true) => (i + 1) % here.len(),
            // The first Tab shows where the focus is.
            (Some(i), false) => i,
            (None, _) => here.len() - 1,
        };
        self.focus = here[next];
        self.focus_shown = true;
    }

    /// What a click (or key) on `t` does. True: close the window.
    fn activate(&mut self, t: Target) -> bool {
        match (&self.view, t) {
            (View::Ask, Target::Primary) => {
                self.start_work();
                false
            }
            (View::Ask, Target::Secondary) if self.kind != Kind::Uninstall => {
                self.choice = Choice::JustRun;
                true
            }
            (View::Ask, Target::Secondary | Target::Tertiary) => {
                self.choice = Choice::Cancel;
                true
            }
            (View::Ask, Target::Check) => {
                self.delete_settings = !self.delete_settings;
                false
            }
            (View::Finished, Target::Primary) => {
                self.choice = Choice::Done;
                true
            }
            (View::Failed(_), Target::Primary) => {
                self.choice = Choice::Failed;
                true
            }
            _ => false,
        }
    }

    fn start_work(&mut self) {
        let Some(job) = self.job.take() else { return };
        self.view = View::Working;
        self.focus = Target::Primary;
        self.hover = None;
        self.pressed = None;
        self.started = Instant::now();
        let outcome = self.outcome.clone();
        let delete = self.delete_settings;
        let h = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(delete))).unwrap_or_else(|_| Err("Something went wrong.".into()));
            if let Ok(mut o) = outcome.lock() {
                *o = Some(r);
            }
            unsafe {
                let _ = PostMessageW(HWND(h as *mut _), WM_APP_DONE, WPARAM(0), LPARAM(0));
            }
            // This thread holds the "one installer at a time" lock (see `install::one_at_a_time`):
            // it stays until the program ends, so the lock does too.
            loop {
                std::thread::park();
            }
        });
        self.frames.start(self.hwnd, WM_APP_FRAME);
    }

    /// The work finished. True: close the window (installed or updated: the dock takes over).
    fn on_done(&mut self) -> bool {
        self.frames.stop();
        self.focus = Target::Primary;
        let r = self.outcome.lock().ok().and_then(|mut o| o.take()).unwrap_or(Err("Something went wrong.".into()));
        match r {
            Ok(()) if self.kind == Kind::Uninstall => {
                self.view = View::Finished;
                false
            }
            Ok(()) => {
                self.choice = Choice::Done;
                true
            }
            Err(e) => {
                self.view = View::Failed(e);
                false
            }
        }
    }

    fn paint_now(&mut self) {
        if self.ensure_fonts().is_ok() {
            let _ = self.paint();
        }
    }

    fn texts(&self) -> (String, String) {
        let v = &self.version;
        let (title, sub) = match (&self.view, self.kind) {
            (View::Ask, Kind::Install) => (
                "Install Not Another Dock".to_string(),
                "A macOS-style dock for Windows 11. It installs just for you, with no admin needed, and you can uninstall it any time from Settings > Apps.".to_string(),
            ),
            (View::Ask, Kind::Update) => (
                format!("Update to version {v}"),
                "Not Another Dock is already installed. This puts the new version in its place and starts it again. Your settings stay as they are.".to_string(),
            ),
            (View::Ask, Kind::Uninstall) => (
                "Uninstall Not Another Dock".to_string(),
                "This removes Not Another Dock from this PC and brings back the Windows taskbar.".to_string(),
            ),
            (View::Working, Kind::Install) => ("Installing\u{2026}".to_string(), "This only takes a moment.".to_string()),
            (View::Working, Kind::Update) => ("Updating\u{2026}".to_string(), "Not Another Dock closes for a moment and starts again.".to_string()),
            (View::Working, Kind::Uninstall) => ("Uninstalling\u{2026}".to_string(), "This only takes a moment.".to_string()),
            (View::Finished, _) => ("Not Another Dock is uninstalled".to_string(), "Thanks for trying it. The Windows taskbar is back.".to_string()),
            (View::Failed(e), Kind::Uninstall) => ("Couldn't uninstall Not Another Dock".to_string(), e.clone()),
            (View::Failed(e), _) => ("Couldn't install Not Another Dock".to_string(), e.clone()),
        };
        (title, sub)
    }

    fn paint(&self) -> Result<()> {
        let s = self.s;
        let pal: Pal = palette(self.dark, self.accent);
        let Some(f) = self.fonts.as_ref() else { return Ok(()) };
        let Some(check_font) = self.check_font.as_ref() else { return Ok(()) };
        let mut hits = Vec::new();
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
            ctx.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
            let result = (|| -> Result<()> {
                let p = Painter { ctx: &ctx, s, pal: &pal, f, dwrite: &self.dwrite };
                let (w, h) = (self.w, self.h);
                let foot_h = 80.0 * s;
                let (left, right) = (40.0 * s, w - 40.0 * s);

                // Caption, title and what it's about.
                let caption = format!("NOT ANOTHER DOCK {}", self.version);
                p.text(&caption, &f.step, rect(left, 28.0 * s, right, 46.0 * s), pal.accent, 1.0, false)?;
                let (title, sub) = self.texts();
                p.text(&title, &f.title, rect(left, 48.0 * s, right, 92.0 * s), pal.text, 1.0, false)?;
                let sub_h = p.measure(&sub, &f.body, right - left);
                p.text(&sub, &f.body, rect(left, 96.0 * s, right, 96.0 * s + sub_h + 4.0), pal.text2, 1.0, false)?;
                let top = (96.0 * s + sub_h + 22.0 * s).round();
                let mut bottom = h - foot_h - 24.0 * s;

                // The "also delete my settings" card, when uninstalling.
                if self.kind == Kind::Uninstall && self.view == View::Ask {
                    let card = rect(left, bottom - 68.0 * s, right, bottom);
                    let hovered = self.hover == Some(Target::Check);
                    p.fill_rr(card, 4.0 * s, if hovered { pal.ctl_hover } else { pal.card }, 1.0)?;
                    p.stroke_rr(card, 4.0 * s, pal.card_stroke, 1.0, s.max(1.0).round())?;
                    let cy = (card.top + card.bottom) / 2.0;
                    let bx = rect(card.left + 18.0 * s, cy - 10.0 * s, card.left + 38.0 * s, cy + 10.0 * s);
                    if self.delete_settings {
                        p.fill_rr(bx, 4.0 * s, pal.accent, 1.0)?;
                        p.text_c("\u{E73E}", check_font, bx, on_accent(self.dark), 1.0)?;
                    } else {
                        if hovered {
                            p.fill_rr(bx, 4.0 * s, pal.subtle, 1.0)?;
                        }
                        p.stroke_rr(bx, 4.0 * s, pal.strong, 1.0, s.max(1.0).round())?;
                    }
                    let tx = card.left + 54.0 * s;
                    p.text("Also delete my settings", &f.body, rect(tx, card.top + 14.0 * s, card.right - 16.0 * s, card.top + 34.0 * s), pal.text, 1.0, false)?;
                    p.text(
                        "Your look, pinned apps and other choices. Leave this off to keep them for next time.",
                        &f.caption,
                        rect(tx, card.top + 34.0 * s, card.right - 16.0 * s, card.bottom - 6.0 * s),
                        pal.text2,
                        1.0,
                        false,
                    )?;
                    hits.push((card, Target::Check));
                    bottom = card.top - 16.0 * s;
                }

                // A picture of the dock.
                if bottom - top > 60.0 * s {
                    let hero = rect(left, top, right, bottom.min(top + 240.0 * s));
                    let fade = if self.view == View::Finished { 0.45 } else { 1.0 };
                    p.scene(hero, "liquid", self.dark, 1.5, fade)?;
                }

                // The footer: buttons, or the progress bar while working.
                let foot = rect(0.0, h - foot_h, w, h + 8.0 * s);
                p.fill_rr(foot, 0.0, pal.layer, 1.0)?;
                p.fill_rr(rect(0.0, foot.top, w, foot.top + s.max(1.0).round()), 0.0, pal.layer_stroke, 1.0)?;
                let cy = foot.top + foot_h / 2.0;
                let bh = 32.0 * s;
                if self.view == View::Working {
                    // WinUI's indeterminate progress bar: an accent dash running along a track.
                    let track = rect(left, cy - 1.5 * s, right, cy + 1.5 * s);
                    p.fill_rr(rect(left, cy - 0.5 * s, right, cy + 0.5 * s), 0.5 * s, pal.strong, 0.5)?;
                    let t = (self.started.elapsed().as_secs_f32() / 1.6).fract();
                    let span = track.right - track.left;
                    let dash = span * 0.36;
                    let x0 = (track.left - dash + t * (span + dash)).max(track.left);
                    let x1 = (track.left + t * (span + dash)).min(track.right);
                    if x1 > x0 {
                        p.fill_rr(rect(x0, track.top, x1, track.bottom), 1.5 * s, pal.accent, 1.0)?;
                    }
                } else {
                    let primary_label = match (&self.view, self.kind) {
                        (View::Ask, Kind::Install) => "Install",
                        (View::Ask, Kind::Update) => "Update",
                        (View::Ask, Kind::Uninstall) => "Uninstall",
                        _ => "Close",
                    };
                    let primary = rect(right - 130.0 * s, cy - bh / 2.0, right, cy + bh / 2.0);
                    p.accent_button(primary, primary_label, self.hover == Some(Target::Primary), self.pressed == Some(Target::Primary), self.dark)?;
                    hits.push((primary, Target::Primary));
                    if self.view == View::Ask {
                        let secondary_label = if self.kind == Kind::Uninstall { "Cancel" } else { "Just run it" };
                        let secondary = rect(primary.left - 8.0 * s - 120.0 * s, primary.top, primary.left - 8.0 * s, primary.bottom);
                        p.button(secondary, secondary_label, self.hover == Some(Target::Secondary), self.pressed == Some(Target::Secondary), false)?;
                        hits.push((secondary, Target::Secondary));
                        if self.kind != Kind::Uninstall {
                            let cancel = rect(left - 12.0 * s, primary.top, left - 12.0 * s + 90.0 * s, primary.bottom);
                            p.button(cancel, "Cancel", self.hover == Some(Target::Tertiary), self.pressed == Some(Target::Tertiary), true)?;
                            hits.push((cancel, Target::Tertiary));
                        }
                    }
                }
                // The keyboard focus, once Tab has been used: WinUI's two-line outline.
                if self.focus_shown {
                    if let Some((r, _)) = hits.iter().find(|(_, t)| *t == self.focus) {
                        let o = 3.0 * s;
                        let ring = rect(r.left - o, r.top - o, r.right + o, r.bottom + o);
                        p.stroke_rr(ring, 7.0 * s, pal.text, 1.0, 2.0 * s)?;
                    }
                }
                Ok(())
            })();
            drawing.end()?;
            *self.hits.borrow_mut() = hits;
            result
        }
    }
}

fn xy(lp: LPARAM) -> (f32, f32) {
    ((lp.0 & 0xFFFF) as i16 as f32, ((lp.0 >> 16) & 0xFFFF) as i16 as f32)
}

fn close(hwnd: HWND) {
    if let Some(c) = with(|w| w.choice) {
        LAST_CHOICE.with(|l| l.set(c));
    }
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                with(|w| {
                    w.resize();
                    w.paint_now();
                });
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let (x, y) = xy(lp);
                with(|w| w.on_move(x, y));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with(|w| w.on_leave());
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = xy(lp);
                with(|w| {
                    w.pressed = w.hit(x, y);
                    w.paint_now();
                });
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = xy(lp);
                let shut = with(|w| {
                    let pressed = w.pressed.take();
                    let shut = match pressed {
                        Some(t) if Some(t) == w.hit(x, y) => w.activate(t),
                        _ => false,
                    };
                    w.paint_now();
                    shut
                });
                if shut == Some(true) {
                    close(hwnd);
                }
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                if vk == VK_TAB.0 {
                    let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    with(|w| {
                        w.move_focus(back);
                        w.paint_now();
                    });
                    return LRESULT(0);
                }
                // A key held down acts once, not again on each repeat.
                if (lp.0 >> 30) & 1 == 1 {
                    return LRESULT(0);
                }
                // Enter and Space act on what has the focus, once Tab has shown it.
                let focused = with(|w| w.focus_shown.then_some(w.focus)).flatten();
                let target = if vk == VK_RETURN.0 {
                    Some(focused.unwrap_or(Target::Primary))
                } else if vk == VK_ESCAPE.0 {
                    with(|w| match w.view {
                        View::Ask => Some(if w.kind == Kind::Uninstall { Target::Secondary } else { Target::Tertiary }),
                        View::Finished | View::Failed(_) => Some(Target::Primary),
                        View::Working => None,
                    })
                    .flatten()
                } else if vk == VK_SPACE.0 {
                    focused.or(with(|w| (w.kind == Kind::Uninstall).then_some(Target::Check)).flatten())
                } else {
                    None
                };
                if let Some(t) = target {
                    let shut = with(|w| {
                        let shut = w.activate(t);
                        w.paint_now();
                        shut
                    });
                    if shut == Some(true) {
                        close(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_APP_FRAME => {
                with(|w| {
                    if w.frames.arrived(hwnd, WM_APP_FRAME, wp.0) {
                        w.paint_now();
                    }
                });
                LRESULT(0)
            }
            WM_APP_DONE => {
                // Not just a flash: the progress shows for a moment even when the work is quick.
                let left = with(|w| MIN_WORKING_MS.saturating_sub(w.started.elapsed().as_millis() as u32)).unwrap_or(0);
                if left > 0 {
                    SetTimer(hwnd, TIMER_DONE, left, None);
                    return LRESULT(0);
                }
                let shut = with(|w| {
                    let shut = w.on_done();
                    w.paint_now();
                    shut
                });
                if shut == Some(true) {
                    close(hwnd);
                }
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_DONE => {
                let _ = KillTimer(hwnd, TIMER_DONE);
                let _ = PostMessageW(hwnd, WM_APP_DONE, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
                with(|w| {
                    let (dark, accent) = theme();
                    w.dark = dark;
                    w.accent = accent;
                    apply_window_theme(hwnd, dark);
                    w.paint_now();
                });
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                LRESULT(0)
            }
            WM_CLOSE => {
                // Not while the work runs; otherwise like Cancel (or Close, once it's done).
                let shut = with(|w| match w.view {
                    View::Working => false,
                    View::Finished => {
                        w.choice = Choice::Done;
                        true
                    }
                    View::Failed(_) => {
                        w.choice = Choice::Failed;
                        true
                    }
                    View::Ask => {
                        w.choice = Choice::Cancel;
                        true
                    }
                });
                if shut != Some(false) {
                    close(hwnd);
                }
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_DESTROY => {
                let old = WIN.with(|w| w.try_borrow_mut().ok().and_then(|mut w| w.take()));
                if let Some(old) = &old {
                    old.frames.stop();
                }
                drop(old);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
