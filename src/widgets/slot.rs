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

#[cfg(test)]
mod tests {
    use super::*;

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
