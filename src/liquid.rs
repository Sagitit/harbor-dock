//! Liquid glass: a live, sharp copy of the screen behind the dock, for glass that bends what's
//! behind it the way thick glass does.
//!
//! Windows only hands apps an already-blurred view of what's behind them, which can't be
//! bent convincingly. So with liquid glass on, the dock captures its display itself (Windows'
//! screen capture) and keeps a lightly blurred, more vivid copy of the strip behind it. The
//! glass pieces then show that copy, squeezed near their edges (see `Dock::glass`).
//!
//! The dock window is left out of the capture (it would otherwise see itself), which also
//! leaves it out of screenshots and recordings while liquid glass is on.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::SizeInt32;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::WinRT::Composition::*;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Posted to the dock window when the screen behind it has changed.
pub const WM_APP_LIQUID: u32 = WM_APP + 40;

/// The copy of the screen behind one pop-up window (a menu, the previews, the calendar…), so
/// its glass is the same liquid glass as the dock's. Drawn from the dock's own screen capture,
/// a little larger than the window (by `reach`) so its edges have something to bend in.
pub struct Area {
    hwnd: HWND,
    pub reach: i32,
    surface: CompositionDrawingSurface,
    pub visual: SpriteVisual,
    size: std::cell::Cell<(i32, i32)>,
    /// Asked to be drawn (it may not be showing yet: it asks just before it opens).
    wanted: std::cell::Cell<bool>,
}

thread_local! {
    /// The pop-up windows that show liquid glass, by window.
    static AREAS: std::cell::RefCell<std::collections::HashMap<isize, std::rc::Rc<Area>>> = Default::default();
    /// The capture's drawing device (pop-up copies are drawn with it too), once a dock has one.
    static DEVICE: std::cell::RefCell<Option<CompositionGraphicsDevice>> = const { std::cell::RefCell::new(None) };
    /// The same device, for the screen capture.
    static WINRT_DEVICE: std::cell::RefCell<Option<IDirect3DDevice>> = const { std::cell::RefCell::new(None) };
    /// The same device again, to check it still works (see `lost`).
    static D3D_DEVICE: std::cell::RefCell<Option<ID3D11Device>> = const { std::cell::RefCell::new(None) };
}

