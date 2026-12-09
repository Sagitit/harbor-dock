//! A widget's place on the dock: its piece of glass, its picture, and what the mouse is doing
//! to it (hovering a part, holding it, dragging it).

use super::{Strip, Widget};
use windows::UI::Composition::*;

/// What the mouse is doing to a widget that the picture doesn't depend on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotState {
    /// While the widget is being dragged: how far the mouse is from its left edge.
    pub drag_dx: Option<f32>,
    /// Its width as last drawn (screen pixels).
    pub w: f32,
    /// How narrow and how wide it can be made (resizing).
    pub min: f32,
    pub max: f32,
}

impl SlotState {
    /// The widget was drawn again, `w` wide (a drag carries on).
    pub fn redrawn(&mut self, w: f32) {
        self.w = w;
    }
}

/// One widget on the dock with its glass. The glass and picture are placed by the compositor
/// from three live values per slot (`W{n}L`, `W{n}M`, `W{n}W`: resting left edge, how far
/// magnifying moves it, width): the resting edge glides when the layout changes, the
/// magnifying shift follows the mouse at once, so a reorder or resize glides even while hovered.
pub struct WidgetSlot {
    pub widget: Box<dyn Widget>,
    pub strip: Strip,
    /// Its number, naming its live values.
    pub n: u32,
    pub island: ContainerVisual,
    pub sprite: SpriteVisual,
    pub surface: CompositionDrawingSurface,
    /// What it was last drawn with.
    pub drawn: String,
    pub state: SlotState,
    /// Each clickable part's [left, right] within the widget.
    pub zones: Vec<[f32; 2]>,
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    /// Resting left edge and width, as last given to the compositor.
    pub rest_l: f32,
    pub gw: f32,
    /// The layout it last drew (see `Drawn::form`); None before its first picture.
    pub form: Option<u8>,
    /// The first item it last drew (see `Drawn::page`).
    pub page: Option<u32>,
    /// The picture before, on show only while the new one takes over (sliding or fading in).
    pub ghost: SpriteVisual,
    /// The ghost's surface, and each surface's brush (they swap places on every new picture).
    pub spare: CompositionDrawingSurface,
    pub brush: CompositionSurfaceBrush,
    pub spare_brush: CompositionSurfaceBrush,
    /// `P`: how far a takeover has got (0 to 1); `D`: how far (px) and which way it slides.
    pub fx: CompositionPropertySet,
    /// Until when a takeover is under way.
    pub fx_until: Option<std::time::Instant>,
    /// Which way the mouse wheel last moved it on (0: it wasn't).
    pub scroll_dir: i32,
    /// How far (px) its edge is pulled past its narrowest or widest (see `stretch`).
    pub stretch: f32,
}

impl WidgetSlot {
    pub fn left_name(&self) -> String {
        format!("W{}L", self.n)
    }

    pub fn mag_name(&self) -> String {
        format!("W{}M", self.n)
    }

    pub fn width_name(&self) -> String {
        format!("W{}W", self.n)
    }

    /// The compositor expression for its left edge (resting, blended into magnified on hover).
    pub fn left_expr(n: u32) -> String {
        format!("(g.W{n}L + g.H * g.W{n}M)")
    }

    /// The part at `u` (pixels from its left edge).
    pub fn zone_at(&self, u: f32) -> Option<usize> {
        self.zones.iter().position(|z| u >= z[0] && u < z[1])
    }
}

/// Where a widget dragged to `x` would land: the side (by which half of the apps it's over)
/// and its place in that side, counted outward from the apps. `left` and `right` are the other
/// widgets' centres on each side, nearest the apps first.
pub fn drop_target(left: &[f32], right: &[f32], apps_left: f32, apps_right: f32, x: f32) -> (Strip, usize) {
    if x < (apps_left + apps_right) / 2.0 {
        (Strip::Left, left.iter().filter(|&&c| c > x).count())
    } else {
        (Strip::Right, right.iter().filter(|&&c| c < x).count())
    }
}

/// A widget's width while its outer edge is dragged `dx` from where it started: a widget left
/// of the apps has its outer edge on the left, so dragging left widens it.
pub fn resize_width(start_w: f32, dx: f32, outer_is_left: bool, min: f32, max: f32) -> f32 {
    let grow = if outer_is_left { -dx } else { dx };
    (start_w + grow).clamp(min, max.max(min))
}

/// How much the dock animates: fully, gently (Windows' "reduce motion"), or not at all.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Motion {
    Full,
    Reduced,
    Off,
}

/// How a widget's new picture takes over from the last.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    /// Straight away (its own contents changed, or nothing moves).
    Still,
    /// The next item rises in from below (1), or the one before drops in from above (-1).
    Slide(i32),
    /// The old fades out as the new fades in.
    Fade,
}

/// `before` and `after`: the (layout, first item) drawn. `dir`: which way it was just scrolled
/// (0: it moved on by itself). Resizing crossfades; showing other items slides; anything else
/// (a price ticking) is just drawn.
pub fn change(before: Option<(u8, u32)>, after: (u8, u32), resizing: bool, dir: i32, motion: Motion) -> Change {
    let Some(before) = before else { return Change::Still };
    if motion == Motion::Off || before == after {
        return Change::Still;
    }
    if resizing {
        return Change::Fade;
    }
    if before.1 == after.1 {
        return Change::Still;
    }
    if motion == Motion::Reduced { Change::Fade } else { Change::Slide(if dir < 0 { -1 } else { 1 }) }
}

/// The wheel turned by `delta` (Windows units: 120 a notch, up more than zero) with `acc` left
/// over from before: how many items to move on (more than zero: the next ones) and what's left.
pub fn wheel_steps(acc: i32, delta: i32) -> (i32, i32) {
    // Turning back the other way starts afresh.
    let acc = if acc != 0 && acc.signum() != delta.signum() { 0 } else { acc };
    let total = acc + delta;
    let notches = total / 120;
    (-notches, total - notches * 120)
}

