//! The parts inside a widget moving as it changes size: those staying glide to their new places,
//! new ones fade in (coming in from a little to the side), ones that no longer fit fade out
//! where they were. Widgets ask where each part is now and draw it there, frame by frame. Places
//! are measured from the widget's middle (its picture sits in the middle of its glass), so a
//! part that stays put on screen as the widget changes width doesn't move.

use std::time::{Duration, Instant};

/// How long a change takes.
const DUR: Duration = Duration::from_millis(300);
/// How far (px, before scaling) a new part comes in from.
const ENTER: f32 = 10.0;

/// One part drawn now: which, where (x, y offset), and how opaque.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    pub id: u32,
    pub x: f32,
    pub y: f32,
    pub a: f32,
}

#[derive(Default)]
pub struct Flow {
    /// Where the parts are heading (id, x, y).
    target: Vec<(u32, f32, f32)>,
    /// Where they were when this change began.
    from: Vec<Part>,
    start: Option<Instant>,
    /// The next change goes straight there (scrolled on to other items: they slide instead).
    jump: bool,
}

impl Flow {
    /// The next change shows at once.
    pub fn jump(&mut self) {
        self.jump = true;
    }

    /// Whether parts are still moving (until drawn where they belong, settled).
    pub fn moving(&self, _now: Instant) -> bool {
        self.start.is_some()
    }

    /// Where to draw each part now, for parts that belong at `target` (id, x, y). `animate`:
    /// false shows them there at once. `s`: the dock's scale.
    pub fn at(&mut self, target: &[(u32, f32, f32)], now: Instant, animate: bool, s: f32) -> Vec<Part> {
        let same = target.len() == self.target.len()
            && target.iter().zip(&self.target).all(|(a, b)| a.0 == b.0 && (a.1 - b.1).abs() < 0.5 && (a.2 - b.2).abs() < 0.5);
        if !same {
            let first = self.target.is_empty() && self.from.is_empty();
            if first || self.jump || !animate {
                self.settle(target);
            } else {
                // From wherever the parts are now (a change mid-way turns round smoothly).
                self.from = self.parts(now, s);
                self.target = target.to_vec();
                self.start = Some(now);
            }
        } else if !animate || self.jump {
            self.settle(target);
        }
        let v = self.parts(now, s);
        if self.start.is_some_and(|st| now.saturating_duration_since(st) >= DUR) {
            self.settle(target);
        }
        v
    }

    /// No parts any more (the widget shows a message instead): nothing moving, and parts that
    /// come back appear at once.
    pub fn reset(&mut self) {
        self.settle(&[]);
    }

    /// Everything where it belongs, nothing moving.
    fn settle(&mut self, target: &[(u32, f32, f32)]) {
        self.target = target.to_vec();
        self.from = target.iter().map(|&(id, x, y)| Part { id, x, y, a: 1.0 }).collect();
        self.start = None;
        self.jump = false;
    }

