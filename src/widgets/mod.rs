//! Dock widgets: glanceable bits of information on the dock bar (now playing, weather,
//! resources, stocks, BatteryHub, Steam), each in its own glass island beside the apps.

pub mod battery;
pub mod files;
pub mod flow;
pub mod music;
pub mod names;
pub mod paint;
pub mod pages;
pub mod resources;
pub mod slot;
pub mod steam;
pub mod stocks;
pub(crate) mod usage;
mod usage_data;
mod usage_source;
pub mod weather;

use crate::config::Config;
use crate::gfx::Gfx;
use windows::UI::Composition::{CompositionDrawingSurface, Compositor, SpriteVisual};
use windows::core::Result;

/// What a widget is drawn with.
pub struct Ctx<'a> {
    pub gfx: &'a Gfx,
    pub c: &'a Compositor,
    pub cfg: &'a Config,
    /// The dock's height and the widget's scale (the display's, sized with the dock).
    pub h: f32,
    pub s: f32,
    /// How round its glass's corners are (pixels), so what sits inside follows them.
    pub radius: f32,
    /// Light glass: draw dark.
    pub light: bool,
    /// The part under the mouse, and the part held down.
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    /// The width it was sized to (screen pixels); None: as wide as its content needs.
    pub width: Option<f32>,
}

impl Ctx<'_> {
    /// Whether its parts should move (not with animations off or Windows asking for less motion).
    pub fn animate(&self) -> bool {
        self.cfg.dock_ms() > 0 && !crate::motion::reduced()
    }
}

/// A widget as drawn: its width and its clickable parts' [left, right].
pub struct Drawn {
    pub w: f32,
    pub zones: Vec<[f32; 2]>,
    /// How narrow and how wide it can be made (resizing), its own pixels.
    pub min: f32,
    pub max: f32,
    /// Which of its layouts it drew (how much fits at this width): a change fades in.
    pub form: u8,
    /// The first of its items on show, when they don't all fit (0 otherwise): a change slides.
    pub page: u32,
}

/// One kind of widget: what it shows and what it does. Its place on the dock, glass, hover
/// and dragging are the slot's (see `slot`).
pub trait Widget {
    fn id(&self) -> WidgetId;
    /// Reads what it shows (from data gathered elsewhere). False: it shouldn't show now.
    fn update(&mut self, cfg: &Config) -> bool;
    /// Text that changes when its picture would.
    fn key(&self, ctx: &Ctx) -> String;
    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn>;
    /// Its picture's visual was made: add any live parts to it.
    fn attach(&mut self, _c: &Compositor, _sprite: &SpriteVisual) -> Result<()> {
        Ok(())
    }
    /// After every update (drawn again or not): keep live parts in step.
    fn sync(&mut self, _ctx: &Ctx) {}
    fn click(&mut self, zone: usize);
    /// A list to show instead of the click (several downloads, say): its entries, and what
    /// to do with the one picked. `open`: the list is already showing (it's being kept up to
    /// date), so it stays even if there's just one thing left in it.
    fn list(&self, _open: bool) -> Option<Vec<crate::menu::Entry>> {
        None
    }
    fn picked(&mut self, _id: usize) {}
    fn tip(&self, zone: usize) -> String;
    /// Pressed at (u, v) from its top-left: true if it takes the drag itself (a slider).
    fn on_press(&mut self, _u: f32, _v: f32, _s: f32) -> bool {
        false
    }
    fn on_drag(&mut self, _u: f32) {}
    fn on_release(&mut self, _u: f32) {}
    /// The mouse wheel turned over it (`steps` more than zero: on to the next items). True if
    /// it now shows others.
    fn scroll(&mut self, _steps: i32) -> bool {
        false
    }
    /// Its parts are still moving to where they belong (it's drawn again every frame until not).
    fn moving(&self) -> bool {
        false
    }
}

/// The docks tucked away (by window): widgets pause only when every dock is.
static HIDDEN: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());
static DOCKS_SEEN: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

/// When a widget was last being resized (widgets that take turns wait while one is).
static RESIZED: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// A widget's edge is held (resizing), from the press to letting go.
static RESIZE_HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_resize_held(held: bool) {
    RESIZE_HELD.store(held, std::sync::atomic::Ordering::Relaxed);
    if !held {
        mark_resizing();
    }
}

