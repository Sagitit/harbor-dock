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
    /// The drawing device under `device` (checked for a driver reset: see `lost`).
    d3d: ID3D11Device,
    dwrite: IDWriteFactory,
    _queue: DispatcherQueueController,
}

/// One dock window's view onto the shared engine.
pub struct Gfx {
    pub compositor: Compositor,
    pub root: ContainerVisual,
    pub hwnd: HWND,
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
            Ok(Rc::new(Engine { compositor, device, d3d, dwrite, _queue: queue }))
        }
    }

    /// Why the drawing device stopped working, if it has (a display driver reset).
    pub fn lost(&self) -> Option<Error> {
        unsafe { self.d3d.GetDeviceRemovedReason().err() }
    }
}

/// Starts drawing onto a surface (every surface is drawn through here, so a lost graphics
/// device is noticed and the dock can restart itself: see `health`).
pub fn begin_draw(interop: &ICompositionDrawingSurfaceInterop, off: &mut POINT) -> Result<(ID2D1DeviceContext, Drawing)> {
    match unsafe { interop.BeginDraw(None, off) } {
        Ok(ctx) => Ok((ctx, Drawing(Some(interop.clone())))),
        Err(e) => {
            crate::health::draw_failed(&e);
            Err(e)
        }
    }
}

/// A draw in progress on a surface. `end` finishes it; if drawing stops early on an error,
/// dropping it finishes it anyway: a draw left open blocks every later draw on the device.
pub struct Drawing(Option<ICompositionDrawingSurfaceInterop>);

impl Drawing {
    pub fn end(mut self) -> Result<()> {
        match self.0.take() {
            Some(i) => unsafe { i.EndDraw() },
            None => Ok(()),
        }
    }
}

impl Drop for Drawing {
    fn drop(&mut self) {
        if let Some(i) = self.0.take() {
            unsafe {
                let _ = i.EndDraw();
            }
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

/// `v` kept between `lo` and `hi`, like `clamp`, but never a crash: when there's less room
/// than that (a panel wider than a small or highly scaled screen), it goes to `lo`.
pub fn fit<T: PartialOrd>(v: T, lo: T, hi: T) -> T {
    if hi < lo || v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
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
            Ok(Gfx { compositor, root, hwnd, engine: engine.clone(), _target: target })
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

    pub fn engine(&self) -> Rc<Engine> {
        self.engine.clone()
    }

    /// The text engine, for windows that draw their own text (the settings window).
    pub fn dwrite(&self) -> IDWriteFactory {
        self.engine.dwrite.clone()
    }

    /// Draws the contents of the window-preview panel (the acrylic panel itself is made of
    /// composition visuals): a highlight behind the hovered window, each window's title, and a
    /// WinUI-style close button on the hovered one. The live pictures are laid on top by Windows.
    pub fn draw_preview_card(&self, surface: &CompositionDrawingSurface, w: f32, h: f32, s: f32, tiles: &[CardTile], hover: Option<usize>, hover_close: bool) -> Result<()> {
        unsafe {
            surface.Resize(SizeInt32 { Width: w.ceil() as i32, Height: h.ceil() as i32 })?;
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let result = (|| -> Result<()> {
                let (ox, oy) = (off.x as f32, off.y as f32);
                let brush = |r: f32, g: f32, b: f32, a: f32| ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r, g, b, a }, None);
                let rr = |l: f32, t: f32, r: f32, b: f32, rad: f32| D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: ox + l, top: oy + t, right: ox + r, bottom: oy + b },
                    radiusX: rad,
                    radiusY: rad,
                };
                let text_format = |family: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT| -> Result<IDWriteTextFormat> {
                    let f = self.engine.dwrite.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    Ok(f)
                };
                // WinUI type ramp: "Caption"/"Body" in Segoe UI Variable.
                let (title_pt, title_bold) = crate::preview::title_style();
                let format = text_format(w!("Segoe UI Variable Text"), title_pt * s, if title_bold { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL })?;
                format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                let ellipsis = self.engine.dwrite.CreateEllipsisTrimmingSign(&format)?;
                format.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 }, &ellipsis)?;
                // Titles sit centred along the top of each window's picture.
                format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                let glyph_format = text_format(w!("Segoe Fluent Icons"), 10.0 * s, DWRITE_FONT_WEIGHT_NORMAL)?;
                glyph_format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                let text = brush(1.0, 1.0, 1.0, 1.0)?;
                let secondary = brush(1.0, 1.0, 1.0, 0.786)?;

                for (i, t) in tiles.iter().enumerate() {
                    let [l, top, r, b] = t.rect;
                    let hovered = hover == Some(i);
                    if hovered {
                        // SubtleFillColorSecondary, ControlCornerRadius-ish.
                        ctx.FillRoundedRectangle(&rr(l, top, r, b, 6.0 * s), &brush(1.0, 1.0, 1.0, 0.0605)?);
                    }
                    // Same gap on both sides (room for the × on the right), so the title stays
                    // centred and doesn't shift when the × appears.
                    let side = r - t.close[0] + 4.0 * s;
                    let wide: Vec<u16> = t.title.encode_utf16().collect();
                    ctx.DrawText(
                        &wide,
                        &format,
                        // A pixel up: the line box has more room under the letters than over them.
                        &D2D_RECT_F { left: ox + l + side, top: oy + t.close[1] - s, right: ox + r - side, bottom: oy + t.close[3] - s },
                        if hovered { &text } else { &secondary },
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                    if hovered {
                        let [cl, ct, cr, cb] = t.close;
                        if hover_close {
                            // Windows 11 caption close button red.
                            ctx.FillRoundedRectangle(&rr(cl, ct, cr, cb, 4.0 * s), &brush(0.769, 0.169, 0.110, 1.0)?);
                        }
                        let glyph: Vec<u16> = "\u{E8BB}".encode_utf16().collect();
                        ctx.DrawText(
                            &glyph,
                            &glyph_format,
                            &D2D_RECT_F { left: ox + cl, top: oy + ct, right: ox + cr, bottom: oy + cb },
                            if hover_close { &text } else { &secondary },
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                Ok(())
            })();
            drawing.end()?;
            result
        }
    }

    /// A plain picture (premultiplied BGRA pixels), e.g. a saved snapshot of a window.
    pub fn image_surface(&self, pixels: &[u8], w: u32, h: u32) -> Result<CompositionDrawingSurface> {
        let surface = self.new_surface(w as f32, h as f32)?;
        self.draw_pixels(&surface, pixels, w, h)?;
        Ok(surface)
    }

    /// Draws a picture (top-down, premultiplied BGRA) over a surface of the same size: whatever
    /// shows that surface shows the new picture straight away, mid-animation too.
    pub fn draw_pixels(&self, surface: &CompositionDrawingSurface, pixels: &[u8], w: u32, h: u32) -> Result<()> {
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: ManuallyDrop::new(None),
            };
            if let Ok(bmp) = ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(pixels.as_ptr() as *const _), w * 4, &props) {
                let (x, y) = (off.x as f32, off.y as f32);
                // Clear first: a redraw must not leave the old picture in the see-through corners.
                let r = D2D_RECT_F { left: x, top: y, right: x + w as f32, bottom: y + h as f32 };
                ctx.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED);
                ctx.Clear(None);
                ctx.PopAxisAlignedClip();
                ctx.DrawBitmap(&bmp, Some(&D2D_RECT_F { left: x, top: y, right: x + w as f32, bottom: y + h as f32 }), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
            }
            drawing.end()?;
        }
        Ok(())
    }

    /// A rounded rectangle of any size, with smooth corners: a small picture of one drawn by
    /// Direct2D (anti-aliased), stretched by a nine-grid so only its straight middle grows.
    /// Filled white (for masks), or just its outline in `stroke` (width, colour) for a border.
    /// Windows' own rounded clips and shapes come out jagged in the dock, so the glass uses this.
    pub fn rounded_brush(&self, radius: f32, stroke: Option<(f32, Color)>) -> Result<CompositionNineGridBrush> {
        let k = radius.ceil().max(1.0) + 1.0;
        let px = 2.0 * k + 1.0;
        let surface = self.new_surface(px, px)?;
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let (x, y) = (off.x as f32, off.y as f32);
            ctx.PushAxisAlignedClip(&D2D_RECT_F { left: x, top: y, right: x + px, bottom: y + px }, D2D1_ANTIALIAS_MODE_ALIASED);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let result = (|| -> Result<()> {
                match stroke {
                    None => {
                        let white = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
                        let rect = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x, top: y, right: x + px, bottom: y + px }, radiusX: radius, radiusY: radius };
                        ctx.FillRoundedRectangle(&rect, &white);
                    }
                    Some((w, col)) => {
                        let c = D2D1_COLOR_F { r: col.R as f32 / 255.0, g: col.G as f32 / 255.0, b: col.B as f32 / 255.0, a: col.A as f32 / 255.0 };
                        let b = ctx.CreateSolidColorBrush(&c, None)?;
                        let h = w / 2.0;
                        let rect = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x + h, top: y + h, right: x + px - h, bottom: y + px - h }, radiusX: (radius - h).max(0.0), radiusY: (radius - h).max(0.0) };
                        ctx.DrawRoundedRectangle(&rect, &b, w, None);
                    }
                }
                Ok(())
            })();
            ctx.PopAxisAlignedClip();
            drawing.end()?;
            result?;
        }
        let c = &self.compositor;
        let source = c.CreateSurfaceBrushWithSurface(&surface)?;
        source.SetStretch(CompositionStretch::Fill)?;
        let nine = c.CreateNineGridBrush()?;
        nine.SetSource(&source)?;
        nine.SetInsets(k)?;
        Ok(nine)
    }

    pub fn new_surface(&self, w: f32, h: f32) -> Result<CompositionDrawingSurface> {
        self.engine.device.CreateDrawingSurface(
            Size { Width: w.max(1.0), Height: h.max(1.0) },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )
    }

    /// Draws an icon (premultiplied BGRA pixels) into a square surface of `px` pixels,
    /// either as-is or on a uniform tile so every app has the same outline.
    pub fn icon_surface(&self, pixels: &[u8], w: u32, h: u32, px: f32, shape: IconShape, tile: Option<(u8, u8, u8, u8)>, style: IconStyle, tint: IconTint) -> Result<CompositionDrawingSurface> {
        if shape != IconShape::Original && style != IconStyle::Freeform {
            if let Some(info) = analyze(pixels, w, h) {
                return self.tiled_icon(pixels, w, h, px, shape, tile, style, tint, &info);
            }
        }
        let surface = self.new_surface(px, px)?;
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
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
            drawing.end()?;
        }
        Ok(surface)
    }

    /// The tile look: a rounded-square (or round) tile in a colour taken from the icon, drawn
    /// in one of the styles (flat, glass, soft 3D…). Icons that already fill a square are
    /// trimmed to the tile; others sit centred on it.
    fn tiled_icon(&self, pixels: &[u8], w: u32, h: u32, px: f32, shape: IconShape, tile: Option<(u8, u8, u8, u8)>, style: IconStyle, tint: IconTint, info: &IconInfo) -> Result<CompositionDrawingSurface> {
        let spill = tile_spill(px, style);
        let surface = self.new_surface(px + spill * 2.0, px + spill * 2.0)?;
        let (dark, accent) = crate::settings::icon_theme();
        let accent = [accent.r, accent.g, accent.b];
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let result = draw_tile(&ctx, (off.x as f32, off.y as f32), pixels, w, h, px, shape, tile, style, tint, info, dark, accent);
            drawing.end()?;
            result?;
        }
        Ok(surface)
    }
}

/// Soft 3D's shadows spill past the tile: the picture gets a margin of its own for them, so the
/// tile stays as big as in the other styles (the dock sees the bigger picture and lets it
/// overhang the icon's spot by as much).
fn tile_spill(px: f32, style: IconStyle) -> f32 {
    (px * if matches!(style, IconStyle::Soft | IconStyle::Clay) { 0.12 } else { 0.0 }).round()
}

