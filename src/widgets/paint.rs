//! Drawing shared by the widgets: text, icons, small bars and the hover pill, in the dock's
//! ink (white, or black on light glass), sized with the dock.

use super::Ctx;
use windows::Graphics::SizeInt32;
use windows::UI::Composition::CompositionDrawingSurface;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::core::*;

/// Text faces: the dock's bold and regular text, and the Windows icon font.
#[derive(Clone, Copy, PartialEq)]
pub enum Face {
    Bold,
    Text,
    Icon,
    /// Colour pictures (the weather).
    Emoji,
}

fn format(dwrite: &IDWriteFactory, face: Face, size: f32) -> Result<IDWriteTextFormat> {
    let (family, weight) = match face {
        Face::Bold => (w!("Segoe UI Variable Display"), DWRITE_FONT_WEIGHT_SEMI_BOLD),
        Face::Text => (w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_NORMAL),
        Face::Icon => (w!("Segoe Fluent Icons"), DWRITE_FONT_WEIGHT_NORMAL),
        Face::Emoji => (w!("Segoe UI Emoji"), DWRITE_FONT_WEIGHT_NORMAL),
    };
    unsafe {
        let f = dwrite.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))?;
        f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        // Text that doesn't fit ends in "…" rather than being cut off mid-letter.
        if face != Face::Icon {
            let sign = dwrite.CreateEllipsisTrimmingSign(&f)?;
            f.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }, &sign)?;
        }
        Ok(f)
    }
}

/// How wide `t` is (pixels) at `size` pixels (already scaled).
pub fn measure(ctx: &Ctx, t: &str, face: Face, size: f32) -> f32 {
    let dwrite = ctx.gfx.dwrite();
    let Ok(f) = format(&dwrite, face, size) else { return 0.0 };
    let wide: Vec<u16> = t.encode_utf16().collect();
    unsafe {
        let Ok(layout) = dwrite.CreateTextLayout(&wide, &f, 10_000.0, 1_000.0) else { return 0.0 };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = layout.GetMetrics(&mut m);
        m.widthIncludingTrailingWhitespace
    }
}

/// The first of `choices` (longest first) that fits in `room` pixels, else the last (it ends in
/// "…" when drawn).
pub fn fit<'a>(ctx: &Ctx, choices: &'a [String], face: Face, size: f32, room: f32) -> &'a str {
    choices.iter().find(|c| measure(ctx, c, face, size) <= room).or(choices.last()).map(String::as_str).unwrap_or("")
}

/// A widget's picture being drawn. Positions are the widget's own pixels.
pub struct Paint<'a> {
    pub d: &'a ID2D1DeviceContext,
    dwrite: IDWriteFactory,
    ox: f32,
    oy: f32,
    pub s: f32,
    pub h: f32,
    /// The glass's corner radius (pixels).
    r: f32,
    ink: f32,
}

impl Paint<'_> {
    fn brush(&self, c: (f32, f32, f32), a: f32) -> Result<ID2D1SolidColorBrush> {
        unsafe { self.d.CreateSolidColorBrush(&D2D1_COLOR_F { r: c.0, g: c.1, b: c.2, a }, None) }
    }

    /// The ink (white, or black on light glass).
    pub fn ink(&self) -> (f32, f32, f32) {
        (self.ink, self.ink, self.ink)
    }

    /// Text from `x`, centred on `mid` top to bottom, clipped at `right`. Returns its width.
    pub fn text(&self, t: &str, x: f32, mid: f32, right: f32, face: Face, size: f32, colour: (f32, f32, f32), a: f32) -> Result<f32> {
        let f = format(&self.dwrite, face, size)?;
        let wide: Vec<u16> = t.encode_utf16().collect();
        unsafe {
            let layout = self.dwrite.CreateTextLayout(&wide, &f, (right - x).max(1.0), size * 2.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let clip = D2D_RECT_F { left: self.ox + x, top: self.oy, right: self.ox + right, bottom: self.oy + self.h };
            self.d.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            self.d.DrawTextLayout(D2D_POINT_2F { x: self.ox + x, y: self.oy + mid - size }, &layout, &self.brush(colour, a)?, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            self.d.PopAxisAlignedClip();
            Ok(m.widthIncludingTrailingWhitespace)
        }
    }

    /// A rounded box.
    pub fn round(&self, l: f32, t: f32, r: f32, b: f32, radius: f32, colour: (f32, f32, f32), a: f32) -> Result<()> {
        let rect = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: self.ox + l, top: self.oy + t, right: self.ox + r, bottom: self.oy + b }, radiusX: radius, radiusY: radius };
        unsafe { self.d.FillRoundedRectangle(&rect, &self.brush(colour, a)?) };
        Ok(())
    }

    /// A thin bar from `x`, `w` wide, filled `frac` of the way (its fill in `colour`).
    pub fn bar(&self, x: f32, top: f32, w: f32, frac: f32, colour: (f32, f32, f32)) -> Result<()> {
        self.bar_faded(x, top, w, frac, colour, 1.0)
    }

    /// The same, `a` as opaque (fading in or out).
    pub fn bar_faded(&self, x: f32, top: f32, w: f32, frac: f32, colour: (f32, f32, f32), a: f32) -> Result<()> {
        let bh = (3.0 * self.s).round().max(2.0);
        self.draw_bar(x, top, w, bh, frac, colour, a)
    }

    /// A bar centred vertically on the text in its row.
    pub fn centered_bar(&self, x: f32, mid: f32, w: f32, frac: f32, colour: (f32, f32, f32)) -> Result<()> {
        let height = (3.0 * self.s).round().max(2.0);
        self.draw_bar(x, mid - height / 2.0, w, height, frac, colour, 1.0)
    }

    fn draw_bar(&self, x: f32, top: f32, w: f32, bh: f32, frac: f32, colour: (f32, f32, f32), a: f32) -> Result<()> {
        self.round(x, top, x + w, top + bh, bh / 2.0, self.ink(), 0.22 * a)?;
        let fw = (w * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { bh } else { 0.0 });
        if fw > 0.0 {
            self.round(x, top, x + fw, top + bh, bh / 2.0, colour, 0.95 * a)?;
        }
        Ok(())
    }

    /// The soft pill behind the part from `l` to `r` under the mouse (lighter while held down):
    /// the same gap from the glass's edge all round, its corners following the glass's (same
    /// centre, smaller by the gap), so the curves run evenly side by side.
    pub fn hover(&self, l: f32, r: f32, pressed: bool) -> Result<()> {
        let (gap, radius) = hover_shape(self.r, self.s, self.h, r - l);
        self.round(l + gap, gap, r - gap, self.h - gap, radius, self.ink(), if pressed { 0.05 } else { 0.09 })
    }
}

