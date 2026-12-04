//! GPU drawing: the Windows Composition (Visual Layer) setup that WinUI itself is built on,
//! plus Direct2D/DirectWrite for putting icon pixels and label text onto composition surfaces.

use std::mem::ManuallyDrop;
use std::rc::Rc;
use windows::Foundation::Numerics::*;
use windows::Foundation::{Size, TimeSpan};
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::SizeInt32;
use windows::System::DispatcherQueueController;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Composition::*;
use windows::Win32::System::WinRT::*;
use windows::core::*;

/// The graphics engine, created once and shared by every dock window (one per display).
pub struct Engine {
    compositor: Compositor,
    device: CompositionGraphicsDevice,
    dwrite: IDWriteFactory,
    _queue: DispatcherQueueController,
}

/// One dock window's view onto the shared engine.
pub struct Gfx {
    pub compositor: Compositor,
    pub root: ContainerVisual,
    engine: Rc<Engine>,
    _target: DesktopWindowTarget,
}

impl Engine {
    pub fn new() -> Result<Rc<Engine>> {
        unsafe {
            let queue = CreateDispatcherQueueController(DispatcherQueueOptions {
                dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                threadType: DQTYPE_THREAD_CURRENT,
                apartmentType: DQTAT_COM_STA,
            })?;
            let compositor = Compositor::new()?;
            let d3d = create_d3d_device()?;
            let dxgi: IDXGIDevice = d3d.cast()?;
            let d2d_factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi)?;
            let interop: ICompositorInterop = compositor.cast()?;
            let device = interop.CreateGraphicsDevice(&d2d_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Rc::new(Engine { compositor, device, dwrite, _queue: queue }))
        }
    }
}

pub fn color(c: (u8, u8, u8, u8)) -> Color {
    Color { A: c.3, R: c.0, G: c.1, B: c.2 }
}

pub fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

pub fn v3(x: f32, y: f32, z: f32) -> Vector3 {
    Vector3 { X: x, Y: y, Z: z }
}

pub fn ms(ms: u32) -> TimeSpan {
    TimeSpan { Duration: ms as i64 * 10_000 }
}

impl Gfx {
    pub fn new(engine: &Rc<Engine>, hwnd: HWND) -> Result<Gfx> {
        unsafe {
            let compositor = engine.compositor.clone();
            let desktop: ICompositorDesktopInterop = compositor.cast()?;
            let target = desktop.CreateDesktopWindowTarget(hwnd, true)?;
            let root = compositor.CreateContainerVisual()?;
            root.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
            target.SetRoot(&root)?;
            Ok(Gfx { compositor, root, engine: engine.clone(), _target: target })
        }
    }

    /// Implicit animations: whenever one of these properties is set, the compositor glides
    /// to the new value on its own thread. No timers or per-frame work in the app.
    pub fn implicit_animations(&self, duration_ms: u32) -> Result<ImplicitAnimationCollection> {
        let c = &self.compositor;
        let coll = c.CreateImplicitAnimationCollection()?;
        if duration_ms == 0 {
            return Ok(coll);
        }
        let ease = c.CreateCubicBezierEasingFunction(v2(0.2, 0.8), v2(0.25, 1.0))?;
        let fin = HSTRING::from("this.FinalValue");
        for (prop, kind) in [("Offset", 3), ("Scale", 3), ("Size", 2), ("Opacity", 1)] {
            let anim: CompositionAnimation = match kind {
                3 => {
                    let a = c.CreateVector3KeyFrameAnimation()?;
                    a.InsertExpressionKeyFrameWithEasingFunction(1.0, &fin, &ease)?;
                    a.SetDuration(ms(duration_ms))?;
                    a.cast()?
                }
                2 => {
                    let a = c.CreateVector2KeyFrameAnimation()?;
                    a.InsertExpressionKeyFrameWithEasingFunction(1.0, &fin, &ease)?;
                    a.SetDuration(ms(duration_ms))?;
                    a.cast()?
                }
                _ => {
                    let a = c.CreateScalarKeyFrameAnimation()?;
                    a.InsertExpressionKeyFrameWithEasingFunction(1.0, &fin, &ease)?;
                    a.SetDuration(ms(duration_ms))?;
                    a.cast()?
                }
            };
            anim.SetTarget(&HSTRING::from(prop))?;
            coll.Insert(&HSTRING::from(prop), &anim)?;
        }
        Ok(coll)
    }