/// The screen copy for pop-up window `hwnd`, if a dock is capturing the screen (liquid glass on).
pub fn area(c: &Compositor, hwnd: HWND, reach: i32) -> Option<std::rc::Rc<Area>> {
    if let Some(a) = AREAS.with(|a| a.borrow().get(&(hwnd.0 as isize)).cloned()) {
        if a.reach == reach {
            return Some(a);
        }
    }
    let device = DEVICE.with(|d| d.borrow().clone())?;
    let surface = device
        .CreateDrawingSurface(windows::Foundation::Size { Width: 1.0, Height: 1.0 }, DirectXPixelFormat::B8G8R8A8UIntNormalized, DirectXAlphaMode::Premultiplied)
        .ok()?;
    let visual = c.CreateSpriteVisual().ok()?;
    let brush = c.CreateSurfaceBrushWithSurface(&surface).ok()?;
    let _ = brush.SetStretch(CompositionStretch::None);
    let _ = brush.SetHorizontalAlignmentRatio(0.0);
    let _ = brush.SetVerticalAlignmentRatio(0.0);
    let _ = visual.SetBrush(&brush);
    unsafe {
        // Like the dock: left out of the capture, or it would see its own glass.
        if !std::env::var("HARBOR_LIQUID_TEST").is_ok_and(|v| v == "1") {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
    }
    let a = std::rc::Rc::new(Area { hwnd, reach, surface, visual, size: std::cell::Cell::new((1, 1)), wanted: std::cell::Cell::new(true) });
    AREAS.with(|m| {
        let mut m = m.borrow_mut();
        m.retain(|k, _| unsafe { IsWindow(HWND(*k as *mut _)) }.as_bool());
        m.insert(hwnd.0 as isize, a.clone());
    });
    refresh();
    Some(a)
}

/// A pop-up moved, resized or opened: redraw the pop-ups' copies from the newest frame (the
/// pop-ups are left out of the capture, so nothing else would tell the dock).
pub fn refresh() {
    AREAS.with(|a| a.borrow().values().for_each(|a| a.wanted.set(true)));
    FEEDS.with(|f| {
        for h in f.borrow().iter().filter_map(|f| f.try_borrow().ok().map(|f| f.hwnd)) {
            unsafe {
                let _ = PostMessageW(HWND(h as *mut _), WM_APP_LIQUID, WPARAM(0), LPARAM(0));
            }
        }
    });
}


type Frame = windows::Graphics::Capture::Direct3D11CaptureFrame;

/// One display's capture, kept apart from its dock: a menu opened from the dock holds the
/// dock busy, and the pop-ups' copies must still be drawn meanwhile.
struct Feed {
    /// The dock window the capture tells about new frames.
    hwnd: isize,
    pool: Direct3D11CaptureFramePool,
    /// A frame is waiting (the capture thread only posts once until it's taken).
    waiting: Arc<AtomicBool>,
    /// The newest frame, kept so a settings change or a pop-up opening shows at once.
    last: Option<Frame>,
    /// The frame pool from before the last pause: `last` still comes from it, so it's closed
    /// once a frame from the new one arrives.
    retired: Option<Direct3D11CaptureFramePool>,
    /// A newer frame than the dock's own copy was drawn from.
    fresh: bool,
    /// The display's top-left corner on screen (capture pixels start there).
    origin: POINT,
    /// The display's area on screen.
    monitor: RECT,
    s: f32,
    /// Blur radius (at 100% scaling) and colour boost, from the settings.
    blur: f32,
    vivid: f32,
}

thread_local! {
    static FEEDS: std::cell::RefCell<Vec<std::rc::Rc<std::cell::RefCell<Feed>>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The capture for dock window `hwnd` has a new frame (or a pop-up asked for its copy): take
/// it and draw the pop-ups' copies. The dock draws its own copy after, when it's free.
pub fn on_message(hwnd: HWND) {
    let Some(feed) = FEEDS.with(|f| f.borrow().iter().find(|f| f.borrow().hwnd == hwnd.0 as isize).cloned()) else { return };
    let Ok(mut f) = feed.try_borrow_mut() else { return };
    f.waiting.store(false, Ordering::Release);
    let mut got = false;
    while let Ok(frame) = f.pool.TryGetNextFrame() {
        f.last = Some(frame);
        f.fresh = true;
        got = true;
    }
    if got {
        // The kept frame now comes from the current pool: the one from before the pause can go.
        if let Some(old) = f.retired.take() {
            let _ = old.Close();
        }
    }
    let _ = draw_areas(&f);
}

pub struct Liquid {
    hwnd: HWND,
    feed: std::rc::Rc<std::cell::RefCell<Feed>>,
    pool: Direct3D11CaptureFramePool,
    /// The display being captured, and the capture while it runs (paused while nobody sees
    /// the glass: see `set_paused`).
    item: GraphicsCaptureItem,
    /// The capture's graphics device (a fresh frame pool is made on it for each restart).
    winrt: IDirect3DDevice,
    session: Option<GraphicsCaptureSession>,
    /// Capture has just started again: the copy still shows the screen from before the pause
    /// until the first new frame is drawn.
    stale: bool,
    token: windows::Foundation::EventRegistrationToken,
    surface: CompositionDrawingSurface,
    /// The copy, laid out like the dock window (not shown itself: the glass pieces take their
    /// parts of it).
    pub visual: SpriteVisual,
    size: (i32, i32),
    _device: CompositionGraphicsDevice,
}

impl Liquid {
    pub fn new(c: &Compositor, hwnd: HWND, s: f32) -> Result<Liquid> {
        unsafe {
            // One graphics device for every dock's capture and every pop-up's copy: a pop-up on
            // another display draws from that display's frames, which must be on its device.
            let shared = DEVICE.with(|d| d.borrow().clone()).zip(WINRT_DEVICE.with(|d| d.borrow().clone()));
            let (device, winrt_device) = match shared {
                Some(shared) => shared,
                None => {
                    // The capture needs a real graphics card (the dock itself draws in software).
                    let mut d3d = None;
                    D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
                    let d3d: ID3D11Device = d3d.ok_or_else(|| Error::from(E_FAIL))?;
                    // The capture runs on its own thread.
                    if let Ok(mt) = d3d.cast::<ID3D11Multithread>() {
                        let _ = mt.SetMultithreadProtected(true);
                    }
                    let dxgi: IDXGIDevice = d3d.cast()?;
                    let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None)?;
                    let d2d = factory.CreateDevice(&dxgi)?;
                    let device = c.cast::<ICompositorInterop>()?.CreateGraphicsDevice(&d2d)?;
                    let winrt_device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
                    DEVICE.with(|d| *d.borrow_mut() = Some(device.clone()));
                    WINRT_DEVICE.with(|d| *d.borrow_mut() = Some(winrt_device.clone()));
                    D3D_DEVICE.with(|d| *d.borrow_mut() = Some(d3d.clone()));
                    (device, winrt_device)
                }
            };

            // For checking the look in screenshots (HARBOR_LIQUID_TEST=1): copy the screen a
            // little above the dock instead, so the dock needn't hide from capture.
            let test = std::env::var("HARBOR_LIQUID_TEST").is_ok_and(|v| v == "1");
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            if !test {
                // Leave the dock out of the capture: it would see its own glass.
                SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)?;
            }
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(monitor, &mut mi);
            let item: GraphicsCaptureItem = factory_interop()?.CreateForMonitor(monitor)?;
            let waiting = Arc::new(AtomicBool::new(false));
            let (pool, token) = open_pool(&winrt_device, &item, &waiting, hwnd.0 as isize)?;
            let session = start_session(&pool, &item)?;

            let mut wr = RECT::default();
            let _ = GetWindowRect(hwnd, &mut wr);
            let size = ((wr.right - wr.left).max(1), (wr.bottom - wr.top).max(1));
            let surface = device.CreateDrawingSurface(
                windows::Foundation::Size { Width: size.0 as f32, Height: size.1 as f32 },
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DirectXAlphaMode::Premultiplied,
            )?;
            let visual = c.CreateSpriteVisual()?;
            let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::None)?;
            brush.SetHorizontalAlignmentRatio(0.0)?;
            brush.SetVerticalAlignmentRatio(0.0)?;
            visual.SetBrush(&brush)?;
            visual.SetSize(windows::Foundation::Numerics::Vector2 { X: size.0 as f32, Y: size.1 as f32 })?;
            let feed = std::rc::Rc::new(std::cell::RefCell::new(Feed {
                hwnd: hwnd.0 as isize,
                pool: pool.clone(),
                waiting,
                last: None,
                retired: None,
                fresh: false,
                origin: if test { POINT { x: mi.rcMonitor.left, y: mi.rcMonitor.top + 260 } } else { POINT { x: mi.rcMonitor.left, y: mi.rcMonitor.top } },
                monitor: mi.rcMonitor,
                s,
                blur: 1.6,
                vivid: 1.45,
            }));
            FEEDS.with(|f| f.borrow_mut().push(feed.clone()));
            Ok(Liquid { hwnd, feed, pool, item, winrt: winrt_device, session: Some(session), stale: false, token, surface, visual, size, _device: device })
        }
    }

    /// Stops copying the screen while nobody sees the glass (the dock tucked away or hidden for
    /// a full-screen app, and no pop-up showing liquid glass), and starts again for its return.
    /// The newest frame is kept, so the glass has a picture straight away.
    pub fn set_paused(&mut self, paused: bool) {
        if paused {
            if let Some(s) = self.session.take() {
                let _ = s.Close();
            }
        } else if self.session.is_none() {
            // A frame pool takes one capture session only: the next one needs a fresh pool.
            self.session = self
                .reopen()
                .inspect_err(|e| crate::health::log(&format!("liquid glass: copying the screen couldn't start again: {}", e.message())))
                .ok();
            // Until a new frame is drawn (if capture couldn't start again, none comes, and a
            // return waits out its short limit).
            self.stale = true;
        }
    }

    /// A new frame pool and capture session in place of the paused ones. The old pool is kept
    /// until a frame from the new one arrives: the newest frame, still in use, comes from it.
    fn reopen(&mut self) -> Result<GraphicsCaptureSession> {
        let feed = self.feed.clone();
        let mut f = feed.try_borrow_mut().map_err(|_| Error::from(E_FAIL))?;
        let (pool, token) = open_pool(&self.winrt, &self.item, &f.waiting, self.hwnd.0 as isize)?;
        let session = match start_session(&pool, &self.item) {
            Ok(s) => s,
            Err(e) => {
                let _ = pool.RemoveFrameArrived(token);
                let _ = pool.Close();
                return Err(e);
            }
        };
        let _ = self.pool.RemoveFrameArrived(self.token);
        let old = std::mem::replace(&mut self.pool, pool.clone());
        self.token = token;
        f.pool = pool;
        if f.retired.is_some() {
            // The kept frame still comes from the pool retired before: the one just replaced
            // gave none, so it can go now.
            let _ = old.Close();
        } else {
            f.retired = Some(old);
        }
        // The kept frame is from before the pause: not a new picture for the dock.
        f.fresh = false;
        // A frame the old pool announced is gone with it: let the new pool announce its own.
        f.waiting.store(false, Ordering::Release);
        Ok(session)
    }

    /// Still showing the screen from before a pause (no new frame drawn since it ended).
    pub fn stale(&self) -> bool {
        self.stale
    }

    /// The blur and colour boost from the settings.
    pub fn set_look(&self, blur: f32, vivid: f32) {
        if let Ok(mut f) = self.feed.try_borrow_mut() {
            f.blur = blur;
            f.vivid = vivid;
        }
    }

    /// The screen behind the dock changed: redraw the copy from the newest frame.
    pub fn on_frame(&mut self, skip: bool) {
        let fresh = self.feed.try_borrow().map(|f| f.fresh).unwrap_or(false);
        // Only a picture really drawn ends the wait for a current one.
        if fresh && !skip && self.redraw() {
            self.stale = false;
        }
    }

    /// Draws the copy again from the newest frame (after a settings change). True if it drew.
    pub fn redraw(&mut self) -> bool {
        let feed = self.feed.clone();
        let Ok(mut f) = feed.try_borrow_mut() else { return false };
        f.fresh = false;
        match f.last.as_ref() {
            Some(frame) => self.draw(&f, frame).is_ok(),
            None => false,
        }
    }

    fn draw(&mut self, f: &Feed, frame: &Frame) -> Result<()> {
        unsafe {
            let mut wr = RECT::default();
            GetWindowRect(self.hwnd, &mut wr)?;
            let size = ((wr.right - wr.left).max(1), (wr.bottom - wr.top).max(1));
            if size != self.size {
                self.surface.Resize(SizeInt32 { Width: size.0, Height: size.1 })?;
                self.visual.SetSize(windows::Foundation::Numerics::Vector2 { X: size.0 as f32, Y: size.1 as f32 })?;
                self.size = size;
            }
            // The part of the display behind the dock window.
            paint(f, &self.surface, frame, POINT { x: wr.left - f.origin.x, y: wr.top - f.origin.y }, size)
        }
    }
}

