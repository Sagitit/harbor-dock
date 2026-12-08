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
}

impl SlotState {
    /// The widget was drawn again, `w` wide (a drag carries on).
    pub fn redrawn(&mut self, w: f32) {
        self.w = w;
    }
}

/// One widget on the dock with its glass. The glass and picture are placed by the compositor
/// from three live values per slot (`W{n}L`, `W{n}M`, `W{n}W`: resting left edge, magnified
/// left edge, width), blended by the hover amount like the apps.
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
        format!("(g.W{n}L + g.H * (g.W{n}M - g.W{n}L))")
    }

    /// The part at `u` (pixels from its left edge).
    pub fn zone_at(&self, u: f32) -> Option<usize> {
        self.zones.iter().position(|z| u >= z[0] && u < z[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_redraw_keeps_drag_offset() {
        let mut state = SlotState { drag_dx: Some(30.0), w: 100.0 };
        state.redrawn(140.0);
        assert_eq!(state.drag_dx, Some(30.0));
        assert_eq!(state.w, 140.0);
    }
}
