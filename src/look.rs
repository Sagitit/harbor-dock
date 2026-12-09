//! Look styles: a style is only a set of values for the look settings. Picking one writes them
//! into the config; the Style switch shows whichever style the settings match, else Custom.

use crate::config::Config;

/// Windows is in dark mode (its apps' setting). The one place Harbor Dock asks.
pub fn dark() -> bool {
    crate::tiles::dark_mode()
}

/// Windows' "Transparency effects" are on (Settings > Personalization > Colours).
pub fn transparency() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut v = 1u32;
    let mut size = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as *mut _),
            Some(&mut size),
        )
    };
    !ok.is_ok() || v != 0
}

/// Glass with transparency effects off: frosty and nearly solid, same colours and edge, no blur
/// and no lens.
pub fn frost(g: crate::config::Glass) -> crate::config::Glass {
    let (r, gr, b, a) = g.tint;
    crate::config::Glass { tint: (r, gr, b, a.max(237)), blur: false, liquid: false, grain: false, mica: false, ..g }
}

/// Which way widgets and the clock area are drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Family {
    /// As before styles existed.
    Classic,
    /// Apple's widgets: a coloured tile, big bold numbers, grey labels, green bars.
    Apple,
    /// Windows 11: Fluent icons, semibold numbers, accent bars.
    Windows,
}

/// How widgets draw their text, labels and bars. `None`: the widget's own colour, as before.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WidgetLook {
    pub family: Family,
    /// Small labels (otherwise the ink, faded).
    pub sub: Option<(f32, f32, f32)>,
    /// Bars and rings.
    pub good: Option<(f32, f32, f32)>,
    /// Weight of the bold text (DirectWrite: 600 semibold, 700 bold).
    pub bold: u32,
    /// Smallest text, pixels at 100 % (0: as each widget sets it).
    pub small_min: f32,
    /// Bold numbers' size, times each widget's own.
    pub big_scale: f32,
    /// A coloured tile behind each widget's icon.
    pub app_tile: bool,
}

impl WidgetLook {
    /// Extra room after an icon that sits on a tile (the tile is wider than the icon).
    pub fn icon_gap(&self, s: f32) -> f32 {
        if self.app_tile { 6.0 * s } else { 0.0 }
    }
}

/// A colour from 0-255 parts.
pub fn rgb(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
}

/// The widget look for `cfg`, on light glass or not, with Windows' accent colour.
pub fn widget_look(cfg: &Config, light: bool, accent: (f32, f32, f32)) -> WidgetLook {
    let classic = WidgetLook { family: Family::Classic, sub: None, good: None, bold: 600, small_min: 0.0, big_scale: 1.0, app_tile: false };
    match cfg.widget_look.trim().to_ascii_lowercase().as_str() {
        "apple" => WidgetLook {
            family: Family::Apple,
            sub: Some(if light { rgb(0x6E, 0x6E, 0x73) } else { rgb(0x98, 0x98, 0x9F) }),
            good: Some(rgb(0x30, 0xD1, 0x58)),
            bold: 700,
            small_min: 12.0,
            big_scale: 1.15,
            app_tile: true,
        },
        "windows" => WidgetLook {
            family: Family::Windows,
            sub: Some(if light { rgb(0x5F, 0x5F, 0x5F) } else { rgb(0xC5, 0xC5, 0xC5) }),
            good: Some(accent),
            bold: 600,
            small_min: 12.0,
            big_scale: 1.0,
            app_tile: false,
        },
        _ => classic,
    }
}

/// [`widget_look`] with the Windows accent read now (only the Windows look asks for it).
pub fn widget_look_now(cfg: &Config, light: bool) -> WidgetLook {
    let accent = if cfg.widget_look.trim().eq_ignore_ascii_case("windows") {
        let a = crate::settings::theme().1;
        (a.r, a.g, a.b)
    } else {
        (0.0, 0.0, 0.0)
    };
    widget_look(cfg, light, accent)
}

/// How menus are drawn: sizes in pixels at 100 %, and colours where they differ from Windows'.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuLook {
    pub row_h: f32,
    pub font: f32,
    pub inset: f32,
    /// The menu panel's corners.
    pub radius: f32,
    /// The highlight's corners.
    pub hl_radius: f32,
    /// Some: the highlight is filled with this colour and its row's text turns white (Apple).
    pub hl_fill: Option<(f32, f32, f32)>,
    /// A switch's track when on; None: the Windows accent.
    pub on: Option<(f32, f32, f32)>,
    /// The tick; None: the Windows accent.
    pub tick: Option<(f32, f32, f32)>,
}