/// Draws a tiled icon (see `Gfx::tiled_icon`) with its picture's top-left corner at `origin`,
/// in Windows' `dark` or light mode with its `accent` colour.
#[allow(clippy::too_many_arguments)]
fn draw_tile(ctx: &ID2D1DeviceContext, origin: (f32, f32), pixels: &[u8], w: u32, h: u32, px: f32, shape: IconShape, tile: Option<(u8, u8, u8, u8)>, style: IconStyle, tint: IconTint, info: &IconInfo, dark: bool, accent: [f32; 3]) -> Result<()> {
    let spill = tile_spill(px, style);
    unsafe {
            {
                let inset = (px * 0.04).round();
                let (l, t) = (origin.0 + spill + inset, origin.1 + spill + inset);
                let ts = px - inset * 2.0;
                let factory = ctx.GetFactory()?;
                let outline = |l: f32, t: f32, ts: f32| -> Result<ID2D1Geometry> {
                    Ok(match shape {
                        IconShape::Circle => factory
                            .CreateEllipseGeometry(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: l + ts / 2.0, y: t + ts / 2.0 }, radiusX: ts / 2.0, radiusY: ts / 2.0 })?
                            .cast()?,
                        IconShape::Squircle | IconShape::Original => squircle(&factory, l, t, ts)?.cast()?,
                        _ => shape_outline(&factory, shape, l, t, ts)?.cast()?,
                    })
                };
                let geom = outline(l, t, ts)?;
                let user = tile.map(|(r, g, b, a)| [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0]);
                let color = |v: [f32; 4]| D2D1_COLOR_F { r: v[0].clamp(0.0, 1.0), g: v[1].clamp(0.0, 1.0), b: v[2].clamp(0.0, 1.0), a: v[3].clamp(0.0, 1.0) };
                let solid = |c: D2D1_COLOR_F| ctx.CreateSolidColorBrush(&c, None);
                let rt: &ID2D1RenderTarget = &ctx;
                let gradient = |stops: &[D2D1_GRADIENT_STOP], from: (f32, f32), to: (f32, f32)| -> Result<ID2D1LinearGradientBrush> {
                    let stops = rt.CreateGradientStopCollection(stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                    ctx.CreateLinearGradientBrush(
                        &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: D2D_POINT_2F { x: from.0, y: from.1 }, endPoint: D2D_POINT_2F { x: to.0, y: to.1 } },
                        None,
                        &stops,
                    )
                };
                let stop = |position: f32, c: D2D1_COLOR_F| D2D1_GRADIENT_STOP { position, color: c };

                // Tile colour: the setting, else what the style calls for. Flat takes it
                // from the icon: its own edge colour (full-square icons), else a soft tint of its
                // colour (light, or dark for very light icons).
                let from_icon = if info.full_bleed || info.badge {
                    [info.edge[0], info.edge[1], info.edge[2], 1.0]
                } else if luminance(info.avg) > 0.45 {
                    mix(info.avg, [0.13, 0.14, 0.16], 0.78)
                } else {
                    mix(info.avg, [0.97, 0.97, 0.98], 0.82)
                };
                // Monochrome and Material You: their tile and ink in tones of one colour (the
                // Windows accent colour, the app's own, or none: see `glyph_palette`).
                let palette = (matches!(style, IconStyle::Mono | IconStyle::Material) && user.is_none()).then(|| {
                    let hue = match (tint, style) {
                        (IconTint::Plain, _) | (IconTint::Auto, IconStyle::Mono) => None,
                        (IconTint::App, _) => icon_hue(pixels),
                        _ => Some(oklch(accent)).map(|c| (c[1], c[2])).filter(|c| c.0 > 0.02),
                    };
                    glyph_palette(style, hue, dark)
                });
                let bg = user.unwrap_or(match (style, &palette) {
                    (IconStyle::Glass, _) => if dark { [1.0, 1.0, 1.0, 0.10] } else { [1.0, 1.0, 1.0, 0.30] },
                    (IconStyle::Soft, _) => if dark { [0.20, 0.21, 0.24, 1.0] } else { [0.90, 0.91, 0.94, 1.0] },
                    (_, Some(p)) => mix(p.tile[0], p.tile[1], 0.5),
                    _ => from_icon,
                });
                let shade = |d: f32| color([bg[0] + d, bg[1] + d, bg[2] + d, bg[3]]);
                let badge_colours = info.badge && user.is_none() && matches!(style, IconStyle::Flat | IconStyle::GlassColor | IconStyle::Clay);
                let fill = match style {
                    // Neumorphism: a solid, matte soft grey, gently convex: a touch lighter to the
                    // top left, darker to the bottom right.
                    IconStyle::Soft => gradient(&[stop(0.0, shade(0.035)), stop(1.0, shade(-0.045))], (l, t), (l + ts, t + ts))?,
                    // Apple's glass icons: the colour a little lighter at the top, deeper below.
                    IconStyle::GlassColor if badge_colours => {
                        let c = |v: [f32; 3], d: f32| color([v[0] + d, v[1] + d, v[2] + d, 1.0]);
                        gradient(&[stop(0.0, c(info.badge_top, 0.07)), stop(1.0, c(info.badge_bottom, -0.08))], (l, t), (l, t + ts))?
                    }
                    IconStyle::GlassColor => gradient(&[stop(0.0, shade(0.10)), stop(1.0, shade(-0.10))], (l, t), (l, t + ts))?,
                    // Soft 3D clay: the app's colour, a little lighter at the top.
                    IconStyle::Clay if badge_colours => {
                        let c = |v: [f32; 3], d: f32| color([v[0] + d, v[1] + d, v[2] + d, 1.0]);
                        gradient(&[stop(0.0, c(info.badge_top, 0.06)), stop(1.0, c(info.badge_bottom, -0.05))], (l, t), (l, t + ts))?
                    }
                    IconStyle::Clay => gradient(&[stop(0.0, shade(0.07)), stop(1.0, shade(-0.06))], (l, t), (l, t + ts))?,
                    _ if badge_colours => {
                        // Continue the badge's own top-to-bottom colours across the whole tile.
                        let c = |v: [f32; 3]| color([v[0], v[1], v[2], 1.0]);
                        gradient(&[stop(0.0, c(info.badge_top)), stop(1.0, c(info.badge_bottom))], (l, t), (l, t + ts))?
                    }
                    // Monochrome: lit softly from above, like Apple's dark and tinted icons;
                    // Material You: one flat tone.
                    IconStyle::Mono | IconStyle::Material if palette.is_some() => {
                        let p = palette.as_ref().map_or([[0.5; 3]; 2], |p| p.tile);
                        gradient(&[stop(0.0, color([p[0][0], p[0][1], p[0][2], 1.0])), stop(1.0, color([p[1][0], p[1][1], p[1][2], 1.0]))], (l, t), (l, t + ts))?
                    }
                    IconStyle::Mono => if dark { gradient(&[stop(0.0, shade(0.08)), stop(1.0, shade(-0.05))], (l, t), (l, t + ts))? } else { gradient(&[stop(0.0, shade(0.03)), stop(1.0, shade(-0.06))], (l, t), (l, t + ts))? },
                    IconStyle::Glass | IconStyle::Material => gradient(&[stop(0.0, shade(0.02)), stop(1.0, shade(-0.02))], (l, t), (l, t + ts))?,
                    _ => gradient(&[stop(0.0, shade(0.05)), stop(1.0, shade(-0.05))], (l, t), (l, t + ts))?,
                };
                if style == IconStyle::Soft {
                    // Neumorphism: the tile is raised out of the surface it sits on, lit from the
                    // top left: a soft dark shadow to the bottom right and a soft light one to the
                    // top left (real blurred shadows of the tile's shape). The solid tile is drawn
                    // over them.
                    let dist = ts * 0.05;
                    let list = ctx.CreateCommandList()?;
                    let target = ctx.GetTarget()?;
                    ctx.SetTarget(&list);
                    ctx.FillGeometry(&geom, &solid(color([0.0, 0.0, 0.0, 1.0]))?, None::<&ID2D1Brush>);
                    ctx.SetTarget(&target);
                    list.Close()?;
                    let shadows: [([f32; 4], f32); 2] = if dark {
                        [([0.0, 0.0, 0.0, 0.62], dist), ([1.0, 1.0, 1.0, 0.09], -dist)]
                    } else {
                        [([0.0, 0.0, 0.0, 0.22], dist), ([1.0, 1.0, 1.0, 0.95], -dist)]
                    };
                    for (c, shift) in shadows {
                        let fx = ctx.CreateEffect(&CLSID_D2D1Shadow)?;
                        fx.SetInput(0, &list, true);
                        fx.SetValue(D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &(dist * 0.9).to_le_bytes())?;
                        let bytes: Vec<u8> = c.iter().flat_map(|v| v.to_le_bytes()).collect();
                        fx.SetValue(D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &bytes)?;
                        ctx.DrawImage(&fx.GetOutput()?, Some(&D2D_POINT_2F { x: shift, y: shift }), None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                    }
                }
                // A blurred copy of a shape in one colour, moved by (dx, dy): soft shadows.
                let blurred = |shape: &ID2D1Geometry, c: [f32; 4], deviation: f32, dx: f32, dy: f32| -> Result<()> {
                    let list = ctx.CreateCommandList()?;
                    let target = ctx.GetTarget()?;
                    ctx.SetTarget(&list);
                    ctx.FillGeometry(shape, &solid(color([0.0, 0.0, 0.0, 1.0]))?, None::<&ID2D1Brush>);
                    ctx.SetTarget(&target);
                    list.Close()?;
                    let fx = ctx.CreateEffect(&CLSID_D2D1Shadow)?;
                    fx.SetInput(0, &list, true);
                    fx.SetValue(D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &deviation.to_le_bytes())?;
                    let bytes: Vec<u8> = c.iter().flat_map(|v| v.to_le_bytes()).collect();
                    fx.SetValue(D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &bytes)?;
                    ctx.DrawImage(&fx.GetOutput()?, Some(&D2D_POINT_2F { x: dx, y: dy }), None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                    Ok(())
                };
                if style == IconStyle::Clay {
                    // Soft 3D clay: the cushion's soft shadow on the dock, below it.
                    // In a deep tone of its own colour, as clay's shadows are.
                    let d = |v: f32| v * 0.25;
                    blurred(&geom, [d(bg[0]), d(bg[1]), d(bg[2]), if dark { 0.75 } else { 0.45 }], ts * 0.045, 0.0, ts * 0.05)?;
                }
                ctx.FillGeometry(&geom, &fill, None::<&ID2D1Brush>);
                if style == IconStyle::Clay {
                    // Its soft, rounded edges: light gathering inside the top edge and shade inside
                    // the bottom one (blurred shadows of everything outside the tile, kept inside it).
                    let around = factory.CreateRectangleGeometry(&D2D_RECT_F { left: l - ts, top: t - ts, right: l + ts * 2.0, bottom: t + ts * 2.0 })?;
                    let frame = factory.CreatePathGeometry()?;
                    let sink = frame.Open()?;
                    around.CombineWithGeometry(&geom, D2D1_COMBINE_MODE_EXCLUDE, None, 0.25, &sink)?;
                    sink.Close()?;
                    let frame: ID2D1Geometry = frame.cast()?;
                    // The parameters hold a reference to the mask: given back once it's pushed.
                    let mut layer = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: D2D_RECT_F { left: l, top: t, right: l + ts, bottom: t + ts },
                        geometricMask: ManuallyDrop::new(Some(geom.clone())),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: Matrix3x2::identity(),
                        opacity: 1.0,
                        opacityBrush: ManuallyDrop::new(None),
                        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                    };
                    ctx.PushLayer(&layer, None::<&ID2D1Layer>);
                    ManuallyDrop::drop(&mut layer.geometricMask);
                    let result = (|| -> Result<()> {
                        // Shade up from the bottom edge, in a deeper tone of the tile's colour.
                        let d = |v: f32| v * 0.35;
                        blurred(&frame, [d(bg[0]), d(bg[1]), d(bg[2]), 0.60], ts * 0.07, -ts * 0.015, -ts * 0.06)?;
                        // Light down from the top edge: soft and wide, matte (no shine).
                        blurred(&frame, [1.0, 1.0, 1.0, 0.32], ts * 0.07, ts * 0.015, ts * 0.05)?;
                        Ok(())
                    })();
                    ctx.PopLayer();
                    result?;
                }

                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                    colorContext: ManuallyDrop::new(None),
                };
                // Monochrome: the icon becomes a single-colour glyph, in the ink that reads on the
                // tile (a see-through tile reads like what's behind it: the dock's glass).
                let seen = luminance([bg[0], bg[1], bg[2]]) * bg[3] + if dark { 0.0 } else { 1.0 - bg[3] };
                let ink = match &palette {
                    Some(p) => p.ink,
                    None if seen > 0.5 => [[0.20, 0.20, 0.22], [0.08, 0.08, 0.09]],
                    None => [[0.98, 0.98, 0.99], [0.82, 0.82, 0.84]],
                };
                // The styles rebuild the icon art itself from its own shapes (see restyle_pixels).
                let restyled;
                let glyph = matches!(style, IconStyle::Mono | IconStyle::Material).then(|| {
                    let light_ink = luminance(ink[0]) > seen;
                    glyph_pixels(pixels, w, h, info, ink, style == IconStyle::Material, light_ink)
                });
                let source: &[u8] = match (style, &glyph) {
                    (_, Some(g)) => &g.px,
                    (IconStyle::Glass | IconStyle::GlassColor | IconStyle::Soft | IconStyle::Clay, _) => {
                        restyled = restyle_pixels(pixels, w, h, info, style, [bg[0], bg[1], bg[2]], dark);
                        &restyled
                    }
                    _ => pixels,
                };
                let bmp = ctx.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(source.as_ptr() as *const _), w * 4, &props)?;
                let [bx0, by0, bx1, by1] = info.bbox;
                let (bw, bh) = (bx1 - bx0, by1 - by0);
                let square = info.full_bleed || info.badge;
                let fill_with_icon = |g: &ID2D1Geometry, gl: f32, gt: f32, gs: f32| -> Result<()> {
                    let s = if info.full_bleed { (gs / bw).max(gs / bh) } else { (gs / bw).min(gs / bh) * 1.02 };
                    let (dx, dy) = (gl + (gs - bw * s) / 2.0 - bx0 * s, gt + (gs - bh * s) / 2.0 - by0 * s);
                    let brush = ctx.CreateBitmapBrush(
                        &bmp,
                        Some(&D2D1_BITMAP_BRUSH_PROPERTIES1 {
                            extendModeX: D2D1_EXTEND_MODE_CLAMP,
                            extendModeY: D2D1_EXTEND_MODE_CLAMP,
                            interpolationMode: D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        }),
                        Some(&D2D1_BRUSH_PROPERTIES { opacity: 1.0, transform: Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: dx, M32: dy } }),
                    )?;
                    ctx.FillGeometry(g, &brush, None::<&ID2D1Brush>);
                    Ok(())
                };
                let centred = |content: f32| {
                    let s = (content / bw).min(content / bh);
                    let (dw, dh) = (bw * s, bh * s);
                    let (x, y) = (l + (ts - dw) / 2.0, t + (ts - dh) / 2.0);
                    ctx.DrawBitmap(
                        &bmp,
                        Some(&D2D_RECT_F { left: x, top: y, right: x + dw, bottom: y + dh }),
                        1.0,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        Some(&D2D_RECT_F { left: bx0, top: by0, right: bx1, bottom: by1 }),
                        None,
                    );
                };
                // Monochrome and Material You: the glyph alone, sized by eye rather than by its
                // box (a solid, square-ish glyph looks bigger than a thin, spiky one of the same
                // size), so every icon reads about as big.
                let glyph_only = |g: &Glyph| {
                    let [gx0, gy0, gx1, gy1] = g.bbox;
                    let (gw, gh) = ((gx1 - gx0).max(1.0), (gy1 - gy0).max(1.0));
                    let long = gw.max(gh) / gw.min(gh);
                    let room = ts * shape.content() / 0.70;
                    let size = room * (0.64 + 0.08 * (long.min(2.0) - 1.0)) * (1.0 - (g.fill - 0.5).max(0.0) * 0.35);
                    let s = size / gw.max(gh);
                    let (dw, dh) = (gw * s, gh * s);
                    let (x, y) = (l + (ts - dw) / 2.0, t + (ts - dh) / 2.0);
                    ctx.DrawBitmap(
                        &bmp,
                        Some(&D2D_RECT_F { left: x, top: y, right: x + dw, bottom: y + dh }),
                        1.0,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        Some(&D2D_RECT_F { left: gx0, top: gy0, right: gx1, bottom: gy1 }),
                        None,
                    );
                };

                let line = (px / 128.0).max(1.0);
                // The tile's own light, under the icon.
                match style {
                    IconStyle::Glass => {
                        // Clear glass: a sheen across the top and light gathering along the bottom.
                        let sheen = gradient(
                            &[stop(0.0, color([1.0, 1.0, 1.0, if dark { 0.30 } else { 0.50 }])), stop(0.45, color([1.0, 1.0, 1.0, 0.03])), stop(1.0, color([1.0, 1.0, 1.0, 0.0]))],
                            (l, t),
                            (l, t + ts),
                        )?;
                        ctx.FillGeometry(&geom, &sheen, None::<&ID2D1Brush>);
                        let pool = gradient(&[stop(0.7, color([1.0, 1.0, 1.0, 0.0])), stop(1.0, color([1.0, 1.0, 1.0, if dark { 0.18 } else { 0.30 }]))], (l, t), (l, t + ts))?;
                        ctx.FillGeometry(&geom, &pool, None::<&ID2D1Brush>);
                    }
                    IconStyle::GlassColor => {
                        // A soft light across the top of the coloured tile.
                        let light = gradient(&[stop(0.0, color([1.0, 1.0, 1.0, 0.16])), stop(0.5, color([1.0, 1.0, 1.0, 0.0]))], (l, t), (l, t + ts))?;
                        ctx.FillGeometry(&geom, &light, None::<&ID2D1Brush>);
                    }
                    _ => {}
                }
                match (style, square, &glyph) {
                    (_, _, Some(g)) => glyph_only(g),
                    // Only the glyph of a full-square icon is kept: the tile is its background now.
                    (IconStyle::Mono | IconStyle::Material | IconStyle::Glass | IconStyle::Soft, true, _) => centred(ts * 0.9),
                    (_, true, _) => fill_with_icon(&geom, l, t, ts)?,
                    (_, false, _) => centred(ts * shape.content()),
                }
                // The tile's edges.
                let lit_edges = |hi: f32, lo: f32, width: f32| -> Result<()> {
                    let hi = gradient(&[stop(0.0, color([1.0, 1.0, 1.0, hi])), stop(0.55, color([1.0, 1.0, 1.0, 0.0]))], (l, t), (l + ts, t + ts))?;
                    let lo = gradient(&[stop(0.45, color([0.0, 0.0, 0.0, 0.0])), stop(1.0, color([0.0, 0.0, 0.0, lo]))], (l, t), (l + ts, t + ts))?;
                    ctx.DrawGeometry(&geom, &hi, width, None::<&ID2D1StrokeStyle>);
                    ctx.DrawGeometry(&geom, &lo, width, None::<&ID2D1StrokeStyle>);
                    Ok(())
                };
                match style {
                    IconStyle::GlassColor => {
                        // A glass rim just inside the edge, catching the light at the top-left
                        // corner and again at the bottom right, fading out along the sides
                        // between, so the tile looks bevelled; a faint dark outline keeps it
                        // apart from the dock.
                        let d = line * 0.75;
                        let inner = outline(l + d, t + d, ts - d * 2.0)?;
                        let rim = gradient(
                            &[
                                stop(0.0, color([1.0, 1.0, 1.0, 0.55])),
                                stop(0.22, color([1.0, 1.0, 1.0, 0.18])),
                                stop(0.5, color([1.0, 1.0, 1.0, 0.02])),
                                stop(0.78, color([1.0, 1.0, 1.0, 0.14])),
                                stop(1.0, color([1.0, 1.0, 1.0, 0.38])),
                            ],
                            (l, t),
                            (l + ts, t + ts),
                        )?;
                        ctx.DrawGeometry(&inner, &rim, line * 1.2, None::<&ID2D1StrokeStyle>);
                        ctx.DrawGeometry(&geom, &solid(color([0.0, 0.0, 0.0, 0.18]))?, line, None::<&ID2D1StrokeStyle>);
                    }
                    IconStyle::Glass => {
                        // A bright rim lit from the top left and a fainter inner edge.
                        let rim = gradient(
                            &[stop(0.0, color([1.0, 1.0, 1.0, 0.95])), stop(0.5, color([1.0, 1.0, 1.0, 0.30])), stop(1.0, color([1.0, 1.0, 1.0, 0.70]))],
                            (l, t),
                            (l + ts, t + ts),
                        )?;
                        ctx.DrawGeometry(&geom, &rim, line * 1.8, None::<&ID2D1StrokeStyle>);
                        let d = line * 2.5;
                        ctx.DrawGeometry(&outline(l + d, t + d, ts - d * 2.0)?, &solid(color([1.0, 1.0, 1.0, 0.14]))?, line, None::<&ID2D1StrokeStyle>);
                    }
                    // Lit from the top left, so the tile seems pressed out of the surface.
                    // A fine lit edge, so the tile reads even where its shadows are faint.
                    IconStyle::Soft => lit_edges(if dark { 0.14 } else { 0.85 }, if dark { 0.30 } else { 0.12 }, line)?,
                    // The cushion's own shading is its edge.
                    IconStyle::Clay => {}
                    IconStyle::Mono => {
                        // Like Apple's dark and tinted icons: a fine rim catching the light along
                        // the top, fading down the sides, with a faint outline to keep the tile
                        // apart from the dock.
                        let (top, low) = if luminance([bg[0], bg[1], bg[2]]) > 0.5 { (0.9, 0.0) } else { (0.24, 0.05) };
                        let d = line * 0.5;
                        let rim = gradient(
                            &[stop(0.0, color([1.0, 1.0, 1.0, top])), stop(0.35, color([1.0, 1.0, 1.0, top * 0.25])), stop(0.7, color([1.0, 1.0, 1.0, 0.0])), stop(1.0, color([1.0, 1.0, 1.0, low]))],
                            (l, t),
                            (l, t + ts),
                        )?;
                        ctx.DrawGeometry(&outline(l + d, t + d, ts - d * 2.0)?, &rim, line, None::<&ID2D1StrokeStyle>);
                        let edge = if luminance([bg[0], bg[1], bg[2]]) > 0.5 { color([0.0, 0.0, 0.0, 0.12]) } else { color([0.0, 0.0, 0.0, 0.35]) };
                        ctx.DrawGeometry(&geom, &solid(edge)?, line * 0.75, None::<&ID2D1StrokeStyle>);
                    }
                    _ => {
                        // A faint rim so tiles stay distinct from a similar-coloured dock.
                        let rim = if luminance([bg[0], bg[1], bg[2]]) > 0.5 { color([0.0, 0.0, 0.0, 0.10]) } else { color([1.0, 1.0, 1.0, 0.12]) };
                        ctx.DrawGeometry(&geom, &solid(rim)?, line, None::<&ID2D1StrokeStyle>);
                    }
                }
                Ok(())
            }
    }
}

impl Gfx {
    /// A generic placeholder icon (rounded square) for apps whose icon can't be loaded.
    pub fn placeholder_surface(&self, px: f32) -> Result<CompositionDrawingSurface> {
        let surface = self.new_surface(px, px)?;
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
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
            drawing.end()?;
        }
        Ok(surface)
    }

    /// Renders a pill-shaped name label into `surface` (resizing it); returns its size. On glass
    /// (`on_glass`) only the text is drawn, with a soft shadow so it reads on any background.
    pub fn draw_label(&self, surface: &CompositionDrawingSurface, text: &str, scale: f32, on_glass: bool, family: crate::look::Family, light: bool) -> Result<(f32, f32)> {
        let st = label_style(family, light);
        let col = |c: (f32, f32, f32, f32)| D2D1_COLOR_F { r: c.0, g: c.1, b: c.2, a: c.3 };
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
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let (x, y) = (off.x as f32, off.y as f32);
            let bg = ctx.CreateSolidColorBrush(&col(st.bg), None)?;
            let edge = ctx.CreateSolidColorBrush(&col(st.edge), None)?;
            // On liquid glass the text stays white over its shadow.
            let fg = ctx.CreateSolidColorBrush(&col(if on_glass { (1.0, 1.0, 1.0, 0.96) } else { st.fg }), None)?;
            let round = if st.pill { (h - 1.0) / 2.0 } else { 4.0 * scale };
            let pill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: x + 0.5, top: y + 0.5, right: x + w - 0.5, bottom: y + h - 0.5 },
                radiusX: round,
                radiusY: round,
            };
            if on_glass {
                let shade = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.45 }, None)?;
                ctx.DrawTextLayout(D2D_POINT_2F { x: x + padx, y: y + pady + scale.max(1.0) }, &layout, &shade, D2D1_DRAW_TEXT_OPTIONS_NONE);
            } else {
                ctx.FillRoundedRectangle(&pill, &bg);
                ctx.DrawRoundedRectangle(&pill, &edge, 1.0, None);
            }
            ctx.DrawTextLayout(D2D_POINT_2F { x: x + padx, y: y + pady }, &layout, &fg, D2D1_DRAW_TEXT_OPTIONS_NONE);
            drawing.end()?;
            Ok((w, h))
        }
    }
}

/// The clock's time size (px at 100 %), its weight, and the date's size, for a widget look.
pub(crate) fn clock_style(family: crate::look::Family) -> (f32, DWRITE_FONT_WEIGHT, f32) {
    match family {
        crate::look::Family::Apple => (15.0, DWRITE_FONT_WEIGHT_BOLD, 12.0),
        _ => (12.5, DWRITE_FONT_WEIGHT_NORMAL, 12.5),
    }
}

/// The app-name label's colours (r, g, b, a) and shape.
#[derive(Debug, PartialEq)]
pub(crate) struct LabelStyle {
    pub bg: (f32, f32, f32, f32),
    pub edge: (f32, f32, f32, f32),
    pub fg: (f32, f32, f32, f32),
    /// Fully round ends; otherwise small corners (Windows' tooltips).
    pub pill: bool,
}

