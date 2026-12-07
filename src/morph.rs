//! Pop-ups grow out of what was clicked and shrink back into it.
//!
//! The glass (blur, tint, outline) starts as the clicked shape, its size and its rounded
//! corners, and stretches to the panel on a curve that settles with a slight give. The contents
//! stay still on the screen (the glass uncovers them, never squashes them) and fade in early
//! on. Closing is the opening played backwards: the contents fade out, and the glass shrinks
//! back into the shape on the mirror of the same curve, solid until it lands.
//!
//! The window is made big enough for both shapes and stays still while the glass moves (moving
//! or resizing a window every frame is what makes motion choppy). Off the panel it lets the
//! mouse through to what's below, and once the panel is open only the panel is left in it.

use crate::gfx::{ms, v2, v3};
use std::cell::Cell;
use std::time::Instant;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{CreateRectRgn, GetMonitorInfoW, HRGN, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, SetWindowRgn};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// How long opening takes, at the speed set in Animations (a short fade with Reduce motion).
pub fn open_ms() -> u32 {
    if crate::motion::reduced() { 160 } else { crate::motion::ms(350, crate::motion::Kind::Popup) }
}

pub fn close_ms() -> u32 {
    if crate::motion::reduced() { 130 } else { crate::motion::ms(300, crate::motion::Kind::Popup) }
}
/// The timer a pop-up gets when its panel has finished opening: it hands it to [`Stage::settle`].
pub const TIMER_SETTLE: usize = 0x4D50;

/// The layers that move: the panel (its blur, tint and outline stretch with it), its contents
/// (which fade), and the contents' picture (shifted so the contents stay put as the panel moves).
pub struct Glass<'a> {
    pub panel: &'a ContainerVisual,
    pub content: &'a SpriteVisual,
    pub brush: &'a CompositionSurfaceBrush,
    /// The panel's rounded corners (they start as the shape's).
    pub round: &'a crate::gfx::Rounded,
}

const SCALE: &str = "Scale";

/// The window, on screen, that holds both `from` and `room`, with `pad` pixels round them for
/// the curve's give.
pub fn frame_for(from: RECT, room: RECT, pad: i32) -> RECT {
    RECT {
        left: from.left.min(room.left) - pad,
        top: from.top.min(room.top) - pad,
        right: from.right.max(room.right) + pad,
        bottom: from.bottom.max(room.bottom) + pad,
    }
}

/// `r`, cut to the display it's on. A window reaching past the screen's edge makes Windows
/// stop blurring behind the dock's glass while it's shown.
fn on_screen(r: RECT) -> RECT {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool() {
        return r;
    }
    let m = mi.rcMonitor;
    RECT { left: r.left.max(m.left), top: r.top.max(m.top), right: r.right.min(m.right), bottom: r.bottom.min(m.bottom) }
}

fn union(a: RECT, b: RECT) -> RECT {
    RECT { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) }
}