/// A widget is being resized right now.
pub fn mark_resizing() {
    if let Ok(mut r) = RESIZED.lock() {
        *r = Some(std::time::Instant::now());
    }
}

/// Whether a widget's edge is held right now (resizing).
pub fn resize_held() -> bool {
    RESIZE_HELD.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether a widget was being resized in the last `d`.
pub fn resized_within(d: std::time::Duration) -> bool {
    if RESIZE_HELD.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    RESIZED.lock().ok().and_then(|r| *r).is_some_and(|t| t.elapsed() < d)
}

/// Whether the dock is showing (widgets that read things in the background pause while it's
/// tucked away).
pub fn dock_shown() -> bool {
    let hidden = HIDDEN.lock().map(|h| h.len()).unwrap_or(0);
    let seen = DOCKS_SEEN.lock().map(|s| s.len()).unwrap_or(0);
    hidden == 0 || hidden < seen
}

pub fn set_dock_shown(dock: isize, shown: bool) {
    if let Ok(mut s) = DOCKS_SEEN.lock() {
        if !s.contains(&dock) {
            s.push(dock);
        }
    }
    if let Ok(mut h) = HIDDEN.lock() {
        h.retain(|&d| d != dock);
        if !shown {
            h.push(dock);
        }
    }
}

/// A dock went away (its display was unplugged).
pub fn forget_dock(dock: isize) {
    if let Ok(mut s) = DOCKS_SEEN.lock() {
        s.retain(|&d| d != dock);
    }
    if let Ok(mut h) = HIDDEN.lock() {
        h.retain(|&d| d != dock);
    }
}

/// A new widget of this kind.
pub fn make(id: WidgetId) -> Option<Box<dyn Widget>> {
    match id {
        WidgetId::Music => Some(Box::new(music::MusicWidget::default())),
        WidgetId::Resources => Some(Box::new(resources::ResourcesWidget::default())),
        WidgetId::Weather => Some(Box::new(weather::WeatherWidget::default())),
        WidgetId::Stocks => Some(Box::new(stocks::StocksWidget::default())),
        WidgetId::Battery => Some(Box::new(battery::BatteryWidget::default())),
        WidgetId::Steam => Some(Box::new(steam::SteamWidget::default())),
        WidgetId::CodexUsage => Some(Box::new(usage::UsageWidget::new(usage_source::Provider::Codex))),
        WidgetId::ClaudeUsage => Some(Box::new(usage::UsageWidget::new(usage_source::Provider::Claude))),
    }
}

/// The widgets there are.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum WidgetId {
    Music,
    Weather,
    Resources,
    Stocks,
    Battery,
    Steam,
    CodexUsage,
    ClaudeUsage,
}

impl WidgetId {
    pub const ALL: [WidgetId; 8] = [WidgetId::Music, WidgetId::Weather, WidgetId::Resources, WidgetId::Stocks, WidgetId::Battery, WidgetId::Steam, WidgetId::CodexUsage, WidgetId::ClaudeUsage];

