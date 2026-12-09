//! Widgets with more than fits (stocks, resources, device batteries): which items show, and
//! moving on through the rest (the mouse wheel, or stocks taking turns).

/// Which items show in `room` pixels (`widths` in order, `gap` between them): all of them if
/// they fit; otherwise as many as fit starting at `first` and wrapping round, at least one.
pub fn shown(widths: &[f32], first: usize, room: f32, gap: f32) -> Vec<usize> {
    let n = widths.len();
    if n == 0 {
        return Vec::new();
    }
    let all = widths.iter().sum::<f32>() + gap * (n - 1) as f32;
    if all <= room + 0.5 {
        return (0..n).collect();
    }
    let first = first % n;
    let mut v = vec![first];
    let mut used = widths[first];
    for j in 1..n {
        let k = (first + j) % n;
        if used + gap + widths[k] > room + 0.5 {
            break;
        }
        used += gap + widths[k];
        v.push(k);
    }
    v
}

/// The first item after scrolling `steps` (more than zero: on to the next), wrapping round `n`.
pub fn scrolled(first: usize, n: usize, steps: i32) -> usize {
    if n == 0 {
        return 0;
    }
    (first as i64 + steps as i64).rem_euclid(n as i64) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_shows_when_it_fits_whatever_was_scrolled() {
        assert_eq!(shown(&[50.0, 50.0, 50.0], 2, 170.0, 10.0), vec![0, 1, 2]);
    }

    #[test]
    fn too_narrow_shows_as_many_as_fit_from_the_first_wrapping_round() {
        assert_eq!(shown(&[50.0, 50.0, 50.0], 0, 110.0, 10.0), vec![0, 1]);
        assert_eq!(shown(&[50.0, 50.0, 50.0], 2, 110.0, 10.0), vec![2, 0]);
        assert_eq!(shown(&[50.0, 90.0, 50.0], 0, 100.0, 10.0), vec![0]);
    }

    #[test]
    fn always_at_least_one_and_none_of_nothing() {
        assert_eq!(shown(&[80.0, 80.0], 1, 20.0, 10.0), vec![1]);
        assert_eq!(shown(&[], 0, 100.0, 10.0), Vec::<usize>::new());
    }

    #[test]
    fn a_first_past_the_end_wraps() {
        assert_eq!(shown(&[50.0, 50.0, 50.0], 4, 50.0, 10.0), vec![1]);
    }

    #[test]
    fn scrolling_wraps_both_ways() {
        assert_eq!(scrolled(0, 3, 1), 1);
        assert_eq!(scrolled(2, 3, 1), 0);
        assert_eq!(scrolled(0, 3, -1), 2);
        assert_eq!(scrolled(1, 3, -4), 0);
        assert_eq!(scrolled(5, 0, 1), 0);
    }
}