/// The hover pill's gap from the glass's edge and its corner radius, for glass with corners
/// `glass_r` round, `h` tall, and a part `w` wide (pixels): concentric with the glass's corners,
/// never rounder than a pill.
fn hover_shape(glass_r: f32, s: f32, h: f32, w: f32) -> (f32, f32) {
    let gap = (5.0 * s).round();
    let most = ((h - 2.0 * gap) / 2.0).min((w - 2.0 * gap) / 2.0).max(0.0);
    // Exactly concentric: on nearly square glass the pill is nearly square too.
    let r = (glass_r - gap).max(0.0).min(most);
    (gap, r)
}

/// Draws a widget `w` wide (sizing its surface), clear first; `f` paints it.
pub fn paint(ctx: &Ctx, surface: &CompositionDrawingSurface, w: f32, f: impl FnOnce(&Paint) -> Result<()>) -> Result<()> {
    unsafe {
        surface.Resize(SizeInt32 { Width: w.ceil().max(1.0) as i32, Height: ctx.h.ceil() as i32 })?;
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        let mut off = POINT::default();
        let (d, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
        d.SetDpi(96.0, 96.0);
        d.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        let p = Paint { d: &d, dwrite: ctx.gfx.dwrite(), ox: off.x as f32, oy: off.y as f32, s: ctx.s, h: ctx.h, r: ctx.radius, ink: if ctx.light { 0.0 } else { 1.0 } };
        let result = f(&p);
        drawing.end()?;
        result
    }
}

impl Paint<'_> {
    /// A picture (BGRA pixels, premultiplied) in a `side`-pixel square at (x, y), rounded.
    pub fn image(&self, px: &(Vec<u8>, u32, u32), x: f32, y: f32, side: f32, radius: f32) -> Result<()> {
        use std::mem::ManuallyDrop;
        use windows::Foundation::Numerics::Matrix3x2;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        let (pixels, iw, ih) = px;
        if *iw == 0 || *ih == 0 || pixels.len() < (iw * ih * 4) as usize {
            return Ok(());
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: ManuallyDrop::new(None),
        };
        unsafe {
            let bmp = self.d.CreateBitmap(D2D_SIZE_U { width: *iw, height: *ih }, Some(pixels.as_ptr() as *const _), iw * 4, &props)?;
            // Fitted inside the square, kept in proportion, in the middle.
            let k = side / (*iw).max(*ih) as f32;
            let (w, h) = (*iw as f32 * k, *ih as f32 * k);
            let (l, t) = (self.ox + x + (side - w) / 2.0, self.oy + y + (side - h) / 2.0);
            let b = self.d.CreateBitmapBrush(&bmp, None, None)?;
            b.SetInterpolationMode(D2D1_BITMAP_INTERPOLATION_MODE_LINEAR);
            b.SetTransform(&(Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: 0.0, M32: 0.0 } * Matrix3x2::translation(l, t)));
            let rect = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: l, top: t, right: l + w, bottom: t + h }, radiusX: radius, radiusY: radius };
            self.d.FillRoundedRectangle(&rect, &b);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::hover_shape;

    #[test]
    fn hover_pill_follows_the_glass_corners() {
        // 64 px glass, corners 16 px, scale 1: the same gap all round, curves sharing a centre.
        let (gap, r) = hover_shape(16.0, 1.0, 64.0, 200.0);
        assert!((gap + r - 16.0).abs() < 0.01, "gap {gap} + radius {r} = glass radius");
        // A pill-shaped dock: the highlight is a pill too, never rounder than half its height.
        let (gap, r) = hover_shape(32.0, 1.0, 64.0, 200.0);
        assert!((r - (64.0 - 2.0 * gap) / 2.0).abs() < 0.01);
        // Small corners stay concentric too (6 px glass: 5 px gap, 1 px curve).
        let (gap, r) = hover_shape(6.0, 1.0, 64.0, 200.0);
        assert!((gap + r - 6.0).abs() < 0.01, "gap {gap} + radius {r}");
        // Square corners: only slightly softened, not 10 px round.
        let (_, r) = hover_shape(0.0, 1.0, 64.0, 200.0);
        assert!(r <= 3.0);
        // A narrow part can't be rounder than half its width.
        let (gap, r) = hover_shape(16.0, 1.0, 64.0, 20.0);
        assert!(r <= (20.0 - 2.0 * gap) / 2.0 + 0.01);
    }
}