    /// Its name in the settings file.
    /// Its name, as menus show it.
    pub fn title(self) -> &'static str {
        match self {
            WidgetId::Music => "Now playing",
            WidgetId::Weather => "Weather",
            WidgetId::Resources => "Resources",
            WidgetId::Stocks => "Stocks",
            WidgetId::Battery => "BatteryHub",
            WidgetId::Steam => "Downloads",
            WidgetId::CodexUsage => "Codex Usage",
            WidgetId::ClaudeUsage => "Claude Usage",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            WidgetId::Music => "music",
            WidgetId::Weather => "weather",
            WidgetId::Resources => "resources",
            WidgetId::Stocks => "stocks",
            WidgetId::Battery => "battery",
            WidgetId::Steam => "steam",
            WidgetId::CodexUsage => "codex_usage",
            WidgetId::ClaudeUsage => "claude_usage",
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
/// Switches a widget on or off (its setting).
pub fn set_enabled(cfg: &mut Config, id: WidgetId, on: bool) {
    match id {
        WidgetId::Music => cfg.now_playing = on,
        WidgetId::Weather => cfg.weather = on,
        WidgetId::Resources => cfg.resources = on,
        WidgetId::Stocks => cfg.stocks = on,
        WidgetId::Battery => cfg.battery_hub = on,
        WidgetId::Steam => cfg.steam_downloads = on,
        WidgetId::CodexUsage => cfg.codex_usage = on,
        WidgetId::ClaudeUsage => cfg.claude_usage = on,
    }
}

pub fn enabled(cfg: &Config, id: WidgetId) -> bool {
    match id {
        WidgetId::Music => cfg.now_playing,
        WidgetId::Weather => cfg.weather,
        WidgetId::Resources => cfg.resources,
        WidgetId::Stocks => cfg.stocks,
        WidgetId::Battery => cfg.battery_hub,
        WidgetId::Steam => cfg.steam_downloads,
        WidgetId::CodexUsage => cfg.codex_usage,
        WidgetId::ClaudeUsage => cfg.claude_usage,
    }
}

/// One of a widget's settings, as its right-click menu shows it.
#[derive(Clone, Copy, Debug)]
pub enum Opt {
    /// On or off.
    Switch { key: &'static str, label: &'static str },
    /// One of two answers for a setting that's on or off (°C or °F): ticked when it is `value`.
    Choice { key: &'static str, label: &'static str, value: bool },
    /// Typed in (a city, stock symbols): `hint` shows while it's empty.
    Text { key: &'static str, hint: &'static str, glyph: char },
}

#[cfg(test)]
impl Opt {
    pub fn key(&self) -> &'static str {
        match self {
            Opt::Switch { key, .. } | Opt::Choice { key, .. } | Opt::Text { key, .. } => key,
        }
    }
}

/// A widget's own settings, the same as on the Widgets page of Settings (its width aside:
/// that's dragged on the dock).
pub fn options(id: WidgetId) -> &'static [Opt] {
    use Opt::*;
    match id {
        WidgetId::Music => &[
            Switch { key: "now_playing_art", label: "Album art" },
            Switch { key: "now_playing_app_icon", label: "App logo" },
            Switch { key: "now_playing_controls", label: "Play buttons" },
            Switch { key: "now_playing_bar", label: "Progress bar" },
            Switch { key: "now_playing_paused", label: "Keep it when paused" },
        ],
        WidgetId::Weather => &[
            Text { key: "weather_city", hint: "Type a city, like London", glyph: '\u{E707}' },
            Choice { key: "weather_fahrenheit", label: "Celsius (\u{B0}C)", value: false },
            Choice { key: "weather_fahrenheit", label: "Fahrenheit (\u{B0}F)", value: true },
        ],
        WidgetId::Resources => &[
            Switch { key: "resources_cpu", label: "Processor" },
            Switch { key: "resources_memory", label: "Memory" },
            Switch { key: "resources_gpu", label: "Graphics" },
            Switch { key: "resources_network", label: "Network" },
        ],
        WidgetId::Stocks => &[Text { key: "stocks_symbols", hint: "Symbols, like AAPL, MSFT", glyph: '\u{E8EC}' }],
        WidgetId::Steam => &[Switch { key: "downloads_browsers", label: "Browser downloads" }],
        WidgetId::Battery | WidgetId::CodexUsage | WidgetId::ClaudeUsage => &[],
    }
}

/// An on/off setting a widget's menu shows, by its name in config.json.
pub fn flag(cfg: &Config, key: &str) -> Option<bool> {
    Some(match key {
        "now_playing_art" => cfg.now_playing_art,
        "now_playing_app_icon" => cfg.now_playing_app_icon,
        "now_playing_controls" => cfg.now_playing_controls,
        "now_playing_bar" => cfg.now_playing_bar,
        "now_playing_paused" => cfg.now_playing_paused,
        "weather_fahrenheit" => cfg.weather_fahrenheit,
        "resources_cpu" => cfg.resources_cpu,
        "resources_memory" => cfg.resources_memory,
        "resources_gpu" => cfg.resources_gpu,
        "resources_network" => cfg.resources_network,
        "downloads_browsers" => cfg.downloads_browsers,
        _ => return None,
    })
}