pub(crate) fn label_style(family: crate::look::Family, light: bool) -> LabelStyle {
    use crate::look::Family;
    let dark_pill = LabelStyle { bg: (0.12, 0.12, 0.13, 0.88), edge: (1.0, 1.0, 1.0, 0.14), fg: (1.0, 1.0, 1.0, 0.96), pill: true };
    match (family, light) {
        (Family::Classic, _) | (Family::Apple, false) => dark_pill,
        (Family::Apple, true) => LabelStyle { bg: (1.0, 1.0, 1.0, 0.94), edge: (0.0, 0.0, 0.0, 0.08), fg: (0.0, 0.0, 0.0, 0.88), pill: true },
        (Family::Windows, false) => LabelStyle { bg: (0.17, 0.17, 0.17, 0.96), edge: (1.0, 1.0, 1.0, 0.08), fg: (1.0, 1.0, 1.0, 0.96), pill: false },
        (Family::Windows, true) => LabelStyle { bg: (0.976, 0.976, 0.976, 0.96), edge: (0.0, 0.0, 0.0, 0.08), fg: (0.0, 0.0, 0.0, 0.9), pill: false },
    }
}

/// What the status area at the dock's right end shows (tray icons, system icons, clock).
pub struct StatusLook<'a> {
    /// Show the "^" button for the icons in the overflow (it comes first).
    pub overflow: bool,
    /// The overflow is open (the arrow points down).
    pub overflow_open: bool,
    pub tray: Vec<Option<&'a (Vec<u8>, u32, u32)>>,
    /// Segoe Fluent Icons glyphs: network, sound, battery.
    pub glyphs: Vec<String>,
    pub time: &'a str,
    pub date: &'a str,
    /// Zone under the mouse (tray icons first, then the system icons, then the clock).
    /// There are notifications: a dot by the clock.
    pub dot: bool,
    pub hover: Option<usize>,
    /// The zone whose panel is open (the clock or the system icons): it stays lit.
    pub lit: Option<usize>,
    pub pressed: Option<usize>,
    /// Light glass: draw dark instead of white.
    pub ink: bool,
    /// Classic, Apple or Windows (the widget look): how the clock is set.
    pub family: crate::look::Family,
    /// The date's colour where the look has a label grey.
    pub sub: Option<(f32, f32, f32)>,
}

impl Gfx {
    fn text_size(&self, text: &str, family: PCWSTR, size: f32) -> Result<(f32, f32)> {
        self.text_size_w(text, family, size, DWRITE_FONT_WEIGHT_NORMAL)
    }

    fn text_size_w(&self, text: &str, family: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT) -> Result<(f32, f32)> {
        unsafe {
            let f = self.engine.dwrite.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
            let wide: Vec<u16> = text.encode_utf16().collect();
            let layout = self.engine.dwrite.CreateTextLayout(&wide, &f, 2000.0, 200.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            Ok((m.width, m.height))
        }
    }

}

/// What the now-playing island shows.
pub struct MusicLook<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub playing: bool,
    /// The album art (None: a music note instead), or no picture at all (`show_art` off).
    pub art: Option<&'a (Vec<u8>, u32, u32)>,
    pub show_art: bool,
    /// The playing app's logo, as a small badge on the cover's corner (None: no badge).
    pub app_icon: Option<&'a (Vec<u8>, u32, u32)>,
    /// The buttons, and which of them work: previous, play/pause, next.
    pub controls: bool,
    pub enabled: [bool; 3],
    /// The track of the bar showing how far through the song it is (its fill is the dock's,
    /// so it moves without drawing this again).
    pub bar: bool,
    /// How wide it was made (None: as wide as the song needs).
    pub width: Option<f32>,
    /// Zone under the mouse / held down: 0 the song, 1-3 the buttons.
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    /// Light glass: draw dark instead of white.
    pub ink: bool,
}

/// Where everything on the now-playing island goes, in its own pixels.
pub struct MusicPlace {
    pub w: f32,
    /// The narrowest it can be drawn (just the picture and the buttons).
    pub min: f32,
    /// Each zone's [left, right]: the song, then previous, play/pause and next.
    pub zones: Vec<[f32; 2]>,
    /// The album art's square: left, top, side (side 0: none).
    art: [f32; 3],
    /// Where the song's text starts and ends.
    text: [f32; 2],
    /// The middle of the text and the buttons, top to bottom.
    mid: f32,
    /// The bar's track: left, top, right, bottom.
    pub bar: Option<[f32; 4]>,
}

impl Gfx {
    pub fn music_layout(&self, look: &MusicLook, h: f32, s: f32) -> MusicPlace {
        let a = if look.show_art { (h - 18.0 * s).round().max(16.0 * s) } else { 0.0 };
        let art_top = ((h - a) / 2.0).round();
        let pad = 8.0 * s;
        let measure = |t: &str, size: f32, bold: bool| {
            let f = if bold { w!("Segoe UI Variable Display") } else { w!("Segoe UI Variable Text") };
            self.text_size(t, f, size * s).map_or(0.0, |m| m.0)
        };
        // Wide enough for most names, and never so narrow it looks squeezed; or as wide as
        // it was made (narrow: just the picture and the buttons).
        let tx = if a > 0.0 { pad + 4.0 * s + a + 10.0 * s } else { pad + 8.0 * s };
        let buttons = if look.controls { 2.0 * s + 3.0 * 32.0 * s } else { 0.0 };
        let text_w = match look.width {
            Some(w) => {
                let room = (w - tx - 6.0 * s - buttons - pad).floor();
                if room < 40.0 * s { 0.0 } else { room }
            }
            None => (measure(look.title, 12.5, true) + 4.0 * s).max(measure(look.artist, 11.5, false) + 2.0 * s).ceil().clamp(96.0 * s, 190.0 * s),
        };
        let song_right = if text_w > 0.0 { tx + text_w + 6.0 * s } else if a > 0.0 { pad + 4.0 * s + a + 4.0 * s } else { pad + 8.0 * s };
        let min = ((if a > 0.0 { pad + 4.0 * s + a + 4.0 * s } else { pad + 8.0 * s }) + buttons + pad).ceil();
        let mut zones = vec![[pad, song_right]];
        let mut x = song_right;
        if look.controls {
            x += 2.0 * s;
            for _ in 0..3 {
                let bw = 32.0 * s;
                zones.push([x, x + bw]);
                x += bw;
            }
        }
        let w = (x + pad).ceil();
        // The bar along the bottom of the text and the buttons, level with the art's bottom.
        let bar = (look.bar && text_w > 0.0).then(|| {
            let bh = (3.0 * s).round().max(2.0);
            let bottom = if a > 0.0 { art_top + a - 1.0 * s } else { (h / 2.0 + 18.0 * s).round() };
            let right = song_right - 6.0 * s;
            [tx, (bottom - bh).round(), right, (bottom - bh).round() + bh]
        });
        // The text and the buttons sit in the middle of what's above the bar.
        let mid = match bar {
            Some(b) => ((if a > 0.0 { art_top } else { (h / 2.0 - 18.0 * s).round() }) + b[1] - 2.0 * s) / 2.0,
            None => h / 2.0,
        };
        MusicPlace { w, min, zones, art: [pad + 4.0 * s, art_top, a], text: [tx, song_right - 6.0 * s], mid, bar }
    }

    pub fn draw_music(&self, surface: &CompositionDrawingSurface, look: &MusicLook, h: f32, s: f32) -> Result<MusicPlace> {
        let place = self.music_layout(look, h, s);
        let zones = &place.zones;
        unsafe {
            surface.Resize(SizeInt32 { Width: place.w.ceil() as i32, Height: h.ceil() as i32 })?;
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let result = (|| -> Result<()> {
                let factory = ctx.GetFactory()?;
                let (ox, oy) = (off.x as f32, off.y as f32);
                let v = if look.ink { 0.0 } else { 1.0 };
                let brush = |a: f32| ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: v, g: v, b: v, a }, None);
                let mid = oy + place.mid;
                // The buttons sit in the middle, top to bottom.
                let bmid = oy + h / 2.0;
                // Hover: a soft pill behind the song, a circle behind a button.
                let works = |i: usize| i == 0 || look.enabled[i - 1];
                if let Some(i) = look.hover.filter(|&i| works(i)) {
                    let a = if look.pressed == look.hover { 0.05 } else { 0.09 };
                    let z = zones[i];
                    let rect = if i == 0 {
                        // Around everything the song shows (art, text, bar), with an even margin.
                        let m = 5.0 * s;
                        let (top, bottom) = if place.art[2] > 0.0 {
                            (place.art[1] - m, place.art[1] + place.art[2] + m)
                        } else {
                            (place.mid - 19.0 * s, place.bar.map_or(place.mid + 19.0 * s, |b| b[3] + m))
                        };
                        let (top, bottom) = (oy + top.max(3.0 * s), oy + bottom.min(h - 3.0 * s));
                        let left = if place.art[2] > 0.0 { place.art[0] - m } else { z[0] };
                        let r = 6.0 * s + m;
                        D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: ox + left, top, right: ox + z[1], bottom }, radiusX: r, radiusY: r }
                    } else {
                        let (cx, r) = (ox + (z[0] + z[1]) / 2.0, 14.0 * s);
                        D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: cx - r, top: bmid - r, right: cx + r, bottom: bmid + r }, radiusX: r, radiusY: r }
                    };
                    ctx.FillRoundedRectangle(&rect, &brush(a)?);
                }
                let format = |family: PCWSTR, size: f32, weight: DWRITE_FONT_WEIGHT, centre: bool| -> Result<IDWriteTextFormat> {
                    let f = self.engine.dwrite.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
                    f.SetTextAlignment(if centre { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING })?;
                    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    if !centre {
                        // Too long: cut with "…".
                        let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                        let sign = self.engine.dwrite.CreateEllipsisTrimmingSign(&f)?;
                        f.SetTrimming(&trim, &sign)?;
                    }
                    Ok(f)
                };
                // The album art (or a note), with rounded corners and a faint edge.
                let [al, at, a] = place.art;
                if a > 0.0 {
                    let r = D2D_RECT_F { left: ox + al, top: oy + at, right: ox + al + a, bottom: oy + at + a };
                    let round = D2D1_ROUNDED_RECT { rect: r, radiusX: 6.0 * s, radiusY: 6.0 * s };
                    let drawn = look.art.is_some_and(|(px, iw, ih)| {
                        let props = D2D1_BITMAP_PROPERTIES1 {
                            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                            dpiX: 96.0,
                            dpiY: 96.0,
                            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                            colorContext: ManuallyDrop::new(None),
                        };
                        let Ok(bmp) = ctx.CreateBitmap(D2D_SIZE_U { width: *iw, height: *ih }, Some(px.as_ptr() as *const _), iw * 4, &props) else { return false };
                        // Filled, cropped to a square from the middle.
                        let side = (*iw).min(*ih) as f32;
                        let k = a / side;
                        let (cx, cy) = ((*iw as f32 - side) / 2.0, (*ih as f32 - side) / 2.0);
                        let Ok(b) = ctx.CreateBitmapBrush(&bmp, None, None) else { return false };
                        b.SetInterpolationMode(D2D1_BITMAP_INTERPOLATION_MODE_LINEAR);
                        b.SetTransform(&(Matrix3x2::translation(-cx, -cy) * Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: 0.0, M32: 0.0 } * Matrix3x2::translation(r.left, r.top)));
                        ctx.FillRoundedRectangle(&round, &b);
                        true
                    });
                    if !drawn {
                        ctx.FillRoundedRectangle(&round, &brush(0.12)?);
                        let note = format(w!("Segoe Fluent Icons"), (a * 0.42).round(), DWRITE_FONT_WEIGHT_NORMAL, true)?;
                        let g: Vec<u16> = "\u{E8D6}".encode_utf16().collect();
                        ctx.DrawText(&g, &note, &r, &brush(0.8)?, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    }
                    let edge = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: r.left + 0.5, top: r.top + 0.5, right: r.right - 0.5, bottom: r.bottom - 0.5 }, radiusX: 6.0 * s, radiusY: 6.0 * s };
                    ctx.DrawRoundedRectangle(&edge, &ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.14 }, None)?, 1.0, None);
                    // The playing app's logo: a small badge on the bottom-right corner, over a
                    // soft dark shadow so it shows on any cover.
                    if let Some((px, iw, ih)) = look.app_icon {
                        let side = (a * 0.42).round();
                        let (bl, bt) = (r.right - side + 3.0 * s, r.bottom - side + 3.0 * s);
                        for (grow, alpha) in [(3.0 * s, 0.18), (1.5 * s, 0.30)] {
                            let shadow = D2D1_ROUNDED_RECT {
                                rect: D2D_RECT_F { left: bl - grow, top: bt - grow + 1.0 * s, right: bl + side + grow, bottom: bt + side + grow + 1.0 * s },
                                radiusX: side * 0.3 + grow,
                                radiusY: side * 0.3 + grow,
                            };
                            ctx.FillRoundedRectangle(&shadow, &ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: alpha }, None)?);
                        }
                        let props = D2D1_BITMAP_PROPERTIES1 {
                            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                            dpiX: 96.0,
                            dpiY: 96.0,
                            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                            colorContext: ManuallyDrop::new(None),
                        };
                        if *iw > 0 && *ih > 0 && px.len() >= (iw * ih * 4) as usize {
                            if let Ok(bmp) = ctx.CreateBitmap(D2D_SIZE_U { width: *iw, height: *ih }, Some(px.as_ptr() as *const _), iw * 4, &props) {
                                let k = side / (*iw).max(*ih) as f32;
                                let (dw, dh) = (*iw as f32 * k, *ih as f32 * k);
                                let dest = D2D_RECT_F { left: bl + (side - dw) / 2.0, top: bt + (side - dh) / 2.0, right: bl + (side + dw) / 2.0, bottom: bt + (side + dh) / 2.0 };
                                ctx.DrawBitmap(&bmp, Some(&dest), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                            }
                        }
                    }
                }
                // The song and the artist, one above the other.
                if place.text[1] > place.text[0] {
                    let (left, right) = (ox + place.text[0], ox + place.text[1]);
                    let title_f = format(w!("Segoe UI Variable Display"), 12.5 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD, false)?;
                    let artist_f = format(w!("Segoe UI Variable Text"), 11.5 * s, DWRITE_FONT_WEIGHT_NORMAL, false)?;
                    let both = !look.artist.is_empty();
                    let title_box = if both { D2D_RECT_F { left, top: mid - 17.0 * s, right, bottom: mid + 0.5 * s } } else { D2D_RECT_F { left, top: mid - 10.0 * s, right, bottom: mid + 10.0 * s } };
                    let t: Vec<u16> = look.title.encode_utf16().collect();
                    ctx.DrawText(&t, &title_f, &title_box, &brush(0.96)?, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    if both {
                        let t: Vec<u16> = look.artist.encode_utf16().collect();
                        let r = D2D_RECT_F { left, top: mid + 0.5 * s, right, bottom: mid + 17.0 * s };
                        ctx.DrawText(&t, &artist_f, &r, &brush(0.62)?, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    }
                }
                // Previous, play/pause, next: solid, softly rounded shapes.
                if look.controls {
                    let tri = |x0: f32, x1: f32, cy: f32, half: f32| -> Result<ID2D1PathGeometry> {
                        // Pointing right when x1 > x0, left when x1 < x0.
                        let r = 1.6 * s;
                        if x1 > x0 {
                            rounded_polygon(&factory, &[((x0, cy - half), r), ((x1, cy), r), ((x0, cy + half), r)])
                        } else {
                            rounded_polygon(&factory, &[((x0, cy - half), r), ((x0, cy + half), r), ((x1, cy), r)])
                        }
                    };
                    for i in 0..3 {
                        let Some(z) = zones.get(i + 1) else { continue };
                        let ink = brush(if look.enabled[i] { 0.96 } else { 0.3 })?;
                        let cx = ox + (z[0] + z[1]) / 2.0;
                        let shapes: Vec<ID2D1PathGeometry> = match i {
                            0 => vec![tri(cx, cx - 8.5 * s, bmid, 5.8 * s)?, tri(cx + 8.5 * s, cx, bmid, 5.8 * s)?],
                            2 => vec![tri(cx - 8.5 * s, cx, bmid, 5.8 * s)?, tri(cx, cx + 8.5 * s, bmid, 5.8 * s)?],
                            _ if look.playing => {
                                for dx in [-4.75 * s, 1.75 * s] {
                                    let bar = D2D_RECT_F { left: cx + dx, top: bmid - 7.0 * s, right: cx + dx + 3.5 * s, bottom: bmid + 7.0 * s };
                                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bar, radiusX: 1.2 * s, radiusY: 1.2 * s }, &ink);
                                }
                                vec![]
                            }
                            _ => vec![tri(cx - 4.5 * s, cx + 7.5 * s, bmid, 7.5 * s)?],
                        };
                        for g in shapes {
                            ctx.FillGeometry(&g, &ink, None::<&ID2D1Brush>);
                        }
                    }
                }
                // The bar's track (the dock draws how far along it is on top).
                if let Some(b) = place.bar {
                    let r = (b[3] - b[1]) / 2.0;
                    let rect = D2D_RECT_F { left: ox + b[0], top: oy + b[1], right: ox + b[2], bottom: oy + b[3] };
                    ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: r, radiusY: r }, &brush(0.2)?);
                }
                Ok(())
            })();
            drawing.end()?;
            result?;
        }
        Ok(place)
    }
}

/// Width of one network/sound/battery glyph slot, and the system zone's padding, in DIPs.
const SYS_SLOT: f32 = 22.0;
const SYS_PAD: f32 = 10.0;

impl Gfx {
    /// Where each zone of the status area goes: its width and each zone's [left, right].
    pub fn status_layout(&self, look: &StatusLook, s: f32) -> (f32, Vec<[f32; 2]>) {
        let mut zones = Vec::new();
        let mut x = 6.0 * s;
        if look.overflow {
            zones.push([x, x + 28.0 * s]);
            x += 28.0 * s;
        }
        for _ in &look.tray {
            zones.push([x, x + 32.0 * s]);
            x += 32.0 * s;
        }
        // Network, sound and battery sit close together as one group (~15-wide glyphs in 22-wide
        // slots), with roomy padding so the group stands apart from the tray icons and the clock.
        let sys_w = SYS_SLOT * s * look.glyphs.len() as f32 + 2.0 * SYS_PAD * s;
        zones.push([x, x + sys_w]);
        x += sys_w;
        let (time_size, time_weight, date_size) = clock_style(look.family);
        let tw = self.text_size_w(look.time, w!("Segoe UI Variable Text"), time_size * s, time_weight).map(|t| t.0).unwrap_or(40.0 * s);
        let dw = self.text_size(look.date, w!("Segoe UI Variable Text"), date_size * s).map(|t| t.0).unwrap_or(60.0 * s);
        // Room either side of the time for the notifications dot (it sits just after the time).
        let clock_w = (dw.max(tw + 20.0 * s) + 8.0 * s).ceil();
        zones.push([x, x + clock_w]);
        // The clock ends as far from the right edge as the first icon starts from the left.
        x += clock_w + 10.0 * s;
        (x.ceil(), zones)
    }