fn inside(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Where a pop-up's window and panel are, and its grow and shrink.
pub struct Stage {
    /// The window on screen.
    frame: RECT,
    /// The panel on screen, open.
    panel: RECT,
    /// The shape it grows from, on screen.
    from: RECT,
    /// How round the shape's corners are (pixels; 0: as round as the panel's).
    from_r: f32,
    /// When it last started opening (None while closing or closed).
    opened: Cell<Option<Instant>>,
    /// The window's region now (window pixels; None: the whole window).
    clipped: Cell<Option<RECT>>,
    /// The window moved since the glass last started moving: where the glass is drawn now
    /// is no longer where it was on the screen.
    jumped: Cell<bool>,
    open_ease: CubicBezierEasingFunction,
    close_ease: CubicBezierEasingFunction,
    slide_ease: CubicBezierEasingFunction,
}

impl Stage {
    pub fn new(c: &Compositor) -> Result<Stage> {
        Ok(Stage {
            frame: RECT::default(),
            panel: RECT::default(),
            from: RECT::default(),
            from_r: 0.0,
            opened: Cell::new(None),
            clipped: Cell::new(None),
            jumped: Cell::new(false),
            // Overshoots by about 2% and settles back: a slight give rather than a hard stop.
            open_ease: c.CreateCubicBezierEasingFunction(v2(0.25, 1.0), v2(0.3, 1.08))?,
            // The opening curve backwards (without its give: backwards that would be a bulge).
            close_ease: c.CreateCubicBezierEasingFunction(v2(0.7, 0.0), v2(0.75, 0.0))?,
            // Quick to start, gentle to land, no overshoot (it must stay inside the window).
            slide_ease: c.CreateCubicBezierEasingFunction(v2(0.2, 0.9), v2(0.3, 1.0))?,
        })
    }

    /// Puts the window where it holds `from` (the shape clicked, its corners `from_r` pixels
    /// round, or 0 for the panel's own) and `room` (all the space the panel may take while
    /// open), with the panel itself at `panel` (screen pixels; `s` is the display scale).
    /// Returns true if the window moved: anything moving in it is then out of place, so call
    /// [`Stage::rest`].
    pub fn place(&mut self, hwnd: HWND, from: RECT, from_r: f32, panel: RECT, room: RECT, s: f32) -> bool {
        let frame = on_screen(frame_for(from, union(room, panel), (24.0 * s).round() as i32));
        let moved = frame != self.frame;
        self.frame = frame;
        self.panel = panel;
        self.from = from;
        self.from_r = from_r;
        unsafe {
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, frame.left, frame.top, frame.right - frame.left, frame.bottom - frame.top, SWP_NOACTIVATE);
        }
        if moved {
            self.jumped.set(true);
            self.clipped.set(Some(RECT { left: -1, top: -1, right: -1, bottom: -1 }));
        }
        if self.opened.get().is_some() && !self.moving() {
            self.clip(hwnd, Some(self.local(self.panel)));
        } else {
            self.clip(hwnd, None);
        }
        moved
    }

    fn local(&self, r: RECT) -> RECT {
        RECT { left: r.left - self.frame.left, top: r.top - self.frame.top, right: r.right - self.frame.left, bottom: r.bottom - self.frame.top }
    }

    /// The panel's top-left in the window (pixels).
    pub fn base(&self) -> (f32, f32) {
        ((self.panel.left - self.frame.left) as f32, (self.panel.top - self.frame.top) as f32)
    }

    /// The panel on screen.
    pub fn panel(&self) -> RECT {
        self.panel
    }

    /// The window on screen.
    pub fn frame(&self) -> RECT {
        self.frame
    }

    /// The panel moved or changed size inside the window, which stays put (screen pixels).
    pub fn set_panel(&mut self, panel: RECT) {
        self.panel = panel;
    }

    /// Open, and done growing.
    pub fn settled(&self) -> bool {
        self.opened.get().is_some() && !self.moving()
    }

    /// Only `r` (screen pixels) is left in the window: it alone takes the mouse.
    pub fn clip_to(&self, hwnd: HWND, r: RECT) {
        self.clip(hwnd, Some(self.local(r)));
    }

    /// A point on screen is on the panel.
    pub fn on_panel(&self, pt: POINT) -> bool {
        inside(self.panel, pt.x, pt.y)
    }

    /// Still growing.
    pub fn moving(&self) -> bool {
        self.opened.get().is_some_and(|t| t.elapsed().as_millis() < open_ms() as u128)
    }

    /// A mouse message's position, in the panel's pixels.
    pub fn xy(&self, lp: LPARAM) -> (f32, f32) {
        let (bx, by) = self.base();
        ((lp.0 & 0xFFFF) as i16 as f32 - bx, ((lp.0 >> 16) & 0xFFFF) as i16 as f32 - by)
    }

    /// The answer to WM_NCHITTEST, off the panel: the mouse goes through to what's below (the
    /// dock, while the glass grows over it).
    pub fn hit_test(&self, lp: LPARAM) -> Option<LRESULT> {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        (!inside(self.panel, x, y)).then_some(LRESULT(HTTRANSPARENT as isize))
    }

    fn clip(&self, hwnd: HWND, r: Option<RECT>) {
        if self.clipped.get() == r {
            return;
        }
        self.clipped.set(r);
        unsafe {
            let rgn = match r {
                Some(r) => CreateRectRgn(r.left, r.top, r.right, r.bottom),
                None => HRGN::default(),
            };
            let _ = SetWindowRgn(hwnd, rgn, true);
        }
    }

    /// Opened: only the panel is left in the window (the rest would only block the mouse).
    pub fn settle(&self, hwnd: HWND) {
        unsafe {
            let _ = KillTimer(hwnd, TIMER_SETTLE);
        }
        if self.opened.get().is_some() {
            self.clip(hwnd, Some(self.local(self.panel)));
        }
    }

    /// Puts the panel straight in place, open, with nothing moving.
    pub fn rest(&self, g: &Glass) {
        self.jumped.set(false);
        for p in ["Offset", "Size", "Opacity"] {
            let _ = g.panel.StopAnimation(&HSTRING::from(p));
        }
        let _ = g.content.StopAnimation(&HSTRING::from("Opacity"));
        let _ = g.brush.StopAnimation(&HSTRING::from("Offset"));
        if let Some(p) = g.round.corners() {
            let _ = p.StopAnimation(&HSTRING::from(SCALE));
            let _ = p.InsertScalar(&HSTRING::from(SCALE), 1.0);
        }
        let (bx, by) = self.base();
        let _ = g.panel.SetOffset(v3(bx, by, 0.0));
        let _ = g.panel.SetSize(v2((self.panel.right - self.panel.left) as f32, (self.panel.bottom - self.panel.top) as f32));
        let _ = g.panel.SetOpacity(1.0);
        let _ = g.content.SetOpacity(1.0);
        let _ = g.brush.SetOffset(v2(0.0, 0.0));
    }

    /// The open panel changes size: the glass slides from `old` (on screen) to where the panel
    /// is now, over `dur` ms, on the compositor. Its contents' picture rides on its top.
    pub fn slide(&self, c: &Compositor, g: &Glass, old: RECT, dur: u32) {
        self.rest(g);
        let (from, to) = (self.local(old), self.local(self.panel));
        let _ = g.panel.SetOffset(v3(from.left as f32, from.top as f32, 0.0));
        let _ = g.panel.SetSize(v2((from.right - from.left) as f32, (from.bottom - from.top) as f32));
        let run = || -> Result<()> {
            let a = c.CreateVector3KeyFrameAnimation()?;
            a.InsertKeyFrameWithEasingFunction(1.0, v3(to.left as f32, to.top as f32, 0.0), &self.slide_ease)?;
            a.SetDuration(ms(dur))?;
            g.panel.StartAnimation(&HSTRING::from("Offset"), &a)?;
            let a = c.CreateVector2KeyFrameAnimation()?;
            a.InsertKeyFrameWithEasingFunction(1.0, v2((to.right - to.left) as f32, (to.bottom - to.top) as f32), &self.slide_ease)?;
            a.SetDuration(ms(dur))?;
            g.panel.StartAnimation(&HSTRING::from("Size"), &a)?;
            Ok(())
        };
        if run().is_err() {
            self.rest(g);
        }
    }

    /// Grows the glass out of the clicked shape (`open`), or shrinks it back in. A window not
    /// showing yet (or moved since) starts right at the shape; one showing carries on, or turns
    /// round, from where it is.
    pub fn grow(&self, hwnd: HWND, c: &Compositor, g: &Glass, open: bool) {
        let to = self.local(self.panel);
        // With Reduce motion it doesn't grow at all: it fades in and out where it is.
        let still = crate::motion::reduced();
        let from = if still { to } else { self.local(self.from) };
        let pos =|r: RECT| v3(r.left as f32, r.top as f32, 0.0);
        let size = |r: RECT| v2((r.right - r.left) as f32, (r.bottom - r.top) as f32);
        // The contents' shift that keeps them where they'll be when open.
        let shift = v2((to.left - from.left) as f32, (to.top - from.top) as f32);
        // The corners as round as the shape's (or the panel's own, if that's all that fits).
        let (fw, fh) = ((from.right - from.left) as f32, (from.bottom - from.top) as f32);
        let corner_from = if still { 1.0 } else { g.round.corner_scale(self.from_r, fw, fh) };
        let jumped = self.jumped.replace(false);
        if jumped || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            self.rest(g);
            let _ = g.panel.SetOffset(pos(from));
            let _ = g.panel.SetSize(size(from));
            let _ = g.brush.SetOffset(shift);
            if let Some(p) = g.round.corners() {
                let _ = p.InsertScalar(&HSTRING::from(SCALE), corner_from);
            }
            let _ = g.panel.SetOpacity(0.0);
            let _ = g.content.SetOpacity(0.0);
        }
        self.opened.set(open.then(Instant::now));
        self.clip(hwnd, None);
        unsafe {
            if open {
                SetTimer(hwnd, TIMER_SETTLE, open_ms() + 20, None);
            } else {
                let _ = KillTimer(hwnd, TIMER_SETTLE);
            }
        }
        let (target, ease, dur) = if open { (to, &self.open_ease, open_ms()) } else { (from, &self.close_ease, close_ms()) };
        let start = HSTRING::from("this.StartingValue");
        let run = || -> Result<()> {
            let a = c.CreateVector3KeyFrameAnimation()?;
            a.InsertExpressionKeyFrame(0.0, &start)?;
            a.InsertKeyFrameWithEasingFunction(1.0, pos(target), ease)?;
            a.SetDuration(ms(dur))?;
            g.panel.StartAnimation(&HSTRING::from("Offset"), &a)?;
            let a = c.CreateVector2KeyFrameAnimation()?;
            a.InsertExpressionKeyFrame(0.0, &start)?;
            a.InsertKeyFrameWithEasingFunction(1.0, size(target), ease)?;
            a.SetDuration(ms(dur))?;
            g.panel.StartAnimation(&HSTRING::from("Size"), &a)?;
            // Moves exactly against the panel (same curve, same time), so the contents stay put.
            let a = c.CreateVector2KeyFrameAnimation()?;
            a.InsertExpressionKeyFrame(0.0, &start)?;
            a.InsertKeyFrameWithEasingFunction(1.0, if open { v2(0.0, 0.0) } else { shift }, ease)?;
            a.SetDuration(ms(dur))?;
            g.brush.StartAnimation(&HSTRING::from("Offset"), &a)?;
            // The corners go from the shape's to the panel's (and back) with the size.
            if let Some(p) = g.round.corners() {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertExpressionKeyFrame(0.0, &start)?;
                a.InsertKeyFrameWithEasingFunction(1.0, if open { 1.0 } else { corner_from }, ease)?;
                a.SetDuration(ms(dur))?;
                p.StartAnimation(&HSTRING::from(SCALE), &a)?;
            }
            // The glass is there, solid, the whole way: it lifts straight off the shape (only a
            // blink to come in) and lands back in it (only a blink to go).
            let a = c.CreateScalarKeyFrameAnimation()?;
            a.InsertExpressionKeyFrame(0.0, &start)?;
            // (Not moving, it fades the whole time instead.)
            if open {
                a.InsertKeyFrame(if still { 1.0 } else { 0.06 }, 1.0)?;
            } else {
                if !still {
                    a.InsertExpressionKeyFrame(0.94, &start)?;
                }
                a.InsertKeyFrame(1.0, 0.0)?;
            }
            a.SetDuration(ms(dur))?;
            g.panel.StartAnimation(&HSTRING::from("Opacity"), &a)?;
            // The contents fade in early (the glass is already most of the way: no empty box),
            // and out at the mirror of that, gone just before the glass reaches the shape.
            let a = c.CreateScalarKeyFrameAnimation()?;
            a.InsertExpressionKeyFrame(0.0, &start)?;
            if open {
                a.InsertExpressionKeyFrame(0.15, &start)?;
                a.InsertKeyFrame(0.65, 1.0)?;
            } else {
                a.InsertExpressionKeyFrame(0.35, &start)?;
                a.InsertKeyFrame(0.85, 0.0)?;
                a.InsertKeyFrame(1.0, 0.0)?;
            }
            a.SetDuration(ms(dur))?;
            g.content.StartAnimation(&HSTRING::from("Opacity"), &a)?;
            Ok(())
        };
        if run().is_err() && open {
            self.rest(g);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_holds_the_shape_clicked_and_the_panel_with_room_to_spare() {
        let island = RECT { left: 1580, top: 1348, right: 1850, bottom: 1430 };
        let panel = RECT { left: 1500, top: 700, right: 1890, bottom: 1336 };
        let f = frame_for(island, panel, 30);
        assert_eq!(f, RECT { left: 1470, top: 670, right: 1920, bottom: 1460 });
    }
}