/// How far past its narrowest or widest a widget stretches as its edge is pulled on (more
/// than zero: wider than its widest): with more and more resistance, never more than `give`
/// px, like a rubber band. It springs back when let go.
pub fn stretch(start_w: f32, dx: f32, outer_is_left: bool, min: f32, max: f32, give: f32) -> f32 {
    let want = start_w + if outer_is_left { -dx } else { dx };
    let past = if want > max.max(min) { want - max.max(min) } else if want < min { want - min } else { 0.0 };
    if past == 0.0 || give <= 0.0 {
        return 0.0;
    }
    // Apple's rubber band: (1 - 1 / (x * 0.55 / d + 1)) * d.
    past.signum() * (1.0 - 1.0 / (past.abs() * 0.55 / give + 1.0)) * give
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_item_slides_in_the_way_you_scrolled() {
        assert_eq!(change(Some((1, 0)), (1, 1), false, 1, Motion::Full), Change::Slide(1));
        assert_eq!(change(Some((1, 1)), (1, 0), false, -1, Motion::Full), Change::Slide(-1));
        // Taking turns by itself: on to the next.
        assert_eq!(change(Some((1, 2)), (1, 0), false, 0, Motion::Full), Change::Slide(1));
    }

    #[test]
    fn resizing_crossfades_instead_of_popping() {
        assert_eq!(change(Some((2, 0)), (1, 0), true, 0, Motion::Full), Change::Fade);
        assert_eq!(change(Some((1, 0)), (1, 1), true, 0, Motion::Full), Change::Fade);
        assert_eq!(change(Some((1, 0)), (1, 0), true, 0, Motion::Full), Change::Still);
    }

    #[test]
    fn its_own_contents_changing_doesnt_animate() {
        // A battery starting to charge, a price ticking: same layout, same item.
        assert_eq!(change(Some((2, 0)), (2, 0), false, 0, Motion::Full), Change::Still);
        assert_eq!(change(Some((2, 0)), (1, 0), false, 0, Motion::Full), Change::Still);
        assert_eq!(change(None, (1, 0), false, 1, Motion::Full), Change::Still);
    }

    #[test]
    fn reduced_motion_fades_and_no_animations_means_none() {
        assert_eq!(change(Some((1, 0)), (1, 1), false, 1, Motion::Reduced), Change::Fade);
        assert_eq!(change(Some((1, 0)), (1, 1), false, 1, Motion::Off), Change::Still);
        assert_eq!(change(Some((2, 0)), (1, 0), true, 0, Motion::Off), Change::Still);
    }

    #[test]
    fn drop_target_between_two() {
        // Left widgets, nearest the apps first: centres 500 and 300; apps from 600 to 1000.
        assert_eq!(drop_target(&[500.0, 300.0], &[], 600.0, 1000.0, 400.0), (Strip::Left, 1));
    }

    #[test]
    fn drop_target_into_empty_right_strip() {
        assert_eq!(drop_target(&[500.0], &[], 600.0, 1000.0, 1100.0), (Strip::Right, 0));
    }

    #[test]
    fn the_wheel_moves_one_item_per_notch_however_it_arrives() {
        // One notch down in one message, or in four small ones from a touchpad.
        assert_eq!(wheel_steps(0, -120), (1, 0));
        let mut acc = 0;
        let mut steps = 0;
        for _ in 0..4 {
            let (s, a) = wheel_steps(acc, -30);
            steps += s;
            acc = a;
        }
        assert_eq!((steps, acc), (1, 0));
        // Two notches up at once: back two.
        assert_eq!(wheel_steps(0, 240), (-2, 0));
        // Turning back the other way starts afresh.
        assert_eq!(wheel_steps(-90, 60), (0, 60));
    }

    #[test]
    fn inside_its_limits_a_widget_doesnt_stretch() {
        assert_eq!(stretch(100.0, 50.0, false, 50.0, 300.0, 100.0), 0.0);
        assert_eq!(stretch(100.0, -20.0, true, 50.0, 300.0, 100.0), 0.0);
    }

    #[test]
    fn past_its_limits_it_stretches_less_and_less() {
        // 50 px past the widest, then 50 more: some give, less than the mouse went, less each time.
        let a = stretch(250.0, 100.0, false, 50.0, 300.0, 100.0);
        let b = stretch(250.0, 150.0, false, 50.0, 300.0, 100.0);
        assert!(a > 0.0 && a < 50.0, "{a}");
        assert!(b > a && b - a < a, "{a} then {b}");
        assert!(stretch(250.0, 100_000.0, false, 50.0, 300.0, 100.0) < 100.0);
        // Past the narrowest: it gives the other way. On the left, dragging right narrows it.
        assert!(stretch(100.0, 200.0, true, 50.0, 300.0, 100.0) < 0.0);
    }

    #[test]
    fn resize_clamps_to_min_and_max() {
        assert_eq!(resize_width(100.0, 500.0, false, 50.0, 300.0), 300.0);
        assert_eq!(resize_width(100.0, -90.0, false, 50.0, 300.0), 50.0);
    }

    #[test]
    fn resize_left_strip_grows_leftward() {
        assert_eq!(resize_width(100.0, -20.0, true, 50.0, 300.0), 120.0);
    }

    #[test]
    fn slot_redraw_keeps_drag_offset() {
        let mut state = SlotState { drag_dx: Some(30.0), w: 100.0, min: 0.0, max: 0.0 };
        state.redrawn(140.0);
        assert_eq!(state.drag_dx, Some(30.0));
        assert_eq!(state.w, 140.0);
    }
}
