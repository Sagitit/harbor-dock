//! Dock widgets: glanceable bits of information on the dock bar (now playing, weather,
//! resources, stocks, notifications), each in its own glass island beside the apps.
// Used by the dock from the shared-slot step on (plan task 3), which removes this.
#![allow(dead_code)]

use crate::config::Config;

/// The widgets there are.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum WidgetId {
    Music,
    Weather,
    Resources,
    Stocks,
    Notices,
}

impl WidgetId {
    pub const ALL: [WidgetId; 5] = [WidgetId::Music, WidgetId::Weather, WidgetId::Resources, WidgetId::Stocks, WidgetId::Notices];

    /// Its name in the settings file.
    pub fn key(self) -> &'static str {
        match self {
            WidgetId::Music => "music",
            WidgetId::Weather => "weather",
            WidgetId::Resources => "resources",
            WidgetId::Stocks => "stocks",
            WidgetId::Notices => "notifications",
        }
    }

    pub fn from_key(key: &str) -> Option<WidgetId> {
        Self::ALL.into_iter().find(|w| w.key().eq_ignore_ascii_case(key.trim()))
    }
}

/// Which side of the apps a widget sits on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Strip {
    Left,
    Right,
}

/// The widget is switched on in Settings.
pub fn enabled(cfg: &Config, id: WidgetId) -> bool {
    match id {
        WidgetId::Music => cfg.now_playing,
        WidgetId::Weather => cfg.weather,
        WidgetId::Resources => cfg.resources,
        WidgetId::Stocks => cfg.stocks,
        WidgetId::Notices => cfg.notices,
    }
}

/// The switched-on widgets in the order and side they sit: as saved, skipping names it doesn't
/// know and repeats; a widget switched on but not placed yet goes at the end of the left side.
pub fn order(cfg: &Config) -> Vec<(Strip, WidgetId)> {
    let mut out: Vec<(Strip, WidgetId)> = Vec::new();
    for entry in &cfg.widget_order {
        let (side, name) = entry.split_once(':').unwrap_or(("left", entry.as_str()));
        let strip = if side.trim().eq_ignore_ascii_case("right") { Strip::Right } else { Strip::Left };
        let Some(id) = WidgetId::from_key(name) else { continue };
        if enabled(cfg, id) && !out.iter().any(|(_, w)| *w == id) {
            out.push((strip, id));
        }
    }
    for id in WidgetId::ALL {
        if enabled(cfg, id) && !out.iter().any(|(_, w)| *w == id) {
            out.push((Strip::Left, id));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_default_is_music_left() {
        assert_eq!(order(&Config::default()), vec![(Strip::Left, WidgetId::Music)]);
    }

    #[test]
    fn order_skips_unknown_and_duplicates() {
        let mut c = Config::default();
        c.weather = true;
        c.widget_order = vec!["left:music".into(), "right:bogus".into(), "right:weather".into(), "left:weather".into()];
        assert_eq!(order(&c), vec![(Strip::Left, WidgetId::Music), (Strip::Right, WidgetId::Weather)]);
    }

    #[test]
    fn order_appends_newly_enabled_left() {
        let mut c = Config::default();
        c.stocks = true;
        assert_eq!(order(&c), vec![(Strip::Left, WidgetId::Music), (Strip::Left, WidgetId::Stocks)]);
    }

    #[test]
    fn order_drops_disabled() {
        let mut c = Config::default();
        c.now_playing = false;
        assert!(order(&c).is_empty());
    }
}