/// Draws the copies behind the open pop-ups on this feed's display.
fn draw_areas(f: &Feed) -> Result<()> {
    let Some(frame) = f.last.as_ref() else { return Ok(()) };
    let areas: Vec<std::rc::Rc<Area>> = AREAS.with(|a| a.borrow().values().cloned().collect());
    for a in areas {
        unsafe {
            let mut wr = RECT::default();
            if GetWindowRect(a.hwnd, &mut wr).is_err() {
                continue;
            }
            let (cx, cy) = ((wr.left + wr.right) / 2, (wr.top + wr.bottom) / 2);
            let m = f.monitor;
            if cx < m.left || cx >= m.right || cy < m.top || cy >= m.bottom {
                continue;
            }
            if !a.wanted.replace(false) && !IsWindowVisible(a.hwnd).as_bool() {
                continue;
            }
            let r = a.reach;
            let size = ((wr.right - wr.left + 2 * r).max(1), (wr.bottom - wr.top + 2 * r).max(1));
            if size != a.size.get() {
                a.surface.Resize(SizeInt32 { Width: size.0, Height: size.1 })?;
                a.visual.SetSize(windows::Foundation::Numerics::Vector2 { X: size.0 as f32, Y: size.1 as f32 })?;
                a.size.set(size);
            }
            let at = POINT { x: wr.left - r - f.origin.x, y: wr.top - r - f.origin.y };
            paint(f, &a.surface, frame, at, size)?;
        }
    }
    Ok(())
}