pub fn menu_look(cfg: &Config) -> MenuLook {
    if cfg.menu_look.trim().eq_ignore_ascii_case("compact") {
        let blue = rgb(0x00, 0x64, 0xD2);
        MenuLook { row_h: 24.0, font: 13.0, inset: 5.0, radius: 10.0, hl_radius: 6.0, hl_fill: Some(blue), on: Some(rgb(0x30, 0xD1, 0x58)), tick: Some(blue) }
    } else {
        MenuLook { row_h: 34.0, font: 13.0, inset: 5.0, radius: 8.0, hl_radius: 4.0, hl_fill: None, on: None, tick: None }
    }
}

/// How Quick Settings is laid out (pixels at 100 %).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QsLook {
    pub tile_h: f32,
    /// The button's name sits inside its card (Apple), not under it.
    pub label_inside: bool,
    /// From one row of buttons to the next.
    pub pitch: f32,
    pub slider_h: f32,
    pub tile_r: f32,
    /// Buttons and sliders sit on their own cards.
    pub cards: bool,
    /// Apple: the round icon of a button that's on.
    pub on_disc: (f32, f32, f32),
}

pub fn qs_look(cfg: &Config) -> QsLook {
    if apple_popups(cfg) {
        QsLook { tile_h: 64.0, label_inside: true, pitch: 74.0, slider_h: 54.0, tile_r: 16.0, cards: true, on_disc: rgb(0x00, 0x64, 0xD2) }
    } else {
        QsLook { tile_h: 48.0, label_inside: false, pitch: 80.0, slider_h: 48.0, tile_r: 4.0, cards: false, on_disc: rgb(0x00, 0x64, 0xD2) }
    }
}

/// How the calendar is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CalLook {
    /// Notifications and the month sit on their own cards.
    pub cards: bool,
    /// Today's circle; None: the Windows accent.
    pub today: Option<(f32, f32, f32)>,
    /// Windows 11: the notifications in a panel of their own, above the calendar.
    pub split: bool,
}

pub fn cal_look(cfg: &Config) -> CalLook {
    let split = cfg.popup_look.trim().eq_ignore_ascii_case("windows");
    if apple_popups(cfg) { CalLook { cards: true, today: Some(rgb(0xD7, 0x00, 0x15)), split: false } } else { CalLook { cards: false, today: None, split } }
}

fn apple_popups(cfg: &Config) -> bool {
    cfg.popup_look.trim().eq_ignore_ascii_case("apple")
}

/// A card inside a pop-up: a plain fill (never glass on glass), lighter on dark, darker on light.
pub fn card_fill(dark: bool) -> (f32, f32, f32, f32) {
    if dark { (1.0, 1.0, 1.0, 0.09) } else { (0.0, 0.0, 0.0, 0.05) }
}

/// The running-app mark's colour: the setting, or the Windows accent for "accent".
pub fn mark_color(cfg: &Config) -> (u8, u8, u8, u8) {
    if cfg.indicator_color.trim().eq_ignore_ascii_case("accent") {
        let a = crate::settings::theme().1;
        let to = |v: f32| (v * 255.0).round() as u8;
        return (to(a.r), to(a.g), to(a.b), 255);
    }
    crate::config::parse_color(&cfg.indicator_color, (255, 255, 255, 224))
}

/// The styles: (id, name shown in Settings). "custom" is any other set of look settings.
pub const STYLES: [(&str, &str); 4] = [("apple", "Apple"), ("apple-glass", "Apple glass"), ("liquid", "Liquid Glass"), ("windows", "Windows")];

/// The look settings a style sets.
struct Values {
    background: &'static str,
    blur: bool,
    border: &'static str,
    radius: f32,
    icon_style: &'static str,
    /// None: the style leaves the icon shape alone (Windows draws icons without tiles).
    icon_shape: Option<&'static str>,
    indicator: &'static str,
    indicator_color: &'static str,
    widget_look: &'static str,
    menu_look: &'static str,
    popup_look: &'static str,
}

fn values(id: &str) -> Option<Values> {
    let apple = |background, blur, border, radius| Values {
        background,
        blur,
        border,
        radius,
        icon_style: "flat",
        icon_shape: Some("squircle"),
        indicator: "dot",
        indicator_color: "#FFFFFFE0",
        widget_look: "apple",
        menu_look: "compact",
        popup_look: "apple",
    };
    Some(match id {
        "apple" => apple("card", false, "#FFFFFF12", 20.0),
        "apple-glass" => apple("card-glass", true, "#FFFFFF21", 20.0),
        "liquid" => apple("liquid", true, "#FFFFFF2E", 22.0),
        "windows" => Values {
            background: "acrylic",
            blur: true,
            border: "#FFFFFF14",
            radius: 8.0,
            icon_style: "freeform",
            icon_shape: None,
            indicator: "line",
            indicator_color: "accent",
            widget_look: "windows",
            menu_look: "roomy",
            popup_look: "windows",
        },
        _ => return None,
    })
}