    /// Draws the status area's back layer into `surface` (resizing it to fit): the hover
    /// highlight and the overflow button. The tray icons and the system icons with the clock
    /// are pieces of their own (`draw_tray_icon`, `draw_status_tail`), so they can slide when
    /// icons come, go or are moved. Returns its width and zones.
    pub fn draw_status(&self, surface: &CompositionDrawingSurface, look: &StatusLook, h: f32, s: f32) -> Result<(f32, Vec<[f32; 2]>)> {
        let (w, zones) = self.status_layout(look, s);
        unsafe {
            surface.Resize(SizeInt32 { Width: w as i32, Height: h.ceil() as i32 })?;
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let result = (|| -> Result<()> {
                let (ox, oy) = (off.x as f32, off.y as f32);
                let v = if look.ink { 0.0 } else { 1.0 };
                let brush = |a: f32| ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: v, g: v, b: v, a }, None);
                // Hover highlight (WinUI subtle fill), pill-shaped like the taskbar's.
                let pill_h = (h - 14.0 * s).min(44.0 * s);
                let pill_top = (h - pill_h) / 2.0;
                // What opened a panel stays lit while it is open, as if still pointed at.
                let lit = look.lit.filter(|&i| look.hover != Some(i)).and_then(|i| zones.get(i));
                if let Some(z) = lit {
                    ctx.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: ox + z[0] + 1.0 * s, top: oy + pill_top, right: ox + z[1] - 1.0 * s, bottom: oy + pill_top + pill_h },
                            radiusX: 6.0 * s,
                            radiusY: 6.0 * s,
                        },
                        &brush(0.08)?,
                    );
                }
                if let Some(z) = look.hover.and_then(|i| zones.get(i)) {
                    let a = if look.pressed == look.hover { 0.045 } else { 0.08 };
                    ctx.FillRoundedRectangle(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: ox + z[0] + 1.0 * s, top: oy + pill_top, right: ox + z[1] - 1.0 * s, bottom: oy + pill_top + pill_h },
                            radiusX: 6.0 * s,
                            radiusY: 6.0 * s,
                        },
                        &brush(a)?,
                    );
                }
                let white = brush(0.96)?;
                let centred = |family: PCWSTR, size: f32| -> Result<IDWriteTextFormat> {
                    let f = self.engine.dwrite.CreateTextFormat(family, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
                    f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    Ok(f)
                };
                // The overflow button: an arrow, like the taskbar's.
                if look.overflow {
                    let chevron = centred(w!("Segoe Fluent Icons"), 12.0 * s)?;
                    let z = zones[0];
                    let g: Vec<u16> = (if look.overflow_open { "\u{E70D}" } else { "\u{E70E}" }).encode_utf16().collect();
                    ctx.DrawText(&g, &chevron, &D2D_RECT_F { left: ox + z[0], top: oy, right: ox + z[1], bottom: oy + h }, &white, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                }
                Ok(())
            })();
            drawing.end()?;
            result?;
        }
        Ok((w, zones))
    }

    /// Where the piece with the system icons and the clock starts in the status area (on a
    /// whole pixel, so its text stays crisp), and how wide it is.
    pub fn status_tail_span(look: &StatusLook, zones: &[[f32; 2]]) -> (f32, f32) {
        let sys = zones[look.overflow as usize + look.tray.len()];
        let end = zones.last().map_or(sys[1], |z| z[1]);
        let left = sys[0].floor();
        (left, (end - left).ceil() + 1.0)
    }

    /// Draws the network, sound and battery icons and the clock into `surface` (resizing it to
    /// fit): the piece of the status area from `status_tail_span`.
    pub fn draw_status_tail(&self, surface: &CompositionDrawingSurface, look: &StatusLook, zones: &[[f32; 2]], h: f32, s: f32) -> Result<()> {
        let (left, w) = Self::status_tail_span(look, zones);
        unsafe {
            surface.Resize(SizeInt32 { Width: w as i32, Height: h.ceil() as i32 })?;
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let result = (|| -> Result<()> {
                // Zones are in status-area units; this piece starts at `left`.
                let (ox, oy) = (off.x as f32 - left, off.y as f32);
                let first = look.overflow as usize;
                let v = if look.ink { 0.0 } else { 1.0 };
                let white = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: v, g: v, b: v, a: 0.96 }, None)?;
                let centred = |family: PCWSTR, size: f32| -> Result<IDWriteTextFormat> {
                    let f = self.engine.dwrite.CreateTextFormat(family, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
                    f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    Ok(f)
                };
                // Network, sound, battery.
                let glyphs = centred(w!("Segoe Fluent Icons"), 15.0 * s)?;
                let sz = zones[first + look.tray.len()];
                for (k, g) in look.glyphs.iter().enumerate() {
                    let l = sz[0] + SYS_PAD * s + SYS_SLOT * s * k as f32;
                    let wide: Vec<u16> = g.encode_utf16().collect();
                    ctx.DrawText(&wide, &glyphs, &D2D_RECT_F { left: ox + l, top: oy, right: ox + l + SYS_SLOT * s, bottom: oy + h }, &white, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                }
                // Clock: time over date, like the taskbar's.
                let (time_size, time_weight, date_size) = clock_style(look.family);
                if time_weight != DWRITE_FONT_WEIGHT_NORMAL {
                    // A bold time (Apple): its own format.
                    let f = self.engine.dwrite.CreateTextFormat(w!("Segoe UI Variable Text"), None, time_weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, time_size * s, w!("en-us"))?;
                    f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                    f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    return self.draw_clock(&ctx, look, zones, (ox, oy), h, s, &f, &centred(w!("Segoe UI Variable Text"), date_size * s)?, &white);
                }
                let time_text = centred(w!("Segoe UI Variable Text"), time_size * s)?;
                let date_text = centred(w!("Segoe UI Variable Text"), date_size * s)?;
                self.draw_clock(&ctx, look, zones, (ox, oy), h, s, &time_text, &date_text, &white)
            })();
            drawing.end()?;
            result?;
        }
        Ok(())
    }

    /// The clock: time over date, like the taskbar's, and the notifications dot after the time.
    #[allow(clippy::too_many_arguments)]
    fn draw_clock(&self, ctx: &ID2D1DeviceContext, look: &StatusLook, zones: &[[f32; 2]], (ox, oy): (f32, f32), h: f32, s: f32, time: &IDWriteTextFormat, date: &IDWriteTextFormat, ink: &ID2D1SolidColorBrush) -> Result<()> {
        unsafe {
                let first = look.overflow as usize;
                let cz = zones[first + look.tray.len() + 1];
                let line = 17.0 * s;
                let sub = match look.sub {
                    Some(c) if look.family == crate::look::Family::Apple => Some(ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: c.0, g: c.1, b: c.2, a: 1.0 }, None)?),
                    _ => None,
                };
                for (k, t) in [look.time, look.date].iter().enumerate() {
                    let top = h / 2.0 - line + k as f32 * line;
                    let wide: Vec<u16> = t.encode_utf16().collect();
                    let (format, brush) = if k == 0 { (time, ink) } else { (date, sub.as_ref().unwrap_or(ink)) };
                    ctx.DrawText(&wide, format, &D2D_RECT_F { left: ox + cz[0], top: oy + top, right: ox + cz[1], bottom: oy + top + line }, brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                }
                // You have notifications: a small dot just after the time.
                if look.dot {
                    let (time_size, time_weight, _) = clock_style(look.family);
                    let tw = self.text_size_w(look.time, w!("Segoe UI Variable Text"), time_size * s, time_weight).map(|t| t.0).unwrap_or(40.0 * s);
                    let r = 3.0 * s;
                    let x = ox + (cz[0] + cz[1]) / 2.0 + tw / 2.0 + 4.0 * s + r;
                    let y = oy + h / 2.0 - line / 2.0;
                    let (_, accent) = crate::settings::theme();
                    let dot = ctx.CreateSolidColorBrush(&accent, None)?;
                    ctx.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x, y }, radiusX: r, radiusY: r }, &dot);
                }
                Ok(())
        }
    }

    /// How big a tray icon is drawn, in pixels. Sharp: an icon that is already about the right
    /// size is drawn pixel for pixel; only ones far off are resized.
    pub fn tray_icon_px(img: Option<&(Vec<u8>, u32, u32)>, s: f32) -> f32 {
        let icon = (18.0 * s).round();
        match img {
            Some((_, iw, ih)) if (*iw as f32) <= icon && (*iw as f32) >= icon * 0.8 && iw == ih => *iw as f32,
            _ => icon,
        }
    }

    /// Draws one tray icon into `surface`, resized to a `size` square.
    pub fn draw_tray_icon(&self, surface: &CompositionDrawingSurface, img: &(Vec<u8>, u32, u32), size: f32) -> Result<()> {
        let (px, iw, ih) = img;
        if *iw == 0 || *ih == 0 || px.len() < (*iw as usize) * (*ih as usize) * 4 {
            return Ok(());
        }
        unsafe {
            surface.Resize(SizeInt32 { Width: size as i32, Height: size as i32 })?;
            let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: ManuallyDrop::new(None),
            };
            if let Ok(bmp) = ctx.CreateBitmap(D2D_SIZE_U { width: *iw, height: *ih }, Some(px.as_ptr() as *const _), iw * 4, &props) {
                let (x, y) = (off.x as f32, off.y as f32);
                ctx.DrawBitmap(&bmp, Some(&D2D_RECT_F { left: x, top: y, right: x + size, bottom: y + size }), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
            }
            drawing.end()?;
        }
        Ok(())
    }
}

/// One window in the preview card, in card pixels: [left, top, right, bottom].
pub struct CardTile {
    pub rect: [f32; 4],
    pub close: [f32; 4],
    pub title: String,
}

/// How icons are framed.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum IconShape {
    /// Each app's own icon, untouched.
    Original,
    /// Every icon on the same rounded-square tile (macOS / iOS style).
    Squircle,
    /// Every icon on the same round tile.
    Circle,
    /// A classic rounded rectangle (plain circular corners).
    Rounded,
    /// A square with only slightly softened corners.
    Square,
    /// A rounded hexagon, point up.
    Hexagon,
    /// Round on three corners, nearly square on the bottom-right one.
    Teardrop,
    /// Big round corners top-left and bottom-right, small ones on the others.
    Leaf,
}

impl IconShape {
    /// Every shape: what the settings file calls it, and what the menus call it.
    pub const ALL: [(IconShape, &'static str, &'static str); 8] = [
        (IconShape::Squircle, "squircle", "Squircle (macOS)"),
        (IconShape::Rounded, "rounded", "Rounded square"),
        (IconShape::Square, "square", "Square"),
        (IconShape::Circle, "circle", "Circle"),
        (IconShape::Hexagon, "hexagon", "Hexagon"),
        (IconShape::Teardrop, "teardrop", "Teardrop"),
        (IconShape::Leaf, "leaf", "Leaf"),
        (IconShape::Original, "original", "Original icons"),
    ];

    pub fn from_setting(s: &str) -> IconShape {
        match s.trim().to_lowercase().as_str() {
            "original" | "none" => IconShape::Original,
            "circle" | "round" => IconShape::Circle,
            "rounded" | "rounded square" | "rounded-square" => IconShape::Rounded,
            "square" => IconShape::Square,
            "hexagon" | "hex" => IconShape::Hexagon,
            "teardrop" | "drop" => IconShape::Teardrop,
            "leaf" => IconShape::Leaf,
            _ => IconShape::Squircle,
        }
    }

    /// The name the settings file uses for it.
    pub fn setting(self) -> &'static str {
        IconShape::ALL.iter().find(|s| s.0 == self).map_or("squircle", |s| s.1)
    }

    /// How much of the tile a loose glyph (one that doesn't fill a square) may take: less on
    /// shapes that leave less room in their middle.
    fn content(self) -> f32 {
        match self {
            IconShape::Circle => 0.64,
            IconShape::Hexagon => 0.58,
            IconShape::Teardrop | IconShape::Leaf => 0.66,
            IconShape::Square => 0.72,
            _ => 0.70,
        }
    }
}

/// What an icon looks like: where its visible part is and what colours it has.
struct IconInfo {
    /// Visible area [left, top, right, bottom] in pixels (transparent padding trimmed).
    bbox: [f32; 4],
    /// Already a solid square (fills its visible area), so it can be trimmed to the tile.
    full_bleed: bool,
    /// A solid disc or rounded shape with one colour all round its outline: that colour
    /// becomes the tile and the shape melts into it.
    badge: bool,
    /// A badge's outline colour at its top and bottom (for the tile's gradient).
    badge_top: [f32; 3],
    badge_bottom: [f32; 3],
    /// Average colour of the visible pixels, 0..1 RGB.
    avg: [f32; 3],
    /// Average colour along the edges of the visible area.
    edge: [f32; 3],
}

fn analyze(px: &[u8], w: u32, h: u32) -> Option<IconInfo> {
    let (w, h) = (w as usize, h as usize);
    if px.len() < w * h * 4 || w == 0 || h == 0 {
        return None;
    }
    let a = |x: usize, y: usize| px[(y * w + x) * 4 + 3];
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    let mut sum = [0f64; 3];
    let mut wsum = 0f64;
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let al = px[i + 3];
            if al > 20 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
                // Premultiplied BGRA: summing the raw channels weights each pixel by its alpha.
                sum[0] += px[i + 2] as f64;
                sum[1] += px[i + 1] as f64;
                sum[2] += px[i] as f64;
                wsum += al as f64;
            }
        }
    }
    if x1 <= x0 || y1 <= y0 || wsum == 0.0 {
        return None;
    }
    let (bw, bh) = (x1 - x0, y1 - y0);
    let mut solid = 0usize;
    let mut esum = [0f64; 3];
    let mut ecount = 0f64;
    let ring = ((bw.min(bh) as f32) * 0.06).ceil().max(1.0) as usize;
    for y in y0..y1 {
        for x in x0..x1 {
            if a(x, y) >= 200 {
                solid += 1;
                let on_edge = x < x0 + ring || x >= x1 - ring || y < y0 + ring || y >= y1 - ring;
                if on_edge {
                    let i = (y * w + x) * 4;
                    let al = px[i + 3] as f64;
                    esum[0] += px[i + 2] as f64 / al;
                    esum[1] += px[i + 1] as f64 / al;
                    esum[2] += px[i] as f64 / al;
                    ecount += 1.0;
                }
            }
        }
    }
    let coverage = solid as f32 / (bw * bh) as f32;
    let aspect = bw as f32 / bh as f32;
    let avg = [(sum[0] / wsum) as f32, (sum[1] / wsum) as f32, (sum[2] / wsum) as f32];
    let squareish = coverage >= 0.86 && (0.85..=1.18).contains(&aspect);

    // Is the icon a solid "badge" (a circle, rounded square…) with one colour all round its
    // outline, like Discord's or Steam's? Then that colour can become the tile, as the
    // background layer of an Android adaptive icon.
    let rgb = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        let al = px[i + 3].max(1) as f32;
        [px[i + 2] as f32 / al, px[i + 1] as f32 / al, px[i] as f32 / al]
    };
    let inset = ((bw.min(bh) as f32) * 0.04).ceil().max(2.0) as usize;
    // Outline samples: (height 0..1 within the icon, colour).
    let mut outline: Vec<(f32, [f32; 3])> = Vec::new();
    let yf = |y: usize| (y - y0) as f32 / (bh.max(2) - 1) as f32;
    for y in y0..y1 {
        if let (Some(l), Some(r)) = ((x0..x1).find(|&x| a(x, y) >= 200), (x0..x1).rev().find(|&x| a(x, y) >= 200)) {
            if r >= l + inset * 2 {
                outline.push((yf(y), rgb(l + inset, y)));
                outline.push((yf(y), rgb(r - inset, y)));
            }
        }
    }
    for x in x0..x1 {
        if let (Some(t), Some(b)) = ((y0..y1).find(|&y| a(x, y) >= 200), (y0..y1).rev().find(|&y| a(x, y) >= 200)) {
            if b >= t + inset * 2 {
                outline.push((yf(t + inset), rgb(x, t + inset)));
                outline.push((yf(b - inset), rgb(x, b - inset)));
            }
        }
    }
    // Fit colour = top + (bottom - top) * height, so badges with a top-to-bottom gradient
    // (like Steam's) still count as one colour, and the tile gets the same gradient.
    // Fitted twice: the second time without samples far off the first fit, so a bit of logo
    // touching the outline (Steam's arm) doesn't spoil it.
    let fit = |pts: &[&(f32, [f32; 3])]| {
        let n = pts.len().max(1) as f32;
        let my = pts.iter().map(|o| o.0).sum::<f32>() / n;
        let vy = pts.iter().map(|o| (o.0 - my).powi(2)).sum::<f32>().max(1e-6);
        let (mut top, mut bottom) = ([0f32; 3], [0f32; 3]);
        for k in 0..3 {
            let mc = pts.iter().map(|o| o.1[k]).sum::<f32>() / n;
            let slope = pts.iter().map(|o| (o.0 - my) * (o.1[k] - mc)).sum::<f32>() / vy;
            top[k] = (mc - slope * my).clamp(0.0, 1.0);
            bottom[k] = (mc + slope * (1.0 - my)).clamp(0.0, 1.0);
        }
        (top, bottom)
    };
    let off = |o: &(f32, [f32; 3]), top: [f32; 3], bottom: [f32; 3]| {
        (0..3).map(|k| (o.1[k] - (top[k] + (bottom[k] - top[k]) * o.0)).powi(2)).sum::<f32>().sqrt()
    };
    let all: Vec<&(f32, [f32; 3])> = outline.iter().collect();
    let (t1, b1) = fit(&all);
    let near: Vec<&(f32, [f32; 3])> = outline.iter().filter(|o| off(o, t1, b1) < 0.2).collect();
    let (top, bottom) = fit(if near.len() > 16 { &near } else { &all });
    let on_fit = outline.iter().filter(|o| off(o, top, bottom) < 0.1).count() as f32 / outline.len().max(1) as f32;
    // A solid square only fills the tile if it has a plain background round its edge (Zen,
    // Claude). A square-ish picture such as the File Explorer folder is shown whole instead,
    // or it would look zoomed in and cut off.
    let full_bleed = squareish && on_fit >= 0.85;

    // How completely the icon fills the ellipse that fits its visible area (1.0 for a disc
    // or rounded square; lower for gears, stars and other shapes with notches).
    let (cx, cy, rx, ry) = ((x0 + x1) as f32 / 2.0, (y0 + y1) as f32 / 2.0, bw as f32 / 2.0, bh as f32 / 2.0);
    let (mut inside, mut filled) = (0usize, 0usize);
    for y in y0..y1 {
        for x in x0..x1 {
            let (dx, dy) = ((x as f32 + 0.5 - cx) / rx, (y as f32 + 0.5 - cy) / ry);
            if dx * dx + dy * dy <= 0.92 * 0.92 {
                inside += 1;
                if a(x, y) >= 200 {
                    filled += 1;
                }
            }
        }
    }
    let ellipse_fill = filled as f32 / inside.max(1) as f32;
    let badge = !full_bleed && outline.len() > 16 && ellipse_fill >= 0.985 && on_fit >= 0.85 && (0.8..=1.25).contains(&aspect);

    let edge = if badge {
        [(top[0] + bottom[0]) / 2.0, (top[1] + bottom[1]) / 2.0, (top[2] + bottom[2]) / 2.0]
    } else if ecount > 0.0 {
        [(esum[0] / ecount) as f32, (esum[1] / ecount) as f32, (esum[2] / ecount) as f32]
    } else {
        avg
    };
    Some(IconInfo {
        bbox: [x0 as f32, y0 as f32, x1 as f32, y1 as f32],
        full_bleed,
        badge,
        badge_top: top,
        badge_bottom: bottom,
        avg,
        edge,
    })
}

