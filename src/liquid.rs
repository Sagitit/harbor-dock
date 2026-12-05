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


pub struct Liquid {
    hwnd: HWND,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    token: windows::Foundation::EventRegistrationToken,
    /// A frame is waiting (the capture thread only posts once until it's drawn).
    waiting: Arc<AtomicBool>,
    surface: CompositionDrawingSurface,
    /// The copy, laid out like the dock window (not shown itself: the glass pieces take their
    /// parts of it).
    pub visual: SpriteVisual,
    size: (i32, i32),
    /// The display's top-left corner on screen (capture pixels start there).
    origin: POINT,
    s: f32,
    /// Blur radius (at 100% scaling) and colour boost, from the settings.
    pub blur: f32,
    pub vivid: f32,
    /// The newest frame, kept so a settings change shows at once.
    last: Option<windows::Graphics::Capture::Direct3D11CaptureFrame>,
    _device: CompositionGraphicsDevice,
}

impl Liquid {
    pub fn new(c: &Compositor, hwnd: HWND, s: f32) -> Result<Liquid> {
        unsafe {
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
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt_device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, item.Size()?)?;
            let waiting = Arc::new(AtomicBool::new(false));
            let (w, h) = (waiting.clone(), hwnd.0 as isize);
            let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
                if !w.swap(true, Ordering::AcqRel) {
                    let _ = PostMessageW(HWND(h as *mut _), WM_APP_LIQUID, WPARAM(0), LPARAM(0));
                }
                Ok(())
            }))?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(false);
            // No yellow frame around the screen (Windows 11).
            let _ = session.SetIsBorderRequired(false);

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
            session.StartCapture()?;
            Ok(Liquid {
                hwnd,
                pool,
                session,
                token,
                waiting,
                surface,
                visual,
                size,
                origin: if test { POINT { x: mi.rcMonitor.left, y: mi.rcMonitor.top + 260 } } else { POINT { x: mi.rcMonitor.left, y: mi.rcMonitor.top } },
                s,
                blur: 1.6,
                vivid: 1.45,
                last: None,
                _device: device,
            })
        }
    }

    /// The screen behind the dock changed: redraw the copy from the newest frame.
    pub fn on_frame(&mut self, skip: bool) {
        self.waiting.store(false, Ordering::Release);
        let mut last = None;
        while let Ok(f) = self.pool.TryGetNextFrame() {
            last = Some(f);
        }
        let Some(frame) = last else { return };
        if !skip {
            let _ = self.draw(&frame);
        }
        self.last = Some(frame);
    }

    /// Draws the copy again from the newest frame (after a settings change).
    pub fn redraw(&mut self) {
        if let Some(f) = self.last.take() {
            let _ = self.draw(&f);
            self.last = Some(f);
        }
    }

    fn draw(&mut self, frame: &windows::Graphics::Capture::Direct3D11CaptureFrame) -> Result<()> {
        unsafe {
            let mut wr = RECT::default();
            GetWindowRect(self.hwnd, &mut wr)?;
            let size = ((wr.right - wr.left).max(1), (wr.bottom - wr.top).max(1));
            if size != self.size {
                self.surface.Resize(SizeInt32 { Width: size.0, Height: size.1 })?;
                self.visual.SetSize(windows::Foundation::Numerics::Vector2 { X: size.0 as f32, Y: size.1 as f32 })?;
                self.size = size;
            }
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            let dxgi: IDXGISurface = access.GetInterface()?;
            let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
            let mut off = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut off)?;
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
                set_f32(&blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, self.blur * self.s)?;
                set_u32(&blur, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32)?;
                let vivid = ctx.CreateEffect(&CLSID_D2D1Saturation)?;
                vivid.SetInput(0, &blur.GetOutput()?, true);
                set_f32(&vivid, D2D1_SATURATION_PROP_SATURATION.0 as u32, self.vivid)?;
                // The part of the display behind the dock window.
                let (x, y) = ((wr.left - self.origin.x) as f32, (wr.top - self.origin.y) as f32);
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
            interop.EndDraw()?;
            result
        }
    }
}

impl Drop for Liquid {
    fn drop(&mut self) {
        let _ = self.pool.RemoveFrameArrived(self.token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
        unsafe {
            let _ = SetWindowDisplayAffinity(self.hwnd, WDA_NONE);
        }
    }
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