pub fn set_flag(cfg: &mut Config, key: &str, v: bool) {
    match key {
        "now_playing_art" => cfg.now_playing_art = v,
        "now_playing_app_icon" => cfg.now_playing_app_icon = v,
        "now_playing_controls" => cfg.now_playing_controls = v,
        "now_playing_bar" => cfg.now_playing_bar = v,
        "now_playing_paused" => cfg.now_playing_paused = v,
        "weather_fahrenheit" => cfg.weather_fahrenheit = v,
        "resources_cpu" => cfg.resources_cpu = v,
        "resources_memory" => cfg.resources_memory = v,
        "resources_gpu" => cfg.resources_gpu = v,
        "resources_network" => cfg.resources_network = v,
        "downloads_browsers" => cfg.downloads_browsers = v,
        _ => {}
    }
}

/// A typed-in setting a widget's menu shows.
pub fn text(cfg: &Config, key: &str) -> Option<String> {
    match key {
        "weather_city" => Some(cfg.weather_city.clone()),
        "stocks_symbols" => Some(cfg.stocks_symbols.clone()),
        _ => None,
    }
}

pub fn set_text(cfg: &mut Config, key: &str, v: &str) {
    match key {
        "weather_city" => cfg.weather_city = v.trim().to_string(),
        "stocks_symbols" => cfg.stocks_symbols = v.trim().to_string(),
        _ => {}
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

/// The order as it's saved (`widget_order`): "left:music", "right:weather"…
pub fn order_entries(order: &[(Strip, WidgetId)]) -> Vec<String> {
    order.iter().map(|(strip, id)| format!("{}:{}", if *strip == Strip::Right { "right" } else { "left" }, id.key())).collect()
}

/// The saved order after the shown widgets were rearranged: switched-off ones keep their
/// places in the list, the shown ones fill the other places in their new order (any left over
/// go at the end).
pub fn merge_order(saved: &[String], shown: &[(Strip, WidgetId)]) -> Vec<String> {
    let new = order_entries(shown);
    let mut next = new.iter();
    let name_of = |e: &String| e.split_once(':').map_or(e.as_str(), |p| p.1).trim().to_ascii_lowercase();
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for e in saved {
        // The same widget written twice (in two spellings) keeps only its first place.
        let name = name_of(e);
        if seen.contains(&name) {
            continue;
        }
        seen.push(name.clone());
        if shown.iter().any(|(_, id)| id.key() == name) {
            if let Some(n) = next.next() {
                out.push(n.clone());
            }
        } else {
            out.push(e.clone());
        }
    }
    out.extend(next.cloned());
    out
}

/// A widget to lay out: the width it wants and the narrowest it can be drawn (screen pixels).
#[derive(Clone, Copy, Debug)]
pub struct StripItem {
    pub id: WidgetId,
    pub want: f32,
    pub min: f32,
}

/// A widget laid out: `x` is how far its apps-side edge is from the apps (growing outward).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub id: WidgetId,
    pub x: f32,
    pub w: f32,
}

/// A saved width (100%-scale pixels) on a display at scale `s`.
pub fn px(saved: f32, s: f32) -> f32 {
    (saved * s).round()
}

/// Lays out both sides of widgets around the apps (centred on a `screen_w` wide screen) with
/// the clock and tray (`tray_w`, 0 for none) after the right side. When it doesn't all fit:
/// first the whole row slides along, then the widest widgets get narrower (down to their
/// narrowest), then widgets at the outer end of the longer side are left out. Returns both
/// sides and how far the apps move from the centre (negative: left).
pub fn fit(left: &[StripItem], right: &[StripItem], apps_w: f32, tray_w: f32, gap: f32, screen_w: f32) -> (Vec<Placed>, Vec<Placed>, f32) {
    let tray = if tray_w > 0.0 { gap + tray_w } else { 0.0 };
    let side = |items: &[StripItem], w: &dyn Fn(&StripItem) -> f32| items.iter().map(|i| w(i) + gap).sum::<f32>();
    let (mut left, mut right) = (left.to_vec(), right.to_vec());
    // Leave widgets out until even their narrowest fits.
    loop {
        let narrowest = side(&left, &|i| i.min) + apps_w + side(&right, &|i| i.min) + tray;
        if narrowest <= screen_w || (left.is_empty() && right.is_empty()) {
            break;
        }
        if side(&left, &|i| i.min) >= side(&right, &|i| i.min) && !left.is_empty() {
            left.pop();
        } else {
            right.pop();
        }
    }
    // Narrow the widest ones together, a level at a time, until the row fits.
    let mut widths: Vec<f32> = left.iter().chain(&right).map(|i| i.want.max(i.min)).collect();
    let mins: Vec<f32> = left.iter().chain(&right).map(|i| i.min).collect();
    let total = |w: &[f32]| w.iter().map(|w| w + gap).sum::<f32>() + apps_w + tray;
    let mut excess = total(&widths) - screen_w;
    while excess > 0.01 {
        let open: Vec<usize> = (0..widths.len()).filter(|&k| widths[k] > mins[k] + 0.01).collect();
        let Some(top) = open.iter().map(|&k| widths[k]).reduce(f32::max) else { break };
        let group: Vec<usize> = open.iter().copied().filter(|&k| widths[k] >= top - 0.01).collect();
        let next = open.iter().map(|&k| widths[k]).filter(|&w| w < top - 0.01).reduce(f32::max).unwrap_or(f32::NEG_INFINITY);
        let floor = group.iter().map(|&k| mins[k]).reduce(f32::max).unwrap_or(top);
        let step = (top - next).min(top - floor).min(excess / group.len() as f32);
        for &k in &group {
            widths[k] -= step;
        }
        excess -= step * group.len() as f32;
    }
    let place = |items: &[StripItem], widths: &[f32]| {
        let mut x = gap;
        items
            .iter()
            .zip(widths)
            .map(|(i, &w)| {
                let p = Placed { id: i.id, x, w };
                x += w + gap;
                p
            })
            .collect::<Vec<_>>()
    };
    let placed_l = place(&left, &widths[..left.len()]);
    let placed_r = place(&right, &widths[left.len()..]);
    // Slide the row back onto the screen.
    let l_w: f32 = placed_l.iter().map(|p| p.w + gap).sum();
    let r_w: f32 = placed_r.iter().map(|p| p.w + gap).sum::<f32>() + tray;
    let (left_edge, right_edge) = (screen_w / 2.0 - apps_w / 2.0 - l_w, screen_w / 2.0 + apps_w / 2.0 + r_w);
    let shift = if left_edge < 0.0 {
        -left_edge
    } else if right_edge > screen_w {
        screen_w - right_edge
    } else {
        0.0
    };
    (placed_l, placed_r, shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_widget_being_resized_counts_as_lately_resized() {
        mark_resizing();
        assert!(resized_within(std::time::Duration::from_secs(1)));
        assert!(!resized_within(std::time::Duration::ZERO));
    }

    #[test]
    fn order_entries_round_trip() {
        let mut c = Config::default();
        c.weather = true;
        c.stocks = true;
        let want = vec![(Strip::Right, WidgetId::Weather), (Strip::Left, WidgetId::Music), (Strip::Right, WidgetId::Stocks)];
        c.widget_order = order_entries(&want);
        assert_eq!(c.widget_order[0], "right:weather");
        assert_eq!(order(&c), want);
    }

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

    fn item(id: WidgetId, want: f32, min: f32) -> StripItem {
        StripItem { id, want, min }
    }

    #[test]
    fn fit_everything_fits_centred() {
        let (l, r, shift) = fit(&[item(WidgetId::Music, 100.0, 50.0)], &[item(WidgetId::Weather, 80.0, 50.0)], 400.0, 150.0, 10.0, 2000.0);
        assert_eq!(shift, 0.0);
        assert_eq!((l[0].x, l[0].w, r[0].w), (10.0, 100.0, 80.0));
    }

    #[test]
    fn fit_shifts_before_shrinking() {
        let (l, _, shift) = fit(&[item(WidgetId::Music, 600.0, 100.0)], &[], 400.0, 0.0, 10.0, 1400.0);
        assert_eq!(shift, 110.0);
        assert_eq!(l[0].w, 600.0);
    }

    #[test]
    fn fit_shrinks_to_min() {
        let left = [item(WidgetId::Music, 500.0, 100.0), item(WidgetId::Weather, 300.0, 100.0)];
        let (l, _, _) = fit(&left, &[], 400.0, 0.0, 10.0, 1000.0);
        assert_eq!((l[0].w, l[1].w), (290.0, 290.0));
    }

    #[test]
    fn fit_hides_outer_last() {
        let left = [item(WidgetId::Music, 200.0, 150.0), item(WidgetId::Weather, 200.0, 150.0)];
        let (l, r, _) = fit(&left, &[item(WidgetId::Stocks, 200.0, 150.0)], 400.0, 0.0, 10.0, 750.0);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].id, WidgetId::Music);
        assert_eq!((l[0].w, r[0].w), (165.0, 165.0));
    }

    #[test]
    fn widths_scale_with_dpi() {
        assert_eq!(px(100.0, 1.25), 125.0);
    }

    #[test]
    fn order_drops_disabled() {
        let mut c = Config::default();
        c.now_playing = false;
        assert!(order(&c).is_empty());
    }

    #[test]
    fn moving_keeps_switched_off_widgets_in_their_places() {
        let saved: Vec<String> = ["left:music", "left:weather", "right:stocks", "right:steam"].iter().map(|s| s.to_string()).collect();
        // Weather and Steam are off; Stocks was moved before Music, on the left.
        let shown = vec![(Strip::Left, WidgetId::Stocks), (Strip::Left, WidgetId::Music)];
        assert_eq!(merge_order(&saved, &shown), vec!["left:stocks", "left:weather", "left:music", "right:steam"]);
        // A shown widget the saved list lacks goes at the end.
        let shown = vec![(Strip::Left, WidgetId::Music), (Strip::Right, WidgetId::Battery)];
        assert_eq!(merge_order(&saved[..2], &shown), vec!["left:music", "left:weather", "right:battery"]);
        // Hand-written spellings count as the same widget.
        let saved = vec!["left: MUSIC ".to_string(), "left:weather".to_string()];
        let shown = vec![(Strip::Right, WidgetId::Music)];
        assert_eq!(merge_order(&saved, &shown), vec!["right:music", "left:weather"]);
        // The same widget written twice keeps one place.
        let two = vec![(Strip::Left, WidgetId::Music), (Strip::Left, WidgetId::Stocks)];
        let dup = vec!["left: MUSIC ".to_string(), "left:music".to_string(), "left:weather".to_string(), "left:stocks".to_string()];
        assert_eq!(merge_order(&dup, &two), vec!["left:music", "left:weather", "left:stocks"]);
        let saved = vec!["left: MUSIC ".to_string(), "left:music".to_string(), "left:weather".to_string()];
        assert_eq!(merge_order(&saved, &shown), vec!["right:music", "left:weather"]);
    }

    #[test]
    fn every_widget_can_be_switched_on_and_off() {
        let mut c = Config::default();
        for id in WidgetId::ALL {
            set_enabled(&mut c, id, true);
            assert!(enabled(&c, id), "{} on", id.key());
            assert!(!id.title().is_empty());
            set_enabled(&mut c, id, false);
            assert!(!enabled(&c, id), "{} off", id.key());
        }
    }

    #[test]
    fn every_menu_option_reads_back_what_it_sets() {
        let mut c = Config::default();
        for id in WidgetId::ALL {
            for o in options(id).iter().copied() {
                match o {
                    Opt::Switch { key, .. } => {
                        for v in [true, false] {
                            set_flag(&mut c, key, v);
                            assert_eq!(flag(&c, key), Some(v), "{key}");
                        }
                    }
                    Opt::Choice { key, value, .. } => {
                        set_flag(&mut c, key, value);
                        assert_eq!(flag(&c, key), Some(value), "{key}");
                    }
                    Opt::Text { key, .. } => {
                        set_text(&mut c, key, "Tokyo");
                        assert_eq!(text(&c, key).as_deref(), Some("Tokyo"), "{key}");
                    }
                }
            }
        }
        // The weather's units and city, and what the resources widget shows, are there.
        let keys: Vec<&str> = options(WidgetId::Weather).iter().chain(options(WidgetId::Resources).iter()).map(Opt::key).collect();
        for k in ["weather_city", "weather_fahrenheit", "resources_cpu", "resources_memory", "resources_gpu", "resources_network"] {
            assert!(keys.contains(&k), "{k}");
        }
    }
}