/// Draws the part of the display at `at` (display pixels), `size` big, blurred and made more
/// vivid, onto `surface`.
fn paint(f: &Feed, surface: &CompositionDrawingSurface, frame: &Frame, at: POINT, size: (i32, i32)) -> Result<()> {
    unsafe {
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let dxgi: IDXGISurface = access.GetInterface()?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut off = POINT::default();
        let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
        let result = (|| -> Result<()> {
            ctx.SetDpi(96.0, 96.0);
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let screen = ctx.CreateBitmapFromDxgiSurface(&dxgi, Some(&props))?;
            let blur = ctx.CreateEffect(&CLSID_D2D1GaussianBlur)?;
            blur.SetInput(0, &screen, true);
            set_f32(&blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, f.blur * f.s)?;
            set_u32(&blur, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32)?;
            let vivid = ctx.CreateEffect(&CLSID_D2D1Saturation)?;
            vivid.SetInput(0, &blur.GetOutput()?, true);
            set_f32(&vivid, D2D1_SATURATION_PROP_SATURATION.0 as u32, f.vivid)?;
            let (x, y) = (at.x as f32, at.y as f32);
            let area = D2D_RECT_F { left: x, top: y, right: x + size.0 as f32, bottom: y + size.1 as f32 };
            ctx.DrawImage(
                &vivid.GetOutput()?,
                Some(&D2D_POINT_2F { x: off.x as f32, y: off.y as f32 }),
                Some(&area),
                D2D1_INTERPOLATION_MODE_LINEAR,
                D2D1_COMPOSITE_MODE_SOURCE_COPY,
            );
            Ok(())
        })();
        drawing.end()?;
        result
    }
}

