//! How fast things move, from the Animations settings, readable from anywhere (any thread).
//!
//! Each kind of animation has its own speed, and an overall speed scales them all: at 200 %
//! everything takes half as long. "Reduce motion" swaps the big moves (pop-ups growing out of
//! the dock, the magic lamp, bouncing icons) for short fades.

use crate::config::Config;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

#[derive(Clone, Copy)]
pub enum Kind {
    /// Quick Settings, the calendar, menus and the overflow pop-up.
    Popup,
    /// The magic-lamp minimize.
    Lamp,
    /// Window previews.
    Preview,
}

static OVERALL: AtomicU32 = AtomicU32::new(100);
static POPUP: AtomicU32 = AtomicU32::new(100);
static LAMP: AtomicU32 = AtomicU32::new(100);
static PREVIEW: AtomicU32 = AtomicU32::new(100);
static REDUCE: AtomicBool = AtomicBool::new(false);

/// Takes the speeds from the settings (called whenever they're loaded).
pub fn apply(cfg: &Config) {
    OVERALL.store(cfg.anim_speed.round() as u32, Relaxed);
    POPUP.store(cfg.popup_speed.round() as u32, Relaxed);
    LAMP.store(cfg.lamp_speed.round() as u32, Relaxed);
    PREVIEW.store(cfg.preview_speed.round() as u32, Relaxed);
    REDUCE.store(cfg.reduce_motion, Relaxed);
}

/// Big moves are swapped for short fades.
pub fn reduced() -> bool {
    REDUCE.load(Relaxed)
}

/// How long an animation of `kind` that takes `base` ms at normal speed takes now.
pub fn ms(base: u32, kind: Kind) -> u32 {
    msf(base as f32, kind).round() as u32
}

pub fn msf(base: f32, kind: Kind) -> f32 {
    let each = match kind {
        Kind::Popup => &POPUP,
        Kind::Lamp => &LAMP,
        Kind::Preview => &PREVIEW,
    };
    scaled(base, OVERALL.load(Relaxed) as f32, each.load(Relaxed) as f32)
}

/// `base` at `overall` % and `each` % speed (both kept to 25-400 %, so nothing is instant or endless).
pub fn scaled(base: f32, overall: f32, each: f32) -> f32 {
    let speed = (overall.clamp(25.0, 400.0) / 100.0) * (each.clamp(25.0, 400.0) / 100.0);
    base / speed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_speed_halves_the_time_and_speeds_multiply() {
        assert_eq!(scaled(300.0, 100.0, 100.0), 300.0);
        assert_eq!(scaled(300.0, 200.0, 100.0), 150.0);
        assert_eq!(scaled(300.0, 200.0, 50.0), 300.0);
        assert_eq!(scaled(300.0, 50.0, 100.0), 600.0);
    }
}
