//! Organizing dock launchers has no effect on the files they point to.

use crate::config::PinnedApp;

const PREFIX: &str = "dock:folder:";

pub fn is_folder(pin: &PinnedApp) -> bool {
    pin.path.starts_with(PREFIX) || !pin.folder.is_empty()
}

fn same_launcher(a: &PinnedApp, b: &PinnedApp) -> bool {
    a.path.eq_ignore_ascii_case(&b.path) && a.args == b.args
}

/// In large folders the first three members stay visible. The fourth spot shows the latest
/// addition so it also appears in the drop preview.
pub fn thumbnail_paths(target: &PinnedApp, incoming: Option<&PinnedApp>) -> Vec<String> {
    if !is_folder(target) {
        return std::iter::once(target).chain(incoming).map(|pin| pin.path.clone()).collect();
    }
    let mut members = target.folder.iter()
        .filter(|member| !is_folder(member) && incoming.is_none_or(|pin| !same_launcher(member, pin)))
        .chain(incoming);
    let mut paths: Vec<_> = members.by_ref().take(3).map(|pin| pin.path.clone()).collect();
    paths.extend(members.last().map(|pin| pin.path.clone()));
    paths
}

/// Move a pinned launcher onto another launcher or into an existing folder.
pub fn group(pins: &mut Vec<PinnedApp>, from: usize, onto: usize) -> bool {
    if from == onto || pins.get(from).is_none_or(is_folder) || onto >= pins.len() {
        return false;
    }
    let new_path = (!is_folder(&pins[onto])).then(|| {
        (1..=pins.len() + 1)
            .map(|n| format!("{PREFIX}{n}"))
            .find(|path| !pins.iter().any(|pin| pin.path == *path))
            .expect("one more identifier than existing pins")
    });
    let source = pins.remove(from);
    let dest = &mut pins[onto - usize::from(from < onto)];
    if is_folder(dest) {
        dest.folder.retain(|pin| !same_launcher(pin, &source));
        dest.folder.push(source);
    } else {
        let path = new_path.expect("a new folder needs an identifier");
        let member = std::mem::replace(dest, PinnedApp { name: "New folder".into(), path, ..PinnedApp::default() });
        dest.folder.extend([member, source]);
    }
    true
}

/// Move one member back to the main dock, or dissolve a folder at its current location.
pub fn move_out(pins: &mut Vec<PinnedApp>, folder: usize, member: usize, at: usize) -> bool {
    let Some(group) = pins.get_mut(folder).filter(|p| member < p.folder.len()) else { return false };
    let pin = group.folder.remove(member);
    let at = if group.folder.is_empty() {
        pins.remove(folder);
        at - usize::from(at > folder)
    } else {
        if group.folder.len() == 1 {
            pins[folder] = group.folder.remove(0);
        }
        at
    };
    pins.insert(at.min(pins.len()), pin);
    true
}

pub fn dissolve(pins: &mut Vec<PinnedApp>, at: usize) {
    let folder = pins.remove(at);
    pins.splice(at..at, folder.folder);
}

/// The centre of an icon groups. Its edges and gaps keep their reordering behavior.
pub fn group_hit(dx: f32, dy: f32, side: f32) -> bool {
    dx.abs() <= side * 0.28 && dy.abs() <= side * 0.42
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(name: &str) -> PinnedApp {
        PinnedApp { name: name.into(), path: format!("{name}.exe"), ..PinnedApp::default() }
    }

    #[test]
    fn grouping_in_either_direction_leaves_unrelated_pins_in_order() {
        for (from, onto) in [(0, 2), (2, 0)] {
            let mut pins = vec![pin("a"), pin("b"), pin("c")];
            let source = pins[from].clone();
            let target = pins[onto].clone();
            assert!(group(&mut pins, from, onto));
            let index = usize::from(from < onto);
            assert_eq!(pins[index].folder, vec![target, source]);
            assert_eq!(pins[1 - index], pin("b"));
        }
    }

    #[test]
    fn groups_accept_launchers_without_nesting_and_move_out_to_the_requested_gap() {
        let mut pins = vec![pin("a"), pin("b"), pin("c"), pin("d")];
        assert!(group(&mut pins, 0, 1));
        let id = pins[0].path.clone();
        assert!(!group(&mut pins, 0, 1));
        assert!(group(&mut pins, 1, 0));
        assert_eq!(pins[0].path, id);
        assert_eq!(pins[0].folder, vec![pin("b"), pin("a"), pin("c")]);
        assert!(move_out(&mut pins, 0, 0, 2));
        assert_eq!(&pins[1..], &[pin("d"), pin("b")]);
        dissolve(&mut pins, 0);
        assert_eq!(pins, vec![pin("a"), pin("c"), pin("d"), pin("b")]);
    }

    #[test]
    fn moving_from_two_member_folder_dissolves_in_place_at_any_gap() {
        for gap in 0..=3 {
            let mut pins = vec![pin("before"), PinnedApp { path: format!("{PREFIX}1"), folder: vec![pin("a"), pin("b")], ..PinnedApp::default() }, pin("after")];
            assert!(move_out(&mut pins, 1, 0, gap));
            let mut expected = vec![pin("before"), pin("b"), pin("after")];
            expected.insert(gap, pin("a"));
            assert_eq!(pins, expected);
        }
    }

    #[test]
    fn moving_last_member_removes_empty_folder() {
        let mut pins = vec![pin("before"), PinnedApp { path: format!("{PREFIX}1"), folder: vec![pin("a")], ..PinnedApp::default() }, pin("after")];
        assert!(move_out(&mut pins, 1, 0, 3));
        assert_eq!(pins, vec![pin("before"), pin("after"), pin("a")]);
    }

    #[test]
    fn only_the_icon_centre_is_a_group_target() {
        assert!(group_hit(10.0, 11.0, 48.0));
        assert!(!group_hit(22.0, 0.0, 48.0));
        assert!(!group_hit(0.0, 24.0, 48.0));
    }

    #[test]
    fn thumbnails_match_the_folder_after_grouping_plain_pins() {
        let mut pins = vec![pin("a"), pin("b")];
        let preview = thumbnail_paths(&pins[1], Some(&pins[0]));
        assert_eq!(preview, ["b.exe", "a.exe"]);
        assert!(group(&mut pins, 0, 1));
        assert_eq!(thumbnail_paths(&pins[0], None), preview);
    }

    #[test]
    fn thumbnails_show_the_incoming_member_even_when_the_grid_is_full() {
        let mut folder = PinnedApp { path: format!("{PREFIX}1"), ..PinnedApp::default() };
        assert!(thumbnail_paths(&folder, None).is_empty());
        folder.folder = ["a", "b", "c", "d", "e"].into_iter().map(pin).collect();
        let incoming = pin("A");
        assert_eq!(thumbnail_paths(&folder, None), ["a.exe", "b.exe", "c.exe", "e.exe"]);
        let preview = thumbnail_paths(&folder, Some(&incoming));
        assert_eq!(preview, ["b.exe", "c.exe", "d.exe", "A.exe"]);
        let mut pins = vec![folder, incoming];
        assert!(group(&mut pins, 1, 0));
        assert_eq!(thumbnail_paths(&pins[0], None), preview);
    }
}