    pub fn new_surface(&self, w: f32, h: f32) -> Result<CompositionDrawingSurface> {
        self.engine.device.CreateDrawingSurface(
            Size { Width: w.max(1.0), Height: h.max(1.0) },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )
    }

    /// Draws an icon (premultiplied BGRA pixels) scaled into a square surface of `px` pixels.
    pub fn icon_surface(&self, pixels: &[u8], w: u32, h: u32, px: f32) -> Result<CompositionDrawingSurface> {
        let surface = self.new_surface(px, px)?;
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: ManuallyDrop::new(None),
            };
            let drawn = ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(pixels.as_ptr() as *const _), w * 4, &props);
            if let Ok(bmp) = drawn {
                // Keep aspect ratio, centred.
                let scale = px / (w.max(h) as f32);
                let (dw, dh) = (w as f32 * scale, h as f32 * scale);
                let (x, y) = (off.x as f32 + (px - dw) / 2.0, off.y as f32 + (px - dh) / 2.0);
                ctx.DrawBitmap(
                    &bmp,
                    Some(&D2D_RECT_F { left: x, top: y, right: x + dw, bottom: y + dh }),
                    1.0,
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                    None,
                    None,
                );
            }
            interop.EndDraw()?;
        }
        Ok(surface)
    }

    /// A generic placeholder icon (rounded square) for apps whose icon can't be loaded.
    pub fn placeholder_surface(&self, px: f32) -> Result<CompositionDrawingSurface> {
        let surface = self.new_surface(px, px)?;
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let brush = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.45, g: 0.47, b: 0.52, a: 1.0 }, None)?;
            let (x, y, m) = (off.x as f32, off.y as f32, px * 0.1);
            ctx.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: x + m, top: y + m, right: x + px - m, bottom: y + px - m },
                    radiusX: px * 0.22,
                    radiusY: px * 0.22,
                },
                &brush,
            );
            interop.EndDraw()?;
        }
        Ok(surface)
    }

    /// Renders a pill-shaped name label into `surface` (resizing it); returns its size.
    pub fn draw_label(&self, surface: &CompositionDrawingSurface, text: &str, scale: f32) -> Result<(f32, f32)> {
        unsafe {
            let font = 12.5 * scale;
            let format = self.engine.dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font,
                w!("en-us"),
            )?;
            let wide: Vec<u16> = text.encode_utf16().collect();
            let layout = self.engine.dwrite.CreateTextLayout(&wide, &format, 2000.0, 200.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let (padx, pady) = (10.0 * scale, 5.0 * scale);
            let w = (m.width + padx * 2.0).ceil();
            let h = (m.height + pady * 2.0).ceil();
            surface.Resize(SizeInt32 { Width: w as i32, Height: h as i32 })?;

            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let ctx: ID2D1DeviceContext = interop.BeginDraw(None, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let (x, y) = (off.x as f32, off.y as f32);
            let bg = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.12, g: 0.12, b: 0.13, a: 0.88 }, None)?;
            let edge = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.14 }, None)?;
            let fg = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.96 }, None)?;
            let pill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: x + 0.5, top: y + 0.5, right: x + w - 0.5, bottom: y + h - 0.5 },
                radiusX: (h - 1.0) / 2.0,
                radiusY: (h - 1.0) / 2.0,
            };
            ctx.FillRoundedRectangle(&pill, &bg);
            ctx.DrawRoundedRectangle(&pill, &edge, 1.0, None);
            ctx.DrawTextLayout(D2D_POINT_2F { x: x + padx, y: y + pady }, &layout, &fg, D2D1_DRAW_TEXT_OPTIONS_NONE);
            interop.EndDraw()?;
            Ok((w, h))
        }
    }
}

fn create_d3d_device() -> Result<ID3D11Device> {
    unsafe {
        for driver in [D3D_DRIVER_TYPE_WARP, D3D_DRIVER_TYPE_HARDWARE] {
            let mut device = None;
            let ok = D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            );
            if ok.is_ok() {
                if let Some(d) = device {
                    return Ok(d);
                }
            }
        }
        Err(Error::from(E_FAIL))
    }
}