/// A "squircle": the smooth rounded square used by iOS / macOS app icons.
fn squircle(factory: &ID2D1Factory, l: f32, t: f32, size: f32) -> Result<ID2D1PathGeometry> {
    unsafe {
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        let (r, cx, cy) = (size / 2.0, l + size / 2.0, t + size / 2.0);
        let n = 5.0f32; // superellipse exponent: higher = squarer
        let pts: Vec<D2D_POINT_2F> = (0..128)
            .map(|i| {
                let th = i as f32 / 128.0 * std::f32::consts::TAU;
                let (c, s) = (th.cos(), th.sin());
                D2D_POINT_2F { x: cx + r * c.signum() * c.abs().powf(2.0 / n), y: cy + r * s.signum() * s.abs().powf(2.0 / n) }
            })
            .collect();
        sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLines(&pts[1..]);
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(path)
    }
}

/// The outline of the polygon-based shapes (rounded square, square, hexagon, teardrop, leaf) in
/// the square at (`l`, `t`) of side `size`.
fn shape_outline(factory: &ID2D1Factory, shape: IconShape, l: f32, t: f32, size: f32) -> Result<ID2D1PathGeometry> {
    let (r, b) = (l + size, t + size);
    let square = |radii: [f32; 4]| -> Vec<((f32, f32), f32)> {
        // Clockwise from the top-left corner; radii as fractions of the side.
        vec![((l, t), radii[0] * size), ((r, t), radii[1] * size), ((r, b), radii[2] * size), ((l, b), radii[3] * size)]
    };
    let corners = match shape {
        IconShape::Rounded => square([0.225; 4]),
        IconShape::Square => square([0.09; 4]),
        IconShape::Teardrop => square([0.5, 0.5, 0.1, 0.5]),
        IconShape::Leaf => square([0.5, 0.12, 0.5, 0.12]),
        _ => {
            // Point-up hexagon as wide as the tile allows, a touch wider than regular so icons
            // keep their size next to the others.
            let (cx, cy) = (l + size / 2.0, t + size / 2.0);
            let (rx, ry) = (size / 2.0, size / 2.0);
            (0..6)
                .map(|i| {
                    let a = (-90.0 + 60.0 * i as f32).to_radians();
                    ((cx + rx * a.cos() / 0.866 * 0.93, cy + ry * a.sin()), 0.13 * size)
                })
                .collect()
        }
    };
    rounded_polygon(factory, &corners)
}

/// A closed polygon whose corners (clockwise, each with its own radius) are rounded off with
/// circular arcs.
fn rounded_polygon(factory: &ID2D1Factory, corners: &[((f32, f32), f32)]) -> Result<ID2D1PathGeometry> {
    let n = corners.len();
    let unit = |a: (f32, f32), b: (f32, f32)| {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).sqrt().max(1e-6);
        ((dx / len, dy / len), len)
    };
    // Each corner: where its arc starts and ends, and the two control points between.
    let arcs: Vec<[D2D_POINT_2F; 4]> = (0..n)
        .map(|i| {
            let (p, radius) = corners[i];
            let prev = corners[(i + n - 1) % n].0;
            let next = corners[(i + 1) % n].0;
            let (u_in, len_in) = unit(prev, p);
            let (u_out, len_out) = unit(p, next);
            // The angle the outline turns by at this corner.
            let turn = (u_in.0 * u_out.0 + u_in.1 * u_out.1).clamp(-1.0, 1.0).acos();
            // Never let neighbouring arcs overlap: at most half of each side.
            let d = (radius * (turn / 2.0).tan()).min(len_in / 2.0).min(len_out / 2.0);
            let rr = d / (turn / 2.0).tan().max(1e-6);
            let h = 4.0 / 3.0 * (turn / 4.0).tan() * rr;
            let a = (p.0 - u_in.0 * d, p.1 - u_in.1 * d);
            let z = (p.0 + u_out.0 * d, p.1 + u_out.1 * d);
            let pt = |x: f32, y: f32| D2D_POINT_2F { x, y };
            [pt(a.0, a.1), pt(a.0 + u_in.0 * h, a.1 + u_in.1 * h), pt(z.0 - u_out.0 * h, z.1 - u_out.1 * h), pt(z.0, z.1)]
        })
        .collect();
    unsafe {
        let path = factory.CreatePathGeometry()?;
        let sink = path.Open()?;
        sink.BeginFigure(arcs[0][0], D2D1_FIGURE_BEGIN_FILLED);
        for (i, a) in arcs.iter().enumerate() {
            if i > 0 {
                sink.AddLine(a[0]);
            }
            sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: a[1], point2: a[2], point3: a[3] });
        }
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()?;
        Ok(path)
    }
}

fn luminance(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// sRGB (0 to 1) as OKLCh: perceived lightness (0 to 1), chroma and hue (radians). Tones of
/// one hue picked by lightness in it look evenly spaced, as Material You's tonal palettes do.
fn oklch(c: [f32; 3]) -> [f32; 3] {
    let lin = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    let (r, g, b) = (lin(c[0]), lin(c[1]), lin(c[2]));
    let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    let (ll, a, bb) = (
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    );
    [ll, (a * a + bb * bb).sqrt(), bb.atan2(a)]
}

/// The sRGB colour of OKLCh lightness `l`, chroma `c` and hue `h`, its chroma lowered until it
/// fits on screen.
fn tone(l: f32, c: f32, h: f32) -> [f32; 3] {
    let mut c = c.max(0.0);
    loop {
        let (a, b) = (c * h.cos(), c * h.sin());
        let l_ = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
        let m_ = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
        let s_ = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
        let rgb = [
            4.076_741_7 * l_ - 3.307_711_6 * m_ + 0.230_969_94 * s_,
            -1.268_438 * l_ + 2.609_757_4 * m_ - 0.341_319_38 * s_,
            -0.004_196_086 * l_ - 0.703_418_6 * m_ + 1.707_614_7 * s_,
        ];
        if c < 0.002 || rgb.iter().all(|v| (-0.001..=1.001).contains(v)) {
            let enc = |v: f32| {
                let v = v.clamp(0.0, 1.0);
                if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
            };
            return [enc(rgb[0]), enc(rgb[1]), enc(rgb[2])];
        }
        c *= 0.92;
    }
}

/// The colour an icon is mostly about, as (chroma, hue) in OKLCh: its colourful pixels'
/// hues, averaged by how colourful and how solid they are. None for a grey icon.
fn icon_hue(px: &[u8]) -> Option<(f32, f32)> {
    let (mut x, mut y, mut wsum, mut csum) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    // Every 3rd pixel is plenty.
    for p in px.chunks_exact(4).step_by(3) {
        let a = p[3] as f32 / 255.0;
        if a < 0.5 {
            continue;
        }
        let c = oklch([p[2] as f32 / 255.0 / a, p[1] as f32 / 255.0 / a, p[0] as f32 / 255.0 / a]);
        let wt = a * c[1] * c[1];
        x += wt * c[2].cos();
        y += wt * c[2].sin();
        wsum += wt;
        csum += a * c[1] * wt;
    }
    if wsum <= 1e-6 {
        return None;
    }
    let chroma = csum / wsum;
    (chroma > 0.04).then(|| (chroma, y.atan2(x)))
}

/// Whose colour the monochrome and Material You glyphs and tiles take.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum IconTint {
    /// The style's own: plain for monochrome, the Windows accent colour for Material You.
    Auto,
    /// No colour: greys, white and black.
    Plain,
    /// The Windows accent colour (like iPhone's tinted icons and Android's themed icons).
    Accent,
    /// Each app in a tone of its own colour.
    App,
}

impl IconTint {
    /// Every tint: (tint, its setting, the name shown).
    pub const ALL: [(IconTint, &'static str, &'static str); 4] = [
        (IconTint::Auto, "auto", "Style's own"),
        (IconTint::Plain, "plain", "Plain (no colour)"),
        (IconTint::Accent, "accent", "Windows accent colour"),
        (IconTint::App, "app", "Each app's own colour"),
    ];

    pub fn from_setting(s: &str) -> IconTint {
        match s.trim().to_lowercase().as_str() {
            "plain" | "none" | "grey" | "gray" | "neutral" => IconTint::Plain,
            "accent" | "windows" | "theme" => IconTint::Accent,
            "app" | "apps" | "own" | "colour" | "color" => IconTint::App,
            _ => IconTint::Auto,
        }
    }

    pub fn setting(self) -> &'static str {
        IconTint::ALL.iter().find(|t| t.0 == self).map_or("auto", |t| t.1)
    }
}

/// The colours of a monochrome or Material You icon: its tile's (top, bottom) and its glyph's
/// ink (top, bottom). In dark mode a deep tile and light ink, in light mode a pale tile and
/// deep ink; tinted (`hue`: chroma and hue) or plain grey.
struct GlyphPalette {
    tile: [[f32; 3]; 2],
    ink: [[f32; 3]; 2],
}

fn glyph_palette(style: IconStyle, hue: Option<(f32, f32)>, dark: bool) -> GlyphPalette {
    let (c, h) = hue.unwrap_or((0.0, 0.0));
    // Each tone's chroma: a share of the colour's own, never more than `most`.
    let t = |l: f32, share: f32, most: f32| tone(l, (c * share).min(most), h);
    match (style, dark) {
        // Like Apple's dark and tinted icons: a deep tile lit softly from above, and ink that
        // is brightest at the top.
        (IconStyle::Mono, true) => GlyphPalette { tile: [t(0.34, 0.30, 0.045), t(0.21, 0.30, 0.04)], ink: [t(0.98, 0.55, 0.10), t(0.80, 0.75, 0.13)] },
        (IconStyle::Mono, false) => GlyphPalette { tile: [t(1.0, 0.10, 0.012), t(0.935, 0.20, 0.03)], ink: [t(0.40, 0.80, 0.14), t(0.26, 0.80, 0.12)] },
        // Material You's themed icons: one flat tone for the tile, one for the glyph (Android's
        // tones: in dark mode a tone-20 tile of a muted accent and tone-90 ink; in light mode a
        // tone-90 tile and tone-30 ink).
        (_, true) => {
            let tile = t(0.35, 0.40, 0.05);
            let ink = t(0.91, 0.55, 0.075);
            GlyphPalette { tile: [tile, tile], ink: [ink, ink] }
        }
        (_, false) => {
            let tile = t(0.925, 0.45, 0.055);
            let ink = t(0.40, 0.90, 0.13);
            GlyphPalette { tile: [tile, tile], ink: [ink, ink] }
        }
    }
}

/// A glyph for the monochrome and Material You styles: premultiplied BGRA, where its parts are
/// (`bbox`, pixels) and how much of that box it fills (0 to 1), so it can be sized by eye.
struct Glyph {
    px: Vec<u8>,
    bbox: [f32; 4],
    fill: f32,
}

/// An icon turned into a one-colour glyph, in `ink` (top, bottom):
/// - a full-square icon or a badge: the part that stands out from its background;
/// - an icon that is a plate with a picture on it (one colour all round its edge, covering
///   much of it, such as a dark rounded square with a white logo): the picture alone;
/// - any other icon: its own shape, its inner detail kept as stronger and fainter ink by how
///   light each part is (`light_ink`: lighter parts stronger, as greyscale shows them on a dark
///   tile; else darker parts stronger). `two_tone` (Material You): just two strengths, with a
///   thin gap cut where two parts meet, as Android's themed icons are drawn.
fn glyph_pixels(px: &[u8], w: u32, h: u32, info: &IconInfo, ink: [[f32; 3]; 2], two_tone: bool, light_ink: bool) -> Glyph {
    let (w, h) = (w as usize, h as usize);
    let n = (w * h).min(px.len() / 4);
    let mut col = vec![[0.0f32; 3]; w * h];
    let mut alpha = vec![0.0f32; w * h];
    for i in 0..n {
        let p = &px[i * 4..i * 4 + 4];
        let a = p[3] as f32 / 255.0;
        if a > 0.0 {
            alpha[i] = a;
            col[i] = [(p[2] as f32 / 255.0 / a).min(1.0), (p[1] as f32 / 255.0 / a).min(1.0), (p[0] as f32 / 255.0 / a).min(1.0)];
        }
    }
    let [_, by0, _, by1] = info.bbox;
    let size = (info.bbox[2] - info.bbox[0]).max(by1 - by0).max(8.0);
    let dist = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
    // How far a colour stands out from a background colour.
    let apart = |c: [f32; 3], back: [f32; 3]| (luminance(c) - luminance(back)).abs().max(0.5 * dist(c, back));

    // How far inside its solid outline each pixel is: under 0.9 or so, within a few pixels.
    let solid_mask: Vec<f32> = alpha.iter().map(|&a| if a >= 0.9 { 1.0 } else { 0.0 }).collect();
    let rim = blur(&solid_mask, w, h, ((size * 0.05).round() as usize).max(2));

    // A plate: a solid rounded shape (filling most of its box, unlike a gear or a star) mostly
    // in one colour, which also runs round its edge, with a picture on it in other colours.
    let mut plate = None;
    if !(info.full_bleed || info.badge) {
        let [bx0, by0, bx1, by1] = info.bbox;
        let area = ((bx1 - bx0) * (by1 - by0)).max(1.0);
        let solid: Vec<usize> = (0..w * h).filter(|&i| alpha[i] >= 0.9).collect();
        let solidity = (0..w * h).filter(|&i| alpha[i] >= 0.5).count() as f32 / area;
        if solidity >= 0.8 && solid.len() > 64 {
            // Its main colour: the fullest of the colour boxes (16 levels a channel).
            let bin = |c: [f32; 3]| ((c[0] * 15.0).round() as usize) << 8 | ((c[1] * 15.0).round() as usize) << 4 | (c[2] * 15.0).round() as usize;
            let mut counts = vec![0u32; 4096];
            for &i in &solid {
                counts[bin(col[i])] += 1;
            }
            let top = (0..4096).max_by_key(|&b| counts[b]).unwrap_or(0);
            let centre = [(top >> 8) as f32 / 15.0, ((top >> 4) & 15) as f32 / 15.0, (top & 15) as f32 / 15.0];
            let near: Vec<usize> = solid.iter().copied().filter(|&i| dist(col[i], centre) < 0.12).collect();
            let mut mean = [0.0f32; 3];
            for &i in &near {
                for k in 0..3 {
                    mean[k] += col[i][k] / near.len().max(1) as f32;
                }
            }
            let like = solid.iter().filter(|&&i| dist(col[i], mean) < 0.14).count() as f32 / solid.len() as f32;
            let unlike = solid.iter().filter(|&&i| apart(col[i], mean) > 0.3).count() as f32 / solid.len() as f32;
            // Just inside its outline (past any bevelled lip).
            let outer = blur(&solid_mask, w, h, ((size * 0.02).round() as usize).max(2));
            let ring: Vec<usize> = solid.iter().copied().filter(|&i| outer[i] < 0.95 && outer[i] > 0.55).collect();
            let edge = ring.iter().filter(|&&i| dist(col[i], mean) < 0.14).count() as f32 / ring.len().max(1) as f32;
                    if like >= 0.45 && unlike >= 0.04 && edge >= 0.5 {
                plate = Some(mean);
            }
        }
    }
    let cut = info.full_bleed || info.badge || plate.is_some();

    // How light the icon's solid parts range (ignoring the darkest and lightest few, such as
    // a thin outline), so its tones can be spread over it.
    let mut lums: Vec<f32> = (0..w * h).filter(|&i| alpha[i] > 0.5).map(|i| luminance(col[i])).collect();
    lums.sort_by(|a, b| a.total_cmp(b));
    let (lo, hi) = if lums.is_empty() { (0.0, 1.0) } else { (lums[lums.len() * 5 / 100], lums[(lums.len() * 95 / 100).min(lums.len() - 1)]) };
    let spread = !cut && hi - lo > 0.15;
    // Where two parts of a different lightness meet (inside the icon, not at its outline).
    let seams: Vec<f32> = if spread && two_tone {
        let d = ((size * 0.006).round() as usize).max(1);
        let lum: Vec<f32> = (0..w * h).map(|i| luminance(col[i])).collect();
        let soft = blur(&lum, w, h, d);
        let inner = blur(&alpha, w, h, d + 1);
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if inner[i] < 0.98 {
                    return 0.0;
                }
                let gx = soft[y * w + (x + d).min(w - 1)] - soft[y * w + x.saturating_sub(d)];
                let gy = soft[(y + d).min(h - 1) * w + x] - soft[y.saturating_sub(d) * w + x];
                let g = (gx * gx + gy * gy).sqrt() / (hi - lo);
                ((g - 0.25) / 0.3).clamp(0.0, 1.0)
            })
            .collect()
    } else {
        Vec::new()
    };

    let mut ks = vec![0.0f32; w * h];
    for i in 0..w * h {
        let a = alpha[i];
        if a <= 0.0 {
            continue;
        }
        let y = i / w;
        let f = ((y as f32 - by0) / (by1 - by0).max(1.0)).clamp(0.0, 1.0);
        let k = if cut {
            let back = match plate {
                Some(p) => p,
                // A badge's background may fade from top to bottom (Steam's): compare with it
                // at this height, or part of the fade would count as glyph.
                None if info.badge => {
                    let (t, b) = (info.badge_top, info.badge_bottom);
                    [t[0] + (b[0] - t[0]) * f, t[1] + (b[1] - t[1]) * f, t[2] + (b[2] - t[2]) * f]
                }
                None => info.edge,
            };
            // Ignoring slight differences: the last trace of a fading background; and the edge of
            // its background (a bevelled lip, a shadow round it).
            let lip = ((rim[i] - 0.93) / 0.06).clamp(0.0, 1.0);
            let (floor, gain) = if plate.is_some() { (0.12, 3.2) } else { (0.10, 3.8) };
            a * lip * ((apart(col[i], back) - floor) * gain).clamp(0.0, 1.0)
        } else if spread {
            let t = ((luminance(col[i]) - lo) / (hi - lo)).clamp(0.0, 1.0);
            let v = if light_ink { t } else { 1.0 - t };
            let strength = if two_tone {
                let s = ((v - 0.35) / 0.3).clamp(0.0, 1.0);
                0.45 + 0.55 * s * s * (3.0 - 2.0 * s)
            } else {
                0.28 + 0.72 * v.powf(0.85)
            };
            let gap = seams.get(i).copied().unwrap_or(0.0);
            a * strength * (1.0 - 0.9 * gap)
        } else {
            a
        };
        ks[i] = k;
    }
    // A cut-out glyph loses hair-thin specks and lines (highlights on its background): they
    // vanish at the dock's size anyway, but would make the glyph look bigger than it is.
    if cut {
        let r = ((size * 0.008).round() as usize).max(1);
        let opened = spread_min_max(&spread_min_max(&ks, w, h, r, false), w, h, r, true);
        for (k, o) in ks.iter_mut().zip(opened) {
            *k = k.min(o);
        }
    }
    let mut out = vec![0u8; w * h * 4];
    let (mut gx0, mut gy0, mut gx1, mut gy1, mut sum) = (w, h, 0usize, 0usize, 0.0f32);
    for i in 0..w * h {
        let k = ks[i];
        if k <= 0.0 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        let f = ((y as f32 - by0) / (by1 - by0).max(1.0)).clamp(0.0, 1.0);
        if k > 0.1 {
            gx0 = gx0.min(x);
            gy0 = gy0.min(y);
            gx1 = gx1.max(x + 1);
            gy1 = gy1.max(y + 1);
        }
        sum += k;
        let c = [ink[0][0] + (ink[1][0] - ink[0][0]) * f, ink[0][1] + (ink[1][1] - ink[0][1]) * f, ink[0][2] + (ink[1][2] - ink[0][2]) * f];
        let o = &mut out[i * 4..i * 4 + 4];
        o[0] = (c[2].clamp(0.0, 1.0) * k * 255.0).round() as u8;
        o[1] = (c[1].clamp(0.0, 1.0) * k * 255.0).round() as u8;
        o[2] = (c[0].clamp(0.0, 1.0) * k * 255.0).round() as u8;
        o[3] = (k * 255.0).round() as u8;
    }
    if gx1 <= gx0 || gy1 <= gy0 {
        // Nothing stood out: the icon's whole shape, then.
        return Glyph { px: out, bbox: info.bbox, fill: 0.6 };
    }
    let area = ((gx1 - gx0) * (gy1 - gy0)) as f32;
    Glyph { px: out, bbox: [gx0 as f32, gy0 as f32, gx1 as f32, gy1 as f32], fill: (sum / area).min(1.0) }
}

