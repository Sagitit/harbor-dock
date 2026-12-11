//! Shorter names for the widgets: a game or song's name without the extras on the end
//! ("- Remastered", "(feat. …)", "Complete Edition", "™") that make it long and say little.

/// Words that mark what follows a dash as an extra, not part of the name.
const EXTRAS: &[&str] = &[
    "remaster", "remastered", "live", "edition", "version", "edit", "mono", "stereo", "deluxe", "bonus", "demo", "acoustic", "from", "feat",
    "ft", "featuring", "soundtrack", "anniversary", "goty", "definitive", "complete", "ultimate", "instrumental", "explicit", "official",
    "recorded", "session", "sessions", "cut", "mix", "video", "audio", "lyrics", "lyric", "visualizer", "visualiser", "hd", "4k", "prod",
];

fn words(t: &str) -> impl Iterator<Item = String> + '_ {
    t.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).map(str::to_lowercase)
}

/// Spaces tidied and stray separators taken off the ends.
fn trimmed(t: &str) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    t.trim_matches(|c: char| c.is_whitespace() || matches!(c, ':' | '-' | '\u{2013}' | '\u{2014}' | ',' | '|')).to_string()
}

/// Drops "(…)" and "[…]" groups that hold an extra ("(feat. …)", "[Official Video]"); others
/// are part of the name ("(She's So Heavy)").
fn without_brackets(t: &str) -> String {
    let mut out = String::new();
    let mut group = String::new();
    let mut depth = 0u32;
    for c in t.chars() {
        match c {
            '(' | '[' => {
                depth += 1;
                group.push(c);
            }
            ')' | ']' if depth > 0 => {
                depth -= 1;
                group.push(c);
                if depth == 0 {
                    if !is_extra(&group) {
                        out.push_str(&group);
                    }
                    group.clear();
                }
            }
            _ if depth > 0 => group.push(c),
            _ => out.push(c),
        }
    }
    // One left open: keep it as it was.
    out.push_str(&group);
    out
}

/// Whether `t` is an extra: it has one of the words that mark one.
fn is_extra(t: &str) -> bool {
    words(t).any(|w| EXTRAS.contains(&w.as_str()) || w.starts_with("remaster"))
}

/// Cuts at the first spaced dash whose other side is an extra ("Song - Remastered 2009").
fn without_dash_extra(t: &str) -> String {
    for dash in [" - ", " \u{2013} ", " \u{2014} "] {
        let mut from = 0;
        while let Some(at) = t[from..].find(dash).map(|i| i + from) {
            let rest = &t[at + dash.len()..];
            if is_extra(rest) {
                return t[..at].to_string();
            }
            from = at + dash.len();
        }
    }
    t.to_string()
}

/// Drops an edition on the end ("Special Edition", ": The Complete Edition", "GOTY",
/// "Remastered", "Director's Cut").
fn without_edition(t: &str) -> String {
    // Only A-Z lowered, so every letter stays where it was (positions here are cut from `t`).
    let lower = t.to_ascii_lowercase();
    let cut = |n: usize| t[..t.len() - n].to_string();
    for tail in ["director's cut", "remastered", "remaster", "goty"] {
        if lower.ends_with(tail) && lower[..lower.len() - tail.len()].ends_with(|c: char| !c.is_alphanumeric()) {
            return cut(tail.len());
        }
    }
    if !(lower.ends_with(" edition")) {
        return t.to_string();
    }
    let mut rest = &lower[..lower.len() - " edition".len()];
    if let Some(r) = rest.strip_suffix("game of the year") {
        rest = r;
    } else if let Some(i) = rest.rfind(' ') {
        rest = &rest[..i];
    } else {
        return t.to_string();
    }
    let rest = rest.trim_end();
    let rest = rest.strip_suffix(" the").or_else(|| rest.strip_suffix(":the")).unwrap_or(rest);
    t[..rest.len()].to_string()
}

/// The name without its extras. Never empty: a name that's all extras stays as it was.
pub fn tidy(name: &str) -> String {
    let marks: String = name.chars().filter(|c| !matches!(c, '\u{2122}' | '\u{AE}' | '\u{A9}')).collect();
    let mut t = trimmed(&without_brackets(&marks));
    t = trimmed(&without_dash_extra(&t));
    loop {
        let next = trimmed(&without_edition(&t));
        if next == t || next.is_empty() {
            break;
        }
        t = next;
    }
    if t.is_empty() { trimmed(name) } else { t }
}

/// The ways to write `name`, longest first: tidied, then (if it has one) without the subtitle
/// after a colon. A widget shows the first that fits.
pub fn choices(name: &str) -> Vec<String> {
    let t = tidy(name);
    let mut out = vec![t.clone()];
    if let Some(at) = t.find(':') {
        let head = trimmed(&t[..at]);
        if head.chars().count() >= 4 {
            out.push(head);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn games_lose_their_edition_and_marks() {
        assert_eq!(tidy("The Witcher 3: Wild Hunt \u{2014} Remastered"), "The Witcher 3: Wild Hunt");
        assert_eq!(tidy("Grand Theft Auto IV: The Complete Edition"), "Grand Theft Auto IV");
        assert_eq!(tidy("Tom Clancy's Ghost Recon® Wildlands"), "Tom Clancy's Ghost Recon Wildlands");
        assert_eq!(tidy("The Elder Scrolls V: Skyrim Special Edition"), "The Elder Scrolls V: Skyrim");
        assert_eq!(tidy("Fallout 4: Game of the Year Edition"), "Fallout 4");
        assert_eq!(tidy("Red Dead Redemption 2"), "Red Dead Redemption 2");
        assert_eq!(tidy("Grand Theft Auto: San Andreas"), "Grand Theft Auto: San Andreas");
    }

    #[test]
    fn songs_lose_their_extras() {
        assert_eq!(tidy("Here Comes the Sun - Remastered 2009"), "Here Comes the Sun");
        assert_eq!(tidy("Bad Habits (feat. Someone)"), "Bad Habits");
        assert_eq!(tidy("Song [Official Video]"), "Song");
        assert_eq!(tidy("Hotel California - Live"), "Hotel California");
    }

    #[test]
    fn real_parts_of_a_name_stay() {
        // A dash that isn't followed by an extra is part of the name ("Artist - Song").
        assert_eq!(tidy("Daft Punk - One More Time"), "Daft Punk - One More Time");
        assert_eq!(tidy("Half-Life 2"), "Half-Life 2");
        // Brackets at the very start are part of the name.
        assert_eq!(tidy("(Don't Fear) The Reaper"), "(Don't Fear) The Reaper");
        // All extras: keep it as it was.
        assert_eq!(tidy("(Live)"), "(Live)");
        assert_eq!(tidy(""), "");
        // Brackets that are part of the name stay; letters that change size in lower case are fine.
        assert_eq!(tidy("I Want You (She's So Heavy)"), "I Want You (She's So Heavy)");
        assert_eq!(tidy("{130}{130} King Edition"), "{130}{130}");
        assert_eq!(tidy("{130}{130} Song - Remastered"), "{130}{130} Song");
    }

    #[test]
    fn a_long_name_can_drop_its_subtitle() {
        assert_eq!(choices("The Witcher 3: Wild Hunt \u{2014} Remastered"), vec!["The Witcher 3: Wild Hunt", "The Witcher 3"]);
        assert_eq!(choices("Red Dead Redemption 2"), vec!["Red Dead Redemption 2"]);
        // Too little before the colon to stand alone.
        assert_eq!(choices("X: The Game"), vec!["X: The Game"]);
    }
}