    /// The parts as they are at `now`.
    fn parts(&self, now: Instant, s: f32) -> Vec<Part> {
        let t = self.start.map_or(1.0, |st| now.saturating_duration_since(st).as_secs_f32() / DUR.as_secs_f32()).clamp(0.0, 1.0);
        // Quick to start, settling softly.
        let p = 1.0 - (1.0 - t).powi(3);
        let lerp = |a: f32, b: f32| a + (b - a) * p;
        let mut v: Vec<Part> = self
            .target
            .iter()
            .map(|&(id, x, y)| match self.from.iter().find(|f| f.id == id) {
                Some(f) => Part { id, x: lerp(f.x, x), y: lerp(f.y, y), a: lerp(f.a, 1.0) },
                // New: in once the others have begun to make room for it.
                None => Part { id, x: x + (1.0 - p) * ENTER * s, y, a: ((p - 0.3) / 0.7).clamp(0.0, 1.0) },
            })
            .collect();
        for f in self.from.iter().filter(|f| !self.target.iter().any(|t| t.0 == f.id)) {
            // Gone: out quickly, before the others move into its place.
            let a = f.a * (1.0 - t / 0.3).max(0.0);
            if a > 0.001 {
                v.push(Part { a, ..*f });
            }
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_mid_move_stops_the_frames() {
        let mut f = Flow::default();
        let now = Instant::now();
        f.at(&[(1, 0.0, 0.0)], now, true, 1.0);
        f.at(&[(1, 40.0, 0.0)], now, true, 1.0);
        assert!(f.moving(now));
        // The widget shows a message instead of its parts: nothing is moving any more.
        f.reset();
        assert!(!f.moving(now));
    }

    fn find(v: &[Part], id: u32) -> Option<Part> {
        v.iter().copied().find(|p| p.id == id)
    }

    #[test]
    fn the_first_layout_shows_at_once() {
        let mut f = Flow::default();
        let t = Instant::now();
        let v = f.at(&[(0, 10.0, 0.0), (1, 50.0, 0.0)], t, true, 1.0);
        assert_eq!(v, vec![Part { id: 0, x: 10.0, y: 0.0, a: 1.0 }, Part { id: 1, x: 50.0, y: 0.0, a: 1.0 }]);
        assert!(!f.moving(t));
    }

    #[test]
    fn a_part_that_stays_glides_to_its_new_place() {
        let mut f = Flow::default();
        let t = Instant::now();
        f.at(&[(0, 10.0, 0.0)], t, true, 1.0);
        let start = f.at(&[(0, 30.0, 0.0)], t, true, 1.0);
        assert_eq!(find(&start, 0).unwrap().x, 10.0);
        let mid = find(&f.at(&[(0, 30.0, 0.0)], t + DUR / 2, true, 1.0), 0).unwrap();
        assert!(mid.x > 10.0 && mid.x < 30.0 && mid.a == 1.0, "{mid:?}");
        assert!(f.moving(t + DUR / 2));
        assert_eq!(find(&f.at(&[(0, 30.0, 0.0)], t + DUR, true, 1.0), 0).unwrap().x, 30.0);
        assert!(!f.moving(t + DUR));
    }

    #[test]
    fn a_new_part_fades_in_from_the_side_and_a_gone_one_fades_out_where_it_was() {
        let mut f = Flow::default();
        let t = Instant::now();
        f.at(&[(0, 10.0, 0.0), (1, 50.0, 0.0)], t, true, 1.0);
        f.at(&[(0, 10.0, 0.0), (2, 60.0, 0.0)], t, true, 1.0);
        let mid = f.at(&[(0, 10.0, 0.0), (2, 60.0, 0.0)], t + DUR / 2, true, 1.0);
        let new = find(&mid, 2).unwrap();
        assert!(new.a > 0.0 && new.a < 1.0 && new.x > 60.0, "{new:?}");
        // The gone one fades out where it was, quickly: gone before the others move into its place.
        let early = find(&f.at(&[(0, 10.0, 0.0), (2, 60.0, 0.0)], t + DUR / 20, true, 1.0), 1).unwrap();
        assert!(early.a > 0.0 && early.a < 1.0 && early.x == 50.0, "{early:?}");
        assert_eq!(find(&mid, 1), None);
        let end = f.at(&[(0, 10.0, 0.0), (2, 60.0, 0.0)], t + DUR, true, 1.0);
        assert_eq!(find(&end, 1), None);
        assert_eq!(find(&end, 2).unwrap(), Part { id: 2, x: 60.0, y: 0.0, a: 1.0 });
    }

    #[test]
    fn changing_course_carries_on_from_where_the_parts_are() {
        let mut f = Flow::default();
        let t = Instant::now();
        f.at(&[(0, 0.0, 0.0)], t, true, 1.0);
        f.at(&[(0, 100.0, 0.0)], t, true, 1.0);
        let half = find(&f.at(&[(0, 100.0, 0.0)], t + DUR / 2, true, 1.0), 0).unwrap().x;
        // Now heading back: it starts from where it got to, not from either end.
        let turned = find(&f.at(&[(0, 0.0, 0.0)], t + DUR / 2, true, 1.0), 0).unwrap().x;
        assert!((turned - half).abs() < 0.01, "{half} then {turned}");
    }

    #[test]
    fn jumping_or_no_animation_goes_straight_there() {
        let mut f = Flow::default();
        let t = Instant::now();
        f.at(&[(0, 10.0, 0.0)], t, true, 1.0);
        f.jump();
        assert_eq!(f.at(&[(1, 40.0, 0.0)], t, true, 1.0), vec![Part { id: 1, x: 40.0, y: 0.0, a: 1.0 }]);
        assert_eq!(f.at(&[(1, 90.0, 0.0)], t, false, 1.0), vec![Part { id: 1, x: 90.0, y: 0.0, a: 1.0 }]);
        assert!(!f.moving(t));
    }
}