impl Drop for Liquid {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        if let Some(s) = self.session.take() {
            let _ = s.Close();
        }
        let _ = self.pool.Close();
        if let Some(old) = self.feed.try_borrow_mut().ok().and_then(|mut f| f.retired.take()) {
            let _ = old.Close();
        }
        let me = self.hwnd.0 as isize;
        FEEDS.with(|f| f.borrow_mut().retain(|f| f.try_borrow().map(|f| f.hwnd != me).unwrap_or(true)));
        if FEEDS.with(|f| f.borrow().is_empty()) {
            // Liquid glass is off: the pop-ups go back to Windows' blur, and to screenshots.
            DEVICE.with(|d| *d.borrow_mut() = None);
            WINRT_DEVICE.with(|d| *d.borrow_mut() = None);
            D3D_DEVICE.with(|d| *d.borrow_mut() = None);
            for (k, _) in AREAS.with(|a| std::mem::take(&mut *a.borrow_mut())) {
                unsafe {
                    let _ = SetWindowDisplayAffinity(HWND(k as *mut _), WDA_NONE);
                }
            }
        }
        unsafe {
            let _ = SetWindowDisplayAffinity(self.hwnd, WDA_NONE);
        }
    }
}

/// Why liquid glass's graphics device stopped working, if it has (a display driver reset).
pub fn lost() -> Option<Error> {
    D3D_DEVICE.with(|d| d.borrow().as_ref().and_then(|d| unsafe { d.GetDeviceRemovedReason().err() }))
}

/// A frame pool for capturing `item`: each new frame tells dock window `hwnd` (once, until the
/// dock takes it: see `waiting`).
fn open_pool(device: &IDirect3DDevice, item: &GraphicsCaptureItem, waiting: &Arc<AtomicBool>, hwnd: isize) -> Result<(Direct3D11CaptureFramePool, windows::Foundation::EventRegistrationToken)> {
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, item.Size()?)?;
    let w = waiting.clone();
    let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
        if !w.swap(true, Ordering::AcqRel) {
            unsafe {
                let _ = PostMessageW(HWND(hwnd as *mut _), WM_APP_LIQUID, WPARAM(0), LPARAM(0));
            }
        }
        Ok(())
    }));
    match token {
        Ok(token) => Ok((pool, token)),
        Err(e) => {
            let _ = pool.Close();
            Err(e)
        }
    }
}