/// Blend colour `a` toward `b` by `t` (0..1); returns RGBA with full opacity.
fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 4] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, 1.0]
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

/// Smooth rounded corners for a glass panel (a container of full-size layers: blur, tint,
/// content). Windows' rounded clips come out jagged, so instead each layer is cut by the smooth
/// Direct2D mask from `rounded_brush`, and the outline is drawn the same way. Both stretch with
/// the panel, so they only need redoing when the radius or colour changes.
pub struct Rounded {
    layers: Vec<(SpriteVisual, CompositionBrush)>,
    border: Vec<SpriteVisual>,
    look: Option<(f32, f32, (u8, u8, u8, u8), bool, u32, usize, u64)>,
    /// Separate cards (pixels, in the panel at rest): the glass shows only under them, the gaps
    /// show the desktop. Empty: one card, the whole panel.
    cards: Vec<D2D_RECT_F>,
    /// The pop-up's picture: the cards' shape moves with it as the panel opens.
    picture: Option<CompositionSurfaceBrush>,
    /// "Scale": how big the corners are against the radius fitted (1: as fitted). Every corner
    /// piece follows it, so a panel growing out of a rounder shape can start with its corners.
    corners: Option<CompositionPropertySet>,
    /// The radius fitted (pixels).
    radius: f32,
}

/// A number standing for a list of cards (0: none), so `fit` knows when they change.
fn cards_key(cards: &[D2D_RECT_F]) -> u64 {
    use std::hash::{Hash, Hasher};
    if cards.is_empty() {
        return 0;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for c in cards {
        for v in [c.left, c.top, c.right, c.bottom] {
            v.to_bits().hash(&mut h);
        }
    }
    h.finish() | 1
}

/// The cards drawn once at full size, filled white (a mask) or outlined in `stroke`; pinned
/// to the top left and moving with `picture` (the pop-up's drawing), so as the panel opens
/// the cards are uncovered, not squeezed.
fn cards_brush(gfx: &Gfx, cards: &[D2D_RECT_F], r: f32, stroke: Option<(f32, Color)>, picture: Option<&CompositionSurfaceBrush>) -> Result<CompositionSurfaceBrush> {
    let w = cards.iter().fold(1.0f32, |m, c| m.max(c.right)).ceil() + 2.0;
    let h = cards.iter().fold(1.0f32, |m, c| m.max(c.bottom)).ceil() + 2.0;
    let surface = gfx.new_surface(w, h)?;
    unsafe {
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut off = POINT::default();
        let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
        ctx.SetDpi(96.0, 96.0);
        ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        let (x, y) = (off.x as f32, off.y as f32);
        ctx.PushAxisAlignedClip(&D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, D2D1_ANTIALIAS_MODE_ALIASED);
        ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        let result = (|| -> Result<()> {
            for c in cards {
                let rect = D2D_RECT_F { left: x + c.left, top: y + c.top, right: x + c.right, bottom: y + c.bottom };
                match stroke {
                    None => {
                        let white = ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
                        ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: r, radiusY: r }, &white);
                    }
                    Some((t, col)) => {
                        let k = D2D1_COLOR_F { r: col.R as f32 / 255.0, g: col.G as f32 / 255.0, b: col.B as f32 / 255.0, a: col.A as f32 / 255.0 };
                        let b = ctx.CreateSolidColorBrush(&k, None)?;
                        let i = t / 2.0;
                        let inner = D2D_RECT_F { left: rect.left + i, top: rect.top + i, right: rect.right - i, bottom: rect.bottom - i };
                        ctx.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: inner, radiusX: (r - i).max(0.0), radiusY: (r - i).max(0.0) }, &b, t, None);
                    }
                }
            }
            Ok(())
        })();
        ctx.PopAxisAlignedClip();
        drawing.end()?;
        result?;
    }
    let c = &gfx.compositor;
    let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
    brush.SetStretch(CompositionStretch::None)?;
    brush.SetHorizontalAlignmentRatio(0.0)?;
    brush.SetVerticalAlignmentRatio(0.0)?;
    if let Some(p) = picture {
        let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from("p.Offset"))?;
        ex.SetReferenceParameter(&HSTRING::from("p"), p)?;
        brush.StartAnimation(&HSTRING::from("Offset"), &ex)?;
    }
    Ok(brush)
}

/// The corner pieces of `nine` follow `corners`' "Scale".
fn follow_corners(c: &Compositor, nine: &CompositionNineGridBrush, corners: &CompositionPropertySet) -> Result<()> {
    for side in ["LeftInsetScale", "TopInsetScale", "RightInsetScale", "BottomInsetScale"] {
        let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from("p.Scale"))?;
        ex.SetReferenceParameter(&HSTRING::from("p"), corners)?;
        nine.StartAnimation(&HSTRING::from(side), &ex)?;
    }
    Ok(())
}

/// Liquid glass for a pop-up panel: its part of the screen copy, taken a little larger than
/// the panel and squeezed at the edges (a nine-grid), cut to the panel's rounded shape. Like
/// the dock's glass (`Dock::liquid_lens`); it follows the panel as it slides and grows.
fn lens(c: &Compositor, panel: &ContainerVisual, area: &crate::liquid::Area, r: f32, reach: f32, s: f32, mask: &CompositionBrush) -> Result<CompositionMaskBrush> {
    let band = (r * 0.95).max(8.0 * s).round();
    let patch = c.CreateVisualSurface()?;
    patch.SetSourceVisual(&area.visual)?;
    // The copy starts `area.reach` up and left of the window; the patch `reach` around the panel.
    let shift = area.reach as f32 - reach;
    for (prop, expr) in [
        ("SourceOffset", format!("Vector2(p.Offset.X + {shift}, p.Offset.Y + {shift})")),
        ("SourceSize", format!("Vector2(p.Size.X + {}, p.Size.Y + {})", 2.0 * reach, 2.0 * reach)),
    ] {
        let ex = c.CreateExpressionAnimationWithExpression(&HSTRING::from(expr))?;
        ex.SetReferenceParameter(&HSTRING::from("p"), panel)?;
        patch.StartAnimation(&HSTRING::from(prop), &ex)?;
    }
    let picture = c.CreateSurfaceBrushWithSurface(&patch)?;
    picture.SetStretch(CompositionStretch::Fill)?;
    let grid = c.CreateNineGridBrush()?;
    grid.SetSource(&picture)?;
    grid.SetInsets(reach + band)?;
    grid.SetInsetScales(band / (reach + band))?;
    let shaped = c.CreateMaskBrush()?;
    shaped.SetSource(&grid)?;
    shaped.SetMask(mask)?;
    Ok(shaped)
}

impl Rounded {
    /// Takes the panel's layers as they are now (call once its children are in place).
    pub fn new(panel: &ContainerVisual) -> Rounded {
        let mut layers = Vec::new();
        if let Ok(kids) = panel.Children() {
            if let Ok(it) = kids.First() {
                while it.HasCurrent().unwrap_or(false) {
                    if let Ok(sprite) = it.Current().and_then(|v| v.cast::<SpriteVisual>()) {
                        if let Ok(brush) = sprite.Brush() {
                            layers.push((sprite, brush));
                        }
                    }
                    if !it.MoveNext().unwrap_or(false) {
                        break;
                    }
                }
            }
        }
        let corners = panel.Compositor().and_then(|c| c.CreatePropertySet()).ok();
        if let Some(p) = &corners {
            let _ = p.InsertScalar(&HSTRING::from("Scale"), 1.0);
        }
        Rounded { layers, border: Vec::new(), look: None, cards: Vec::new(), picture: None, corners, radius: 0.0 }
    }

    /// Shapes the glass as separate cards (empty: the whole panel). `picture` is the pop-up's
    /// drawing, which the shape follows while the panel opens. Takes effect at the next `fit`.
    pub fn set_cards(&mut self, cards: Vec<D2D_RECT_F>, picture: &CompositionSurfaceBrush) {
        self.cards = cards;
        self.picture = Some(picture.clone());
    }

    /// The property set whose "Scale" sizes the corners (see [`Rounded::corner_scale`]).
    pub fn corners(&self) -> Option<&CompositionPropertySet> {
        self.corners.as_ref()
    }

    /// The "Scale" that gives a `w` by `h` panel corners of radius `r` (0: the radius fitted),
    /// as near as fits.
    pub fn corner_scale(&self, r: f32, w: f32, h: f32) -> f32 {
        if self.radius <= 0.0 {
            return 1.0;
        }
        let want = if r > 0.0 { r / self.radius } else { 1.0 };
        // Each corner piece is `rounded_brush`'s inset wide, a little more than the radius.
        let inset = self.radius.ceil().max(1.0) + 1.0;
        want.min(w.min(h) / (2.0 * inset)).max(0.05)
    }

    /// Rounds the layers by `r` pixels and outlines them with a `thick` line of `edge`.
    pub fn fit(&mut self, gfx: &Gfx, panel: &ContainerVisual, r: f32, thick: f32, edge: Color) -> Result<()> {
        // With the dock in liquid glass, its panels are the same glass: livelier colour behind
        // them, and light along the edge instead of a hairline.
        let cfg = crate::config::Config::load().0;
        let liquid = cfg.glass().liquid;
        // The dock's own copy of the screen behind this pop-up, bent at its edges like the
        // dock's glass (not Windows' blur, which only hands out an already-blurred picture).
        let scale = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(gfx.hwnd) }.max(96) as f32 / 96.0;
        let reach = (cfg.liquid_bend * scale).round().max(0.0);
        let area = if liquid { crate::liquid::area(&gfx.compositor, gfx.hwnd, reach as i32) } else { None };
        if area.is_some() {
            // It may have moved or opened: bring its copy up to date.
            crate::liquid::refresh();
        }
        let lens_key = area.as_ref().map(|a| std::rc::Rc::as_ptr(a) as usize).unwrap_or(0);
        let look = (r, thick, (edge.A, edge.R, edge.G, edge.B), liquid, cfg.liquid_rim.round() as u32, lens_key, cards_key(&self.cards));
        if self.look == Some(look) {
            return Ok(());
        }
        let c = &gfx.compositor;
        self.radius = r;
        let corners = self.corners.clone();
        let follow = |nine: &CompositionNineGridBrush| {
            if let Some(p) = &corners {
                if let Err(e) = follow_corners(c, nine, p) {
                    crate::health::log(&format!("panel corners can't follow: {e}"));
                }
            }
        };
        let cards = (!self.cards.is_empty()).then(|| self.cards.clone());
        let mask: CompositionBrush = match &cards {
            Some(list) => cards_brush(gfx, list, r, None, self.picture.as_ref())?.cast()?,
            None => {
                let mask_grid = gfx.rounded_brush(r, None)?;
                follow(&mask_grid);
                mask_grid.cast()?
            }
        };
        for (sprite, brush) in &self.layers {
            if let (true, Some(a)) = (brush.cast::<CompositionBackdropBrush>().is_ok(), area.as_ref()) {
                sprite.SetBrush(&lens(c, panel, a, r, reach, scale, &mask)?)?;
            } else if brush.cast::<CompositionBackdropBrush>().is_ok() {
                // Windows' mask brush won't take the blur: an alpha-mask effect will.
                let shaped = if liquid { crate::effects::vivid_masked(c, brush, &mask, 1.7)? } else { crate::effects::masked(c, brush, &mask)? };
                sprite.SetBrush(&shaped)?;
            } else {
                let m = c.CreateMaskBrush()?;
                m.SetSource(brush)?;
                m.SetMask(&mask)?;
                sprite.SetBrush(&m)?;
            }
        }
        for old in self.border.drain(..) {
            let _ = panel.Children()?.Remove(&old);
        }
        if let Some(list) = &cards {
            // Each card's own outline (a plain line, also in liquid glass).
            let border = c.CreateSpriteVisual()?;
            border.SetBrush(&cards_brush(gfx, list, r, Some((thick, edge)), self.picture.as_ref())?)?;
            border.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
            panel.Children()?.InsertAtTop(&border)?;
            self.border = vec![border];
        } else if liquid {
            // The same light as the dock's glass (sized by this panel's own scale: `thick`).
            self.border = liquid_rim_with(gfx, panel, r, thick, cfg.liquid_rim / 100.0, &follow)?;
        } else {
            let border = c.CreateSpriteVisual()?;
            let line = gfx.rounded_brush(r, Some((thick, edge)))?;
            follow(&line);
            border.SetBrush(&line)?;
            border.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
            panel.Children()?.InsertAtTop(&border)?;
            self.border = vec![border];
        }
        self.look = Some(look);
        Ok(())
    }
}

/// Liquid glass's light, like light bending through a thick slab of glass: the edge catches it
/// brightly at the top-left and bottom-right corners and dimly elsewhere, with a soft lit band
/// just inside the rim. `rim` is how bright (0 to 1); `s` the display scale. Returns its layers.
pub fn liquid_rim(gfx: &Gfx, panel: &ContainerVisual, r: f32, s: f32, rim: f32) -> Result<Vec<SpriteVisual>> {
    liquid_rim_with(gfx, panel, r, s, rim, &|_| {})
}

/// [`liquid_rim`], handing each rounded piece to `each` (to make its corners follow something).
fn liquid_rim_with(gfx: &Gfx, panel: &ContainerVisual, r: f32, s: f32, rim: f32, each: &dyn Fn(&CompositionNineGridBrush)) -> Result<Vec<SpriteVisual>> {
    let c = &gfx.compositor;
    // How much light each part of the edge gets: corner to corner, across the glass.
    let light = |peak: f32| -> Result<CompositionLinearGradientBrush> {
        let g = c.CreateLinearGradientBrush()?;
        g.SetStartPoint(Vector2 { X: 0.0, Y: 0.0 })?;
        g.SetEndPoint(Vector2 { X: 1.0, Y: 1.0 })?;
        for (at, a) in [(0.0, 1.0), (0.18, 0.35), (0.5, 0.12), (0.82, 0.3), (1.0, 0.8)] {
            let a = (a * peak).round() as u8;
            g.ColorStops()?.Append(&c.CreateColorGradientStopWithOffsetAndColor(at, Color { A: a, R: 255, G: 255, B: 255 })?)?;
        }
        Ok(g)
    };
    let white = Color { A: 255, R: 255, G: 255, B: 255 };
    let mut layers = Vec::new();
    // The soft band inside the edge (wide and faint, then narrower and brighter), then the crisp
    // rim on top.
    for (thick, peak) in [(6.0 * s, 33.0 * rim), (3.0 * s, 47.0 * rim), (s.max(1.0), 255.0 * rim)] {
        let layer = c.CreateSpriteVisual()?;
        let brush = c.CreateMaskBrush()?;
        let ring = gfx.rounded_brush(r, Some((thick, white)))?;
        each(&ring);
        brush.SetSource(&ring)?;
        brush.SetMask(&light(peak)?)?;
        layer.SetBrush(&brush)?;
        layer.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        panel.Children()?.InsertAtTop(&layer)?;
        layers.push(layer);
    }
    Ok(layers)
}

/// The tint of the glass panels that rise out of the dock (menus, calendar, Quick Settings):
/// in dark mode the dock's own background colour, so they look like the same glass.
pub fn panel_tint(dark: bool) -> Color {
    if !dark {
        return Color { A: 170, R: 243, G: 243, B: 243 };
    }
    let look = crate::config::Config::load().0.glass();
    // Light or nearly clear dock glass: the panels keep the dark glass, so their text reads.
    let (r, g, b, a) = if look.light { crate::config::DARK_GLASS } else { look.tint };
    let a = a.max(102);
    Color { A: a, R: r, G: g, B: b }
}

/// How icon tiles are drawn (their "material").
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum IconStyle {
    /// A smooth tile in the icon's colour (the macOS look).
    Flat,
    /// Apple's clear Liquid Glass: the logo as white glass floating over a see-through tile.
    Glass,
    /// Apple's coloured Liquid Glass: each app's colours, with shiny glass edges lit from the
    /// top and the logo floating over its tile.
    GlassColor,
    /// Neumorphism: a tile the colour of a soft surface, lit from the top left.
    Soft,
    /// Soft 3D clay: a soft cushion of a tile in the app's colour, with its logo inflated.
    Clay,
    /// Every icon as a single-colour glyph on a plain tile.
    Mono,
    /// Material You: a tile in a pastel tone of the app's colour.
    Material,
    /// Each app's own shape, no tile (the same as the "Original icons" shape).
    Freeform,
}

impl IconStyle {
    /// Every style: (style, its setting, the name shown).
    pub const ALL: [(IconStyle, &'static str, &'static str); 8] = [
        (IconStyle::Flat, "flat", "Flat (macOS)"),
        (IconStyle::Glass, "glass", "Liquid glass (clear)"),
        (IconStyle::GlassColor, "glass-color", "Liquid glass (colour)"),
        (IconStyle::Soft, "soft", "Soft 3D (neumorphism)"),
        (IconStyle::Clay, "clay", "Soft 3D (clay)"),
        (IconStyle::Mono, "mono", "Monochrome glyphs"),
        (IconStyle::Material, "material", "Material You"),
        (IconStyle::Freeform, "freeform", "Freeform (each app's own shape)"),
    ];

    pub fn from_setting(s: &str) -> IconStyle {
        match s.trim().to_lowercase().as_str() {
            "glass" | "liquid" | "liquid glass" | "glassmorphism" | "glass-clear" | "clear glass" => IconStyle::Glass,
            "glass-color" | "glass-colour" | "glass color" | "glass colour" | "colour glass" | "color glass" => IconStyle::GlassColor,
            "soft" | "neumorphism" | "neumorphic" | "soft 3d" => IconStyle::Soft,
            "clay" | "claymorphism" | "soft 3d clay" | "puffy" | "inflated" => IconStyle::Clay,
            "mono" | "monochrome" | "glyph" | "glyphs" => IconStyle::Mono,
            "material" | "material you" | "android" => IconStyle::Material,
            "freeform" | "free" | "custom" | "silhouette" => IconStyle::Freeform,
            _ => IconStyle::Flat,
        }
    }
}