/// Writes style `id`'s values into the look settings; other settings are left alone.
/// An unknown id (and "custom") changes nothing.
pub fn apply_style(cfg: &mut Config, id: &str) {
    let Some(v) = values(id) else { return };
    cfg.background_color = v.background.into();
    cfg.background_blur = v.blur;
    cfg.border_color = v.border.into();
    cfg.corner_radius = v.radius;
    if let Some(shape) = v.icon_shape {
        cfg.icon_shape = shape.into();
    }
    cfg.select_icon_style(v.icon_style);
    cfg.icon_background = "auto".into();
    cfg.indicator_style = v.indicator.into();
    cfg.indicator_color = v.indicator_color.into();
    cfg.widget_look = v.widget_look.into();
    cfg.menu_look = v.menu_look.into();
    cfg.popup_look = v.popup_look.into();
}

/// The style the look settings match exactly, or "custom".
pub fn current_style(cfg: &Config) -> &'static str {
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b);
    STYLES
        .iter()
        .find(|(id, _)| {
            let v = values(id).expect("every listed style has values");
            same(&cfg.background_color, v.background)
                && cfg.background_blur == v.blur
                && same(&cfg.border_color, v.border)
                && (cfg.corner_radius - v.radius).abs() < 0.5
                && cfg.effective_icon_style() == crate::gfx::IconStyle::from_setting(v.icon_style)
                && v.icon_shape.is_none_or(|s| same(&cfg.icon_shape, s))
                && same(if cfg.icon_background.trim().is_empty() { "auto" } else { &cfg.icon_background }, "auto")
                && same(&cfg.indicator_style, v.indicator)
                && same(&cfg.indicator_color, v.indicator_color)
                && same(&cfg.widget_look, v.widget_look)
                && same(&cfg.menu_look, v.menu_look)
                && same(&cfg.popup_look, v.popup_look)
        })
        .map_or("custom", |s| s.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_widgets_draw_as_before() {
        let l = widget_look(&Config::default(), false, (0.0, 0.47, 0.84));
        assert!(matches!(l.family, Family::Classic));
        assert_eq!((l.sub, l.good, l.bold, l.small_min, l.big_scale, l.app_tile), (None, None, 600, 0.0, 1.0, false));
    }

    #[test]
    fn apple_labels_are_grey_and_at_least_12px() {
        let c = Config { widget_look: "apple".into(), ..Config::default() };
        let d = widget_look(&c, false, (0.0, 0.47, 0.84));
        assert_eq!(d.sub, Some(rgb(0x98, 0x98, 0x9F)));
        assert_eq!(widget_look(&c, true, (0.0, 0.47, 0.84)).sub, Some(rgb(0x6E, 0x6E, 0x73)));
        assert!(d.small_min >= 12.0 && d.app_tile && d.bold == 700 && d.big_scale > 1.0);
        assert_eq!(d.good, Some(rgb(0x30, 0xD1, 0x58)));
    }

    #[test]
    fn only_tiled_icons_get_extra_room() {
        let tiled = widget_look(&Config { widget_look: "apple".into(), ..Config::default() }, false, (0.0, 0.0, 0.0));
        assert_eq!(tiled.icon_gap(1.5), 9.0);
        assert_eq!(widget_look(&Config::default(), false, (0.0, 0.0, 0.0)).icon_gap(1.5), 0.0);
    }

    #[test]
    fn windows_bars_use_the_accent() {
        let c = Config { widget_look: "windows".into(), ..Config::default() };
        let l = widget_look(&c, false, (0.1, 0.2, 0.3));
        assert_eq!(l.good, Some((0.1, 0.2, 0.3)));
        assert!(l.small_min >= 12.0 && !l.app_tile);
    }

    #[test]
    fn a_mark_colour_is_read_as_is_and_accent_is_the_windows_accent() {
        let c = Config { indicator_color: "#30D158FF".into(), ..Config::default() };
        assert_eq!(mark_color(&c), (0x30, 0xD1, 0x58, 0xFF));
        let a = crate::settings::theme().1;
        let c = Config { indicator_color: "accent".into(), ..Config::default() };
        let to = |v: f32| (v * 255.0).round() as u8;
        assert_eq!(mark_color(&c), (to(a.r), to(a.g), to(a.b), 255));
    }

    #[test]
    fn todays_defaults_show_custom() {
        assert_eq!(current_style(&Config::default()), "custom");
    }

    #[test]
    fn each_style_matches_itself_after_apply() {
        for (id, _) in STYLES {
            let mut c = Config::default();
            apply_style(&mut c, id);
            assert_eq!(current_style(&c), id);
        }
    }

    #[test]
    fn one_hand_change_shows_custom_and_undoing_it_shows_the_style() {
        let mut c = Config::default();
        apply_style(&mut c, "apple");
        c.corner_radius = 12.0;
        assert_eq!(current_style(&c), "custom");
        c.corner_radius = 20.0;
        assert_eq!(current_style(&c), "apple");
    }

    #[test]
    fn applying_a_style_leaves_behaviour_settings_alone() {
        let mut c = Config { auto_hide: true, clock_seconds: true, icon_size: 61.0, ..Config::default() };
        apply_style(&mut c, "windows");
        assert!(c.auto_hide && c.clock_seconds);
        assert_eq!(c.icon_size, 61.0);
    }

    #[test]
    fn an_old_config_without_menu_look_loads_as_roomy() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c.menu_look, "roomy");
    }

    #[test]
    fn one_menu_change_shows_custom() {
        let mut c = Config::default();
        apply_style(&mut c, "apple");
        assert_eq!(c.menu_look, "compact");
        c.menu_look = "roomy".into();
        assert_eq!(current_style(&c), "custom");
        apply_style(&mut c, "windows");
        assert_eq!(c.menu_look, "roomy");
    }

    #[test]
    fn popup_look_loads_as_classic_and_follows_the_style() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c.popup_look, "classic");
        let mut c = Config::default();
        apply_style(&mut c, "liquid");
        assert_eq!(c.popup_look, "apple");
        c.popup_look = "classic".into();
        assert_eq!(current_style(&c), "custom");
        apply_style(&mut c, "windows");
        assert_eq!(c.popup_look, "windows");
    }

    #[test]
    fn classic_popups_are_todays() {
        let q = qs_look(&Config::default());
        assert_eq!((q.tile_h, q.label_inside, q.pitch, q.slider_h, q.tile_r, q.cards), (48.0, false, 80.0, 48.0, 4.0, false));
        let c = cal_look(&Config::default());
        assert_eq!((c.cards, c.today, c.split), (false, None, false));
    }

    #[test]
    fn windows_popups_split_the_calendar_and_keep_quick_settings() {
        let cfg = Config { popup_look: "windows".into(), ..Config::default() };
        let c = cal_look(&cfg);
        assert!(c.split && !c.cards && c.today.is_none());
        assert_eq!(qs_look(&cfg), qs_look(&Config::default()));
    }

    #[test]
    fn apple_popups_are_cards() {
        let cfg = Config { popup_look: "apple".into(), ..Config::default() };
        let q = qs_look(&cfg);
        assert!(q.cards && q.label_inside && q.tile_h > 48.0 && q.tile_r >= 16.0);
        // Deep enough behind white text to read easily (at least 4.5:1).
        assert_eq!(cal_look(&cfg).today, Some(rgb(0xD7, 0x00, 0x15)));
        assert_eq!(q.on_disc, rgb(0x00, 0x64, 0xD2));
        // With five sliders and the Add section open, no taller than Windows (it must fit
        // above the dock on small screens).
        let classic = qs_look(&Config::default());
        assert!(5.0 * q.slider_h + 4.0 * q.pitch <= 5.0 * classic.slider_h + 4.0 * classic.pitch + 8.0);
    }

    #[test]
    fn roomy_menus_are_todays() {
        let m = menu_look(&Config::default());
        assert_eq!((m.row_h, m.font, m.inset, m.radius, m.hl_radius), (34.0, 13.0, 5.0, 8.0, 4.0));
        assert_eq!((m.hl_fill, m.on, m.tick), (None, None, None));
    }

    #[test]
    fn compact_menus_are_apple_blue_and_green() {
        let m = menu_look(&Config { menu_look: "compact".into(), ..Config::default() });
        assert_eq!((m.row_h, m.radius, m.hl_radius), (24.0, 10.0, 6.0));
        // Dark enough behind white text to read easily (at least 4.5:1).
        assert_eq!(m.hl_fill, Some(rgb(0x00, 0x64, 0xD2)));
        assert_eq!(m.on, Some(rgb(0x30, 0xD1, 0x58)));
    }

    #[test]
    fn an_old_config_without_widget_look_loads_as_classic() {
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c.widget_look, "classic");
    }
}