/// Starts capturing the display into `pool` (no mouse pointer, no yellow frame).
fn start_session(pool: &Direct3D11CaptureFramePool, item: &GraphicsCaptureItem) -> Result<GraphicsCaptureSession> {
    let session = pool.CreateCaptureSession(item)?;
    let _ = session.SetIsCursorCaptureEnabled(false);
    // No yellow frame around the screen (Windows 11).
    let _ = session.SetIsBorderRequired(false);
    session.StartCapture()?;
    Ok(session)
}

/// Keeps Windows' own blur behind the dock steady (the other glass looks, not liquid).
///
/// On some PCs Windows sometimes shows what's behind the dock in a way its blur can't see
/// (hardware overlays), and the glass flickers between blurred and see-through, e.g. as a menu
/// opens. While anything copies the screen Windows never does that, so this copies it too
/// (small, and every picture is thrown away) while the dock shows. The dock isn't left out of
/// screenshots for it.
pub struct Keeper {
    monitor: HMONITOR,
    item: GraphicsCaptureItem,
    device: IDirect3DDevice,
    run: Option<(Direct3D11CaptureFramePool, GraphicsCaptureSession)>,
}

impl Keeper {
    pub fn new(hwnd: HWND) -> Result<Keeper> {
        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
            let d3d: ID3D11Device = d3d.ok_or_else(|| Error::from(E_FAIL))?;
            if let Ok(mt) = d3d.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let dxgi: IDXGIDevice = d3d.cast()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let item = factory_interop()?.CreateForMonitor(monitor)?;
            Ok(Keeper { monitor, item, device, run: None })
        }
    }

    /// Copies the display `hwnd` is on.
    pub fn on_display_of(&self, hwnd: HWND) -> bool {
        unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == self.monitor }
    }

    /// Copying while the dock shows; stopped while it's tucked away or hidden.
    pub fn set_running(&mut self, on: bool) {
        if !on {
            if let Some((pool, session)) = self.run.take() {
                let _ = session.Close();
                let _ = pool.Close();
            }
            return;
        }
        if self.run.is_some() {
            return;
        }
        let start = || -> Result<(Direct3D11CaptureFramePool, GraphicsCaptureSession)> {
            // A tiny picture: only the copying matters, not what's copied.
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&self.device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, SizeInt32 { Width: 16, Height: 16 })?;
            pool.FrameArrived(&TypedEventHandler::new(|p: &Option<Direct3D11CaptureFramePool>, _| {
                if let Some(p) = p {
                    while let Ok(frame) = p.TryGetNextFrame() {
                        let _ = frame.Close();
                    }
                }
                Ok(())
            }))?;
            match start_session(&pool, &self.item) {
                Ok(session) => Ok((pool, session)),
                Err(e) => {
                    let _ = pool.Close();
                    Err(e)
                }
            }
        };
        self.run = start().inspect_err(|e| crate::health::log(&format!("steady blur couldn't start: {}", e.message()))).ok();
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.set_running(false);
    }
}

/// A pop-up showing liquid glass is open or about to open (it needs the capture running).
pub fn popups_showing() -> bool {
    AREAS.with(|a| a.borrow().values().any(|a| a.wanted.get() || unsafe { IsWindowVisible(a.hwnd) }.as_bool()))
}

fn factory_interop() -> Result<IGraphicsCaptureItemInterop> {
    windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
}

fn set_f32(e: &ID2D1Effect, index: u32, v: f32) -> Result<()> {
    unsafe { e.SetValue(index, D2D1_PROPERTY_TYPE_FLOAT, &v.to_le_bytes()) }
}

fn set_u32(e: &ID2D1Effect, index: u32, v: u32) -> Result<()> {
    unsafe { e.SetValue(index, D2D1_PROPERTY_TYPE_ENUM, &v.to_le_bytes()) }
}