/// Icon art rebuilt in a style from its own shapes. The glyph (a loose icon's own shape, or the
/// part of a full-square icon that stands out from its background) becomes a height map lit
/// from the top left:
/// - the two liquid glass styles: see `glass_pixels`;
/// - soft 3D: see `soft_pixels` and `clay_pixels`.
/// Premultiplied BGRA, the same size as the icon.
fn restyle_pixels(px: &[u8], w: u32, h: u32, info: &IconInfo, style: IconStyle, surface: [f32; 3], dark: bool) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let n = w * h;
    let cut = info.full_bleed || info.badge;
    let edge = luminance(info.edge);
    let mut col = vec![[0.0f32; 3]; n];
    let mut alpha = vec![0.0f32; n];
    let mut mask = vec![0.0f32; n];
    let [bx0, by0, bx1, by1] = info.bbox;
    for i in 0..n.min(px.len() / 4) {
        let p = &px[i * 4..i * 4 + 4];
        let a = p[3] as f32 / 255.0;
        if a <= 0.0 {
            continue;
        }
        let c = [(p[2] as f32 / 255.0 / a).min(1.0), (p[1] as f32 / 255.0 / a).min(1.0), (p[0] as f32 / 255.0 / a).min(1.0)];
        col[i] = c;
        alpha[i] = a;
        // A badge's background may fade from top to bottom (Steam's): compare with it at this
        // height, or part of the fade would count as glyph.
        let back = if info.badge {
            let f = (((i / w) as f32 - by0) / (by1 - by0).max(1.0)).clamp(0.0, 1.0);
            luminance(info.badge_top) + (luminance(info.badge_bottom) - luminance(info.badge_top)) * f
        } else {
            edge
        };
        mask[i] = if cut { a * ((luminance(c) - back).abs() * 3.5).clamp(0.0, 1.0) } else { a };
    }
    // Softness in proportion to the visible icon.
    let size = (bx1 - bx0).max(by1 - by0).max(8.0);
    if style == IconStyle::Soft {
        return soft_pixels(&col, &mask, w, h, size, dark);
    }
    if style == IconStyle::Clay {
        return clay_pixels(&col, &alpha, &mask, w, h, size, cut, surface);
    }
    glass_pixels(&col, &alpha, &mask, w, h, size, by0, by1 - by0, cut, style == IconStyle::GlassColor, dark)
}

/// Apple's Liquid Glass, rebuilt from the glyph (`mask`, from `restyle_pixels`), lit from the
/// top left. A lightly blurred copy of the glyph gives the crisp bright edge where its sides
/// face the light; a softer one its gentle curve; a much softer one, dropped a little, the
/// shadow it casts, so it floats.
/// - clear (`colour` false): the glyph alone, as nearly white glass with a hint of its colour;
///   never shaded dark, it only gets clearer where it curves away;
/// - colour: the glyph keeps its colours as coloured glass (a full-square icon loses its
///   background, which the tile, in that colour, stands in for), with bright rims and a shadow.
/// `top` and `tall`: where the visible icon starts and how tall it is (pixels).
/// Premultiplied BGRA.
#[allow(clippy::too_many_arguments)]
fn glass_pixels(col: &[[f32; 3]], alpha: &[f32], mask: &[f32], w: usize, h: usize, size: f32, top: f32, tall: f32, cut: bool, colour: bool, dark: bool) -> Vec<u8> {
    let n = w * h;
    // Coloured glass needs bolder rims and shadow to read once the icon is shrunk to the dock.
    let k = |clear: f32, coloured: f32| (size * if colour { coloured } else { clear }).round().max(1.0) as usize;
    let (rc, rs, rsh, drop) = (k(0.012, 0.028), k(0.03, 0.06), k(0.04, 0.06), k(0.03, 0.045));
    let crisp = blur(mask, w, h, rc);
    let soft = blur(&blur(mask, w, h, rs), w, h, rs);
    let shadow = blur(&blur(mask, w, h, rsh), w, h, rsh);
    // Coloured glass casts a chromatic shadow: a deep tone of the glyph's own colour nearby
    // (its colour blurred like the shadow, then divided by the shadow).
    let tint: Vec<[f32; 3]> = if colour {
        let ch = |k: usize| blur(&blur(&(0..n).map(|i| col[i][k] * mask[i]).collect::<Vec<_>>(), w, h, rsh), w, h, rsh);
        let (r, g, b) = (ch(0), ch(1), ch(2));
        (0..n).map(|i| {
            let s = shadow[i].max(1e-4);
            [(r[i] / s).min(1.0) * 0.15, (g[i] / s).min(1.0) * 0.15, (b[i] / s).min(1.0) * 0.15]
        }).collect()
    } else {
        Vec::new()
    };
    // How squarely a spot faces the light: about 1 on an edge facing it, -1 on one facing away,
    // 0 on flat parts. `k` undoes the blur's spreading of the edge. Clear glass is lit from the
    // top left; coloured glass mostly from above, as Apple's icons are, a little from the left
    // so its sides catch some light too.
    let facing = |map: &[f32], x: usize, y: usize, k: f32| -> (f32, f32) {
        let gx = (map[y * w + (x + 1).min(w - 1)] - map[y * w + x.saturating_sub(1)]) * k;
        let gy = (map[(y + 1).min(h - 1) * w + x] - map[y.saturating_sub(1) * w + x]) * k;
        let face = if colour { gy * 0.9 + gx * 0.45 } else { (gx + gy) * std::f32::consts::FRAC_1_SQRT_2 };
        (face, (gx * gx + gy * gy).sqrt().min(1.0))
    };
    let (kc, ks) = ((2 * rc + 1) as f32 / 2.0, (2 * rs + 1) as f32 / 2.0);
    // The wide glow's map (coloured glass only): about 4 dock pixels across.
    let rw = k(0.06, 0.06);
    let wide = if colour { blur(&blur(mask, w, h, rw), w, h, rw) } else { Vec::new() };
    let kw = (2 * rw + 1) as f32 / 2.0;
    let white = [1.0f32; 3];
    let mix3 = |a: [f32; 3], b: [f32; 3], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
    let shade = match (colour, dark) {
        (true, true) => 0.65,
        (true, false) => 0.45,
        (false, true) => 0.40,
        (false, false) => 0.30,
    };
    let mut out = vec![0u8; n * 4];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let m = mask[i];
            let s = if y >= drop { shadow[(y - drop) * w + x] } else { 0.0 };
            if m <= 0.0 && s <= 0.0 && alpha[i] <= 0.0 {
                continue;
            }
            let (face, edge) = facing(&crisp, x, y, kc);
            let (curve, _) = facing(&soft, x, y, ks);
            let hl = (face.max(0.0) * 1.2).min(1.0) * m;
            let rim = edge * m * 0.35;
            let (c, a) = if colour {
                // Coloured glass: lighter towards its top, a little see-through towards its
                // bottom (the tile's colour shows through), a gentle bulge, and a bright rim all
                // round, strongest on its top edges and again, fainter, on its bottom ones, where
                // light passing through the glass gathers.
                // As Apple's Icon Composer draws it: besides the thin rims, a wide soft glow just
                // inside the top edges (fainter inside the bottom ones) and slightly darker sides.
                let g = if cut { m } else { alpha[i] };
                let t = ((y as f32 - top) / tall.max(1.0)).clamp(0.0, 1.0);
                let spec = (face.max(0.0) * 1.3 + (-face).max(0.0) * 0.75).min(1.0) * m;
                let gyw = (wide[(y + 1).min(h - 1) * w + x] - wide[y.saturating_sub(1) * w + x]) * kw;
                let glow = (gyw.max(0.0) + (-gyw).max(0.0) * 0.5).min(1.0) * m * 0.4;
                let gxc = (crisp[y * w + (x + 1).min(w - 1)] - crisp[y * w + x.saturating_sub(1)]) * kc;
                let gyc = (crisp[(y + 1).min(h - 1) * w + x] - crisp[y.saturating_sub(1) * w + x]) * kc;
                let side = (gxc.abs() - gyc.abs()).max(0.0).min(1.0) * m;
                let mut c = mix3(col[i], white, 0.24 * (1.0 - t));
                c = mix3(c, white, (curve.max(0.0) * 0.35).min(0.35) * m);
                c = mix3(c, white, glow);
                c = [c[0] * (1.0 - 0.22 * side), c[1] * (1.0 - 0.22 * side), c[2] * (1.0 - 0.22 * side)];
                c = mix3(c, white, spec.max(edge * m * 0.3) * 0.9);
                let mut a = g * if cut { 0.95 - 0.3 * t } else { 1.0 - 0.12 * t };
                a += spec * 0.8 * (1.0 - a);
                // Over its chromatic shadow, which shows only outside the glyph.
                let sa = s * shade * (1.0 - g);
                let total = a + sa * (1.0 - a);
                if total <= 0.0 {
                    continue;
                }
                let st = if y >= drop { tint[(y - drop) * w + x] } else { [0.0; 3] };
                let under = sa * (1.0 - a);
                ([(c[0] * a + st[0] * under) / total, (c[1] * a + st[1] * under) / total, (c[2] * a + st[2] * under) / total], total)
            } else {
                let mut c = mix3(col[i], white, 0.85);
                c = mix3(c, white, (curve.max(0.0) * 0.5).min(1.0) * m);
                c = mix3(c, white, hl.max(rim));
                let mut a = m * if dark { 0.82 } else { 0.9 };
                a *= 1.0 - 0.22 * (-curve).clamp(0.0, 1.0);
                a += hl * (1.0 - a);
                // Over its shadow (black), which shows only outside the glyph.
                let sa = s * shade * (1.0 - m);
                let total = a + sa * (1.0 - a);
                if total <= 0.0 {
                    continue;
                }
                ([c[0] * a / total, c[1] * a / total, c[2] * a / total], total)
            };
            let a = a.clamp(0.0, 1.0);
            let o = &mut out[i * 4..i * 4 + 4];
            o[0] = (c[2].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[1] = (c[1].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[2] = (c[0].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[3] = (a * 255.0).round() as u8;
        }
    }
    out
}

/// Soft 3D (neumorphism): the glyph alone, raised out of its tile like the tile is out of the
/// dock, lit from the top left. Neumorphism lives on contrast it doesn't have, so the glyph is
/// clear: light in dark mode, dark in light mode, plain (no app colour), its own light and dark
/// parts kept as lighter and darker tones; a crisp lit edge on its top-left sides and a shaded one on its
/// bottom-right sides; and, outside it, a soft dark shadow to the bottom right and a soft light
/// one to the top left. Premultiplied BGRA.
fn soft_pixels(col: &[[f32; 3]], mask: &[f32], w: usize, h: usize, size: f32, dark: bool) -> Vec<u8> {
    let n = w * h;
    let px = |f: f32| (size * f).round().max(1.0) as usize;
    let (rc, rsh, off) = (px(0.022), px(0.035), px(0.03));
    let crisp = blur(mask, w, h, rc);
    let soft = blur(&blur(mask, w, h, rsh), w, h, rsh);
    let k = (2 * rc + 1) as f32 / 2.0;
    let ink = if dark { 0.92 } else { 0.30 };
    let (dark_a, light_a) = if dark { (0.60, 0.10) } else { (0.22, 0.85) };
    let mix3 = |a: [f32; 3], b: [f32; 3], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
    let mut out = vec![0u8; n * 4];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let m = mask[i];
            // The shadow lies to the bottom right (its shape moved down-right), the light to
            // the top left.
            let sd = if x >= off && y >= off { soft[(y - off) * w + x - off] } else { 0.0 };
            let sl = if x + off < w && y + off < h { soft[(y + off) * w + x + off] } else { 0.0 };
            let (sa, la) = (sd * dark_a * (1.0 - m), sl * light_a * (1.0 - m));
            if m <= 0.0 && sa <= 0.0 && la <= 0.0 {
                continue;
            }
            let gx = (crisp[y * w + (x + 1).min(w - 1)] - crisp[y * w + x.saturating_sub(1)]) * k;
            let gy = (crisp[(y + 1).min(h - 1) * w + x] - crisp[y.saturating_sub(1) * w + x]) * k;
            let face = (gx + gy) * std::f32::consts::FRAC_1_SQRT_2;
            // Its own parts stay apart: lighter parts of the icon a little lighter.
            let detail = 0.7 + 0.3 * luminance(col[i]);
            // Plain, without the app's colour, as neumorphic icons are.
            let mut c = [ink * detail; 3];
            c = mix3(c, [1.0; 3], (face.max(0.0) * 0.75).min(1.0) * m);
            c = mix3(c, [0.0; 3], ((-face).max(0.0) * if dark { 0.55 } else { 0.35 }).min(1.0) * m);
            // Glyph over its two shadows (white light over the black shadow where they meet).
            let under_a = sa + la * (1.0 - sa);
            let under_c = if under_a > 0.0 { la / under_a } else { 0.0 };
            let a = m + under_a * (1.0 - m);
            if a <= 0.0 {
                continue;
            }
            let u = under_a * (1.0 - m);
            let c = [(c[0] * m + under_c * u) / a, (c[1] * m + under_c * u) / a, (c[2] * m + under_c * u) / a];
            let a = a.clamp(0.0, 1.0);
            let o = &mut out[i * 4..i * 4 + 4];
            o[0] = (c[2].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[1] = (c[1].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[2] = (c[0].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[3] = (a * 255.0).round() as u8;
        }
    }
    out
}

/// Soft 3D (clay): the glyph inflated like a soft cushion of clay, lit from above (a little from the
/// left). A wide blur of the glyph is its height, so it bulges most in the middle of each stroke:
/// - faces turned to the light are lighter (matte: no shine);
/// - those turned away are shaded in a deeper tone of its own colour (a full-square icon's glyph
///   picks up some of the tile's colour, `back`, there, as light bounces off the tile);
/// - its edges, where it curves down onto the tile, a little darker all round.
/// It sits on the tile over a soft shadow in a deep tone of the tile's colour. A full-square icon
/// keeps only its glyph (the tile stands in for its background). Premultiplied BGRA.
#[allow(clippy::too_many_arguments)]
fn clay_pixels(col: &[[f32; 3]], alpha: &[f32], mask: &[f32], w: usize, h: usize, size: f32, cut: bool, back: [f32; 3]) -> Vec<u8> {
    let n = w * h;
    let px = |f: f32| (size * f).round().max(1.0) as usize;
    // Big enough to still show once the icon is shrunk to dock size.
    let (rp, rsh, drop) = (px(0.075), px(0.05), px(0.05));
    let height = blur(&blur(mask, w, h, rp), w, h, rp);
    let shadow = blur(&blur(mask, w, h, rsh), w, h, rsh);
    // Undo the blur's spreading, so the steepest slope is about 1, then puff it up.
    let k = (2 * rp + 1) as f32 / 2.0 * 1.8;
    let norm = |x: f32, y: f32, z: f32| {
        let len = (x * x + y * y + z * z).sqrt();
        (x / len, y / len, z / len)
    };
    let (lx, ly, lz) = norm(-0.35, -0.9, 1.0);
    let mix3 = |a: [f32; 3], b: [f32; 3], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t];
    let shade = [back[0] * 0.30, back[1] * 0.30, back[2] * 0.30];
    let mut out = vec![0u8; n * 4];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let m = mask[i];
            let g = if cut { m } else { alpha[i] };
            let s = if y >= drop { shadow[(y - drop) * w + x] } else { 0.0 };
            let sa = s * 0.55 * (1.0 - g);
            if g <= 0.0 && sa <= 0.0 {
                continue;
            }
            let gx = (height[y * w + (x + 1).min(w - 1)] - height[y * w + x.saturating_sub(1)]) * k;
            let gy = (height[(y + 1).min(h - 1) * w + x] - height[y.saturating_sub(1) * w + x]) * k;
            let (nx, ny, nz) = norm(-gx, -gy, 1.0);
            // How much more (or less) this spot faces the light than a flat one.
            let lit = nx * lx + ny * ly + nz * lz - lz;
            let mut c = col[i];
            if lit > 0.0 {
                c = mix3(c, [1.0; 3], (lit * 1.6).min(0.45) * m);
            } else {
                let deep = mix3([c[0] * 0.55, c[1] * 0.55, c[2] * 0.55], back, if cut { 0.35 } else { 0.0 });
                c = mix3(c, deep, ((-lit) * 1.8).min(1.0) * m);
            }
            // Darker where it curves down onto the tile.
            let edge = (1.0 - height[i] * 1.6).clamp(0.0, 1.0) * m;
            c = mix3(c, [c[0] * 0.7, c[1] * 0.7, c[2] * 0.7], edge * 0.5);
            // Glyph over its shadow, which shows only outside it.
            let a = g + sa * (1.0 - g);
            if a <= 0.0 {
                continue;
            }
            let c = mix3(shade, c, g / a);
            let a = a.clamp(0.0, 1.0);
            let o = &mut out[i * 4..i * 4 + 4];
            o[0] = (c[2].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[1] = (c[1].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[2] = (c[0].clamp(0.0, 1.0) * a * 255.0).round() as u8;
            o[3] = (a * 255.0).round() as u8;
        }
    }
    out
}

/// The least (or with `most`, the greatest) value within `r` pixels of each, across and down:
/// shrinking or growing shapes.
fn spread_min_max(src: &[f32], w: usize, h: usize, r: usize, most: bool) -> Vec<f32> {
    let pick = |a: f32, b: f32| if most { a.max(b) } else { a.min(b) };
    let start = if most { f32::MIN } else { f32::MAX };
    let mut tmp = vec![0.0f32; src.len()];
    for y in 0..h {
        for x in 0..w {
            tmp[y * w + x] = (x.saturating_sub(r)..(x + r + 1).min(w)).fold(start, |v, xx| pick(v, src[y * w + xx]));
        }
    }
    let mut out = vec![0.0f32; src.len()];
    for y in 0..h {
        for x in 0..w {
            out[y * w + x] = (y.saturating_sub(r)..(y + r + 1).min(h)).fold(start, |v, yy| pick(v, tmp[yy * w + x]));
        }
    }
    out
}

/// A box blur of radius `r` (rows, then columns).
fn blur(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    let mut tmp = vec![0.0f32; src.len()];
    let mut out = vec![0.0f32; src.len()];
    let k = (2 * r + 1) as f32;
    for y in 0..h {
        let row = &src[y * w..y * w + w];
        let mut sum: f32 = (0..=r).map(|x| row[x.min(w - 1)]).sum::<f32>() + row[0] * r as f32;
        for x in 0..w {
            tmp[y * w + x] = sum / k;
            let add = row[(x + r + 1).min(w - 1)];
            let sub = row[x.saturating_sub(r)];
            sum += add - sub;
        }
    }
    for x in 0..w {
        let at = |y: usize| tmp[y.min(h - 1) * w + x];
        let mut sum: f32 = (0..=r).map(at).sum::<f32>() + at(0) * r as f32;
        for y in 0..h {
            out[y * w + x] = sum / k;
            sum += at(y + r + 1) - at(y.saturating_sub(r));
        }
    }
    out
}

#[cfg(test)]
mod tests_support {
    /// A 64×64 transparent icon with a plus sign in `c` (premultiplied BGRA).
    pub fn plus(c: [u8; 3]) -> Vec<u8> {
        let mut px = vec![0u8; 64 * 64 * 4];
        for y in 0..64 {
            for x in 0..64 {
                let on = ((26..38).contains(&x) && (12..52).contains(&y)) || ((12..52).contains(&x) && (26..38).contains(&y));
                if on {
                    let i = (y * 64 + x) * 4;
                    px[i..i + 4].copy_from_slice(&[c[2], c[1], c[0], 255]);
                }
            }
        }
        px
    }

    /// Unpremultiplied (rgb, alpha) at (x, y) of a 64-wide picture.
    pub fn at(px: &[u8], x: usize, y: usize) -> ([f32; 3], f32) {
        let p = &px[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4];
        let a = p[3] as f32 / 255.0;
        if a <= 0.0 {
            return ([0.0; 3], 0.0);
        }
        ([p[2] as f32 / 255.0 / a, p[1] as f32 / 255.0 / a, p[0] as f32 / 255.0 / a], a)
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;

    #[test]
    fn from_setting_glass() {
        assert_eq!(IconStyle::from_setting("glass"), IconStyle::Glass);
        assert_eq!(IconStyle::from_setting("glass-color"), IconStyle::GlassColor);
        assert_eq!(IconStyle::from_setting("Glass Colour"), IconStyle::GlassColor);
        assert!(IconStyle::ALL.contains(&(IconStyle::Glass, "glass", "Liquid glass (clear)")));
        assert!(IconStyle::ALL.contains(&(IconStyle::GlassColor, "glass-color", "Liquid glass (colour)")));
    }

    #[test]
    fn clear_glass_logo_reads_white() {
        let px = plus([0, 0, 0]);
        let info = analyze(&px, 64, 64).unwrap();
        assert!(!info.full_bleed && !info.badge);
        for dark in [true, false] {
            let out = restyle_pixels(&px, 64, 64, &info, IconStyle::Glass, [1.0; 3], dark);
            let (c, a) = at(&out, 32, 32);
            assert!(luminance(c) > 0.8, "centre luminance {} (dark {dark})", luminance(c));
            assert!(a > 0.5, "centre alpha {a}");
        }
    }

    #[test]
    fn clear_glass_casts_shadow() {
        let px = plus([0, 0, 0]);
        let info = analyze(&px, 64, 64).unwrap();
        let out = restyle_pixels(&px, 64, 64, &info, IconStyle::Glass, [1.0; 3], true);
        // Just under the plus's right arm, outside the logo.
        let (c, a) = at(&out, 46, 39);
        assert!(a > 0.0, "no shadow under the logo");
        assert!(luminance(c) < 0.3, "shadow luminance {}", luminance(c));
        // And none above it.
        assert!(at(&out, 46, 22).1 < a);
    }

    #[test]
    fn colour_glass_keeps_colour() {
        let px = plus([255, 0, 0]);
        let info = analyze(&px, 64, 64).unwrap();
        let out = restyle_pixels(&px, 64, 64, &info, IconStyle::GlassColor, [1.0; 3], true);
        let (c, a) = at(&out, 32, 32);
        assert!(c[0] > 2.0 * c[1] && a > 0.9, "centre {c:?} {a}");
        // The top-left edge catches the light.
        let (e, _) = at(&out, 13, 27);
        assert!(e[1] > c[1] + 0.15, "edge not lit: {e:?}");
        // So does the far (bottom right) edge, more faintly.
        let (f, _) = at(&out, 50, 36);
        assert!(f[1] > c[1] + 0.1, "far edge not lit: {f:?}");
        // Lighter at the top of the logo than at its bottom.
        assert!(at(&out, 32, 14).0[1] > at(&out, 32, 49).0[1]);
        // Its shadow, under the right arm, is a deep red, not black.
        let (s, sa) = at(&out, 46, 39);
        assert!(sa > 0.0 && s[0] > 0.05 && s[0] < 0.3 && s[0] > 3.0 * s[1] + 0.03, "shadow {s:?} {sa}");
    }
}

#[cfg(test)]
mod soft_tests {
    use super::tests_support::*;
    use super::*;

    #[test]
    fn soft_glyph_reads_and_casts_both_shadows() {
        let px = plus([0, 0, 0]);
        let info = analyze(&px, 64, 64).unwrap();
        let d = restyle_pixels(&px, 64, 64, &info, IconStyle::Soft, [0.2; 3], true);
        // A light glyph in dark mode, a dark one in light mode.
        assert!(luminance(at(&d, 32, 32).0) > 0.6);
        let l = restyle_pixels(&px, 64, 64, &info, IconStyle::Soft, [0.9; 3], false);
        assert!(luminance(at(&l, 32, 32).0) < 0.45);
        // Dark shadow just below-right of the right arm; light just above-left of the left arm.
        let (s, sa) = at(&d, 53, 39);
        assert!(sa > 0.05 && luminance(s) < 0.2, "shadow {s:?} {sa}");
        let (g, ga) = at(&l, 11, 25);
        assert!(ga > 0.05 && luminance(g) > 0.8, "light {g:?} {ga}");
    }
}

#[cfg(test)]
mod clay_tests {
    use super::tests_support::*;
    use super::*;

    #[test]
    fn clay_glyph_is_puffy_and_keeps_colour() {
        assert_eq!(IconStyle::from_setting("clay"), IconStyle::Clay);
        assert_eq!(IconStyle::from_setting("soft"), IconStyle::Soft);
        let px = plus([200, 60, 60]);
        let info = analyze(&px, 64, 64).unwrap();
        let out = restyle_pixels(&px, 64, 64, &info, IconStyle::Clay, [0.0; 3], true);
        // Keeps its colour in the middle of a stroke.
        let (c, a) = at(&out, 32, 20);
        assert!(c[0] > 1.8 * c[1] && a > 0.9, "middle {c:?}");
        // Lit near its top edge, shaded near its bottom edge.
        assert!(luminance(at(&out, 32, 13).0) > luminance(at(&out, 32, 50).0) + 0.1);
        // A soft shadow under it.
        let (s, sa) = at(&out, 46, 39);
        assert!(sa > 0.05 && luminance(s) < 0.1, "shadow {s:?} {sa}");
        // On a blue tile its shadow is a deep blue, not grey.
        let out = restyle_pixels(&px, 64, 64, &info, IconStyle::Clay, [0.2, 0.3, 0.9], true);
        let (s, sa) = at(&out, 46, 39);
        assert!(sa > 0.05 && s[2] > 2.0 * s[0] + 0.03, "blue shadow {s:?} {sa}");
    }
}

#[cfg(test)]
mod mono_tests {
    use super::tests_support::*;
    use super::*;

    /// A plus whose upper arm is dark blue and the rest light yellow, like a folder's tab.
    fn two_part_plus() -> Vec<u8> {
        let mut px = plus([240, 200, 60]);
        for y in 12..26 {
            for x in 26..38 {
                let i = (y * 64 + x) * 4;
                px[i..i + 4].copy_from_slice(&[150, 60, 30, 255]);
            }
        }
        px
    }

    #[test]
    fn mono_keeps_inner_detail_as_tones() {
        assert_eq!(IconStyle::from_setting("mono"), IconStyle::Mono);
        let px = two_part_plus();
        let info = analyze(&px, 64, 64).unwrap();
        let ink = [[0.98; 3], [0.82; 3]];
        // On a dark tile the light part gets the strongest ink, the dark part faint.
        let g = glyph_pixels(&px, 64, 64, &info, ink, false, true);
        let (light, la) = at(&g.px, 32, 32);
        let (_, da) = at(&g.px, 32, 18);
        assert!(la > 0.9 && da < 0.45 && da > 0.2, "tones {la} {da}");
        assert!(luminance(light) > 0.7, "ink {light:?}");
        // On a light tile the other way round.
        let g = glyph_pixels(&px, 64, 64, &info, ink, false, false);
        assert!(at(&g.px, 32, 18).1 > 0.9 && at(&g.px, 32, 32).1 < 0.45);
        // Fading a little toward the bottom.
        let g = glyph_pixels(&px, 64, 64, &info, ink, false, true);
        assert!(luminance(at(&g.px, 32, 50).0) < luminance(at(&g.px, 32, 30).0));
        // Its box is the plus's.
        assert_eq!(g.bbox, [12.0, 12.0, 52.0, 52.0]);
    }

    #[test]
    fn material_is_two_tone_with_a_gap_between_parts() {
        let px = two_part_plus();
        let info = analyze(&px, 64, 64).unwrap();
        let g = glyph_pixels(&px, 64, 64, &info, [[0.9; 3]; 2], true, true);
        let (_, la) = at(&g.px, 32, 34);
        let (_, da) = at(&g.px, 32, 16);
        assert!(la > 0.95 && (0.4..0.55).contains(&da), "tones {la} {da}");
        // A thin gap where the two parts meet.
        let seam = (24..28).map(|y| at(&g.px, 32, y).1).fold(1.0f32, f32::min);
        assert!(seam < 0.25, "seam {seam}");
        // Flat: no fade toward the bottom.
        assert!((at(&g.px, 32, 50).0[0] - at(&g.px, 32, 34).0[0]).abs() < 0.01);
    }

    #[test]
    fn palettes_follow_mode_and_colour() {
        assert_eq!(IconTint::from_setting("accent"), IconTint::Accent);
        assert_eq!(IconTint::from_setting("app"), IconTint::App);
        assert_eq!(IconTint::from_setting(""), IconTint::Auto);
        assert_eq!(IconTint::App.setting(), "app");
        let blue = oklch([0.1, 0.4, 0.9]);
        let hue = Some((blue[1], blue[2]));
        for style in [IconStyle::Mono, IconStyle::Material] {
            // Dark mode: a deep tile and light ink; light mode the other way round.
            let d = glyph_palette(style, hue, true);
            assert!(luminance(d.tile[0]) < 0.3 && luminance(d.ink[0]) > 0.75, "{style:?} dark");
            let l = glyph_palette(style, hue, false);
            assert!(luminance(l.tile[1]) > 0.85 && luminance(l.ink[0]) < 0.4, "{style:?} light");
            // Tinted: blue, not grey.
            assert!(d.ink[0][2] > d.ink[0][0] + 0.03 && l.tile[1][2] > l.tile[1][0] + 0.02, "{style:?} tint");
            // Plain: grey.
            let p = glyph_palette(style, None, true);
            assert!((p.ink[0][0] - p.ink[0][2]).abs() < 0.01);
        }
        // The icon's own colour is found, and a grey icon has none.
        let h = icon_hue(&plus([200, 30, 30])).unwrap();
        assert!(h.1.abs() < 0.8, "red hue {}", h.1);
        assert!(icon_hue(&plus([120, 120, 120])).is_none());
        // OKLCh round trip.
        let back = tone(blue[0], blue[1], blue[2]);
        assert!((back[0] - 0.1).abs() < 0.01 && (back[2] - 0.9).abs() < 0.01, "{back:?}");
    }

    #[test]
    fn old_3d_setting_falls_back_to_flat() {
        assert_eq!(IconStyle::from_setting("3d"), IconStyle::Flat);
        assert!(IconStyle::ALL.iter().all(|(_, key, _)| *key != "3d"));
    }
}

/// A picture of the tile styles for real icons, to look them over side by side (not a check:
/// run it by hand with `cargo test --release style_sheet -- --ignored`). It draws each icon in
/// HARBOR_SHEET_ICONS (paths split by `|`) in each style of HARBOR_SHEET_STYLES (settings split
/// by `,`), a row per style in dark mode and then in light mode, at HARBOR_SHEET_PX pixels, and
/// saves it as a bitmap to HARBOR_SHEET_OUT.
#[cfg(test)]
mod sheet {
    use super::*;
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    #[test]
    #[ignore]
    fn style_sheet() {
        let Ok(out) = std::env::var("HARBOR_SHEET_OUT") else { return };
        let var = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.into());
        let paths: Vec<String> = var("HARBOR_SHEET_ICONS", "").split('|').filter(|s| !s.trim().is_empty()).map(String::from).collect();
        // Each "style" or "style:tint".
        let styles: Vec<(IconStyle, IconTint)> = var("HARBOR_SHEET_STYLES", "flat,mono,3d,material")
            .split(',')
            .map(|s| {
                let (style, tint) = s.split_once(':').unwrap_or((s, "auto"));
                (IconStyle::from_setting(style), IconTint::from_setting(tint))
            })
            .collect();
        let shape = IconShape::from_setting(&var("HARBOR_SHEET_SHAPE", "squircle"));
        let px: f32 = var("HARBOR_SHEET_PX", "96").parse().unwrap_or(96.0);
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let ui = UISettings::new().unwrap();
            let accent = |k: UIColorType| ui.GetColorValue(k).map(|c| [c.R as f32 / 255.0, c.G as f32 / 255.0, c.B as f32 / 255.0]).unwrap();
            let icons: Vec<(Vec<u8>, u32, u32)> = paths.iter().filter_map(|p| crate::apps::load_icon(p, 256)).collect();
            assert!(!icons.is_empty(), "no icons loaded");
            // HARBOR_SHEET_DUMP: a folder to save each icon as it was loaded, to look at.
            if let Ok(dir) = std::env::var("HARBOR_SHEET_DUMP") {
                for (k, (p, w, h)) in icons.iter().enumerate() {
                    std::fs::write(format!("{dir}/icon{k}.bmp"), bmp(*w, *h, p)).unwrap();
                }
            }
            let d3d = create_d3d_device().unwrap();
            let dxgi: IDXGIDevice = d3d.cast().unwrap();
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let device = factory.CreateDevice(&dxgi).unwrap();
            let ctx = device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).unwrap();
            let cell = (px * 1.3).round();
            let (cols, rows) = (icons.len() as u32, styles.len() as u32 * 2);
            let (bw, bh) = ((cell as u32) * cols, (cell as u32) * rows);
            let props = |options| D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: options,
                colorContext: ManuallyDrop::new(None),
            };
            let target = ctx.CreateBitmap(D2D_SIZE_U { width: bw, height: bh }, None, 0, &props(D2D1_BITMAP_OPTIONS_TARGET)).unwrap();
            ctx.SetTarget(&target);
            ctx.SetDpi(96.0, 96.0);
            ctx.BeginDraw();
            for (row, (dark, (style, tint))) in [true, false].iter().flat_map(|d| styles.iter().map(move |s| (*d, *s))).enumerate() {
                let y = row as f32 * cell;
                // The dock's glass, roughly: dark grey in dark mode, pale in light mode.
                let back = if dark { D2D1_COLOR_F { r: 0.12, g: 0.12, b: 0.13, a: 1.0 } } else { D2D1_COLOR_F { r: 0.90, g: 0.90, b: 0.92, a: 1.0 } };
                let brush = ctx.CreateSolidColorBrush(&back, None).unwrap();
                ctx.FillRectangle(&D2D_RECT_F { left: 0.0, top: y, right: bw as f32, bottom: y + cell }, &brush);
                let accent = accent(if dark { UIColorType::AccentLight2 } else { UIColorType::AccentDark1 });
                for (col, (pixels, w, h)) in icons.iter().enumerate() {
                    let spill = tile_spill(px, style);
                    let x = col as f32 * cell + (cell - px) / 2.0 - spill;
                    let top = y + (cell - px) / 2.0 - spill;
                    if style == IconStyle::Freeform {
                        continue;
                    }
                    let info = analyze(pixels, *w, *h).unwrap();
                    draw_tile(&ctx, (x, top), pixels, *w, *h, px, shape, None, style, tint, &info, dark, accent).unwrap();
                }
            }
            ctx.EndDraw(None, None).unwrap();
            let cpu = ctx.CreateBitmap(D2D_SIZE_U { width: bw, height: bh }, None, 0, &props(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW)).unwrap();
            cpu.CopyFromBitmap(None, &target, None).unwrap();
            let map = cpu.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let mut pixels = Vec::with_capacity((bw * bh * 4) as usize);
            for y in 0..bh {
                pixels.extend_from_slice(std::slice::from_raw_parts(map.bits.add((y * map.pitch) as usize), (bw * 4) as usize));
            }
            cpu.Unmap().unwrap();
            std::fs::write(&out, bmp(bw, bh, &pixels)).unwrap();
        }
    }

    /// A 32-bit, top-down .bmp file of `w` by `h` BGRA pixels.
    fn bmp(w: u32, h: u32, px: &[u8]) -> Vec<u8> {
        let mut file = Vec::new();
        file.extend_from_slice(b"BM");
        for v in [54 + w * h * 4, 0, 54, 40] {
            file.extend_from_slice(&v.to_le_bytes());
        }
        file.extend_from_slice(&(w as i32).to_le_bytes());
        file.extend_from_slice(&(-(h as i32)).to_le_bytes());
        file.extend_from_slice(&1u16.to_le_bytes());
        file.extend_from_slice(&32u16.to_le_bytes());
        for v in [0u32, w * h * 4, 2835, 2835, 0, 0] {
            file.extend_from_slice(&v.to_le_bytes());
        }
        file.extend_from_slice(&px[..(w * h * 4) as usize]);
        file
    }
}

#[cfg(test)]
mod look_tests {
    use super::*;

    #[test]
    fn card_shapes_change_the_key_and_none_is_todays() {
        assert_eq!(cards_key(&[]), 0);
        let a = [D2D_RECT_F { left: 0.0, top: 0.0, right: 100.0, bottom: 60.0 }];
        let b = [D2D_RECT_F { left: 0.0, top: 0.0, right: 100.0, bottom: 70.0 }];
        assert_ne!(cards_key(&a), 0);
        assert_ne!(cards_key(&a), cards_key(&b));
        assert_eq!(cards_key(&a), cards_key(&a.clone()));
    }
    use crate::look::Family;

    #[test]
    fn classic_and_windows_clocks_are_todays() {
        for f in [Family::Classic, Family::Windows] {
            assert_eq!(clock_style(f), (12.5, DWRITE_FONT_WEIGHT_NORMAL, 12.5));
        }
    }

    #[test]
    fn apple_clock_is_a_bold_time_over_a_12px_date() {
        assert_eq!(clock_style(Family::Apple), (15.0, DWRITE_FONT_WEIGHT_BOLD, 12.0));
    }

    #[test]
    fn classic_label_is_todays_dark_pill_even_in_light_mode() {
        let l = label_style(Family::Classic, true);
        assert_eq!((l.bg, l.fg, l.pill), ((0.12, 0.12, 0.13, 0.88), (1.0, 1.0, 1.0, 0.96), true));
    }

    #[test]
    fn apple_label_turns_white_in_light_mode_and_windows_has_small_corners() {
        let a = label_style(Family::Apple, true);
        assert_eq!((a.bg.0, a.fg.0), (1.0, 0.0));
        let w = label_style(Family::Windows, false);
        assert!(!w.pill);
        assert_eq!(w.bg, (0.17, 0.17, 0.17, 0.96));
    }
}
