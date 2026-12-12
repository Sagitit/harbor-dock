//! Weather: the sky and temperature for the city typed in Settings, from Open-Meteo (free,
//! no key, no location prompt). Fetched on a thread of its own every 15 minutes, and again
//! when the city or the unit changes; when it can't update, the last reading stays, greyed.

use super::paint::{Face, measure, paint};
use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows::UI::Composition::CompositionDrawingSurface;
use windows::core::*;

/// Now and today.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Weather {
    pub temp: f32,
    pub code: u32,
    pub is_day: bool,
    pub high: f32,
    pub low: f32,
}

/// The first place found for a city: latitude, longitude and its name.
pub fn parse_place(json: &[u8]) -> Option<(f64, f64, String)> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let r = v.get("results")?.get(0)?;
    Some((r.get("latitude")?.as_f64()?, r.get("longitude")?.as_f64()?, r.get("name")?.as_str()?.to_string()))
}

/// The forecast's current temperature and sky, and today's high and low.
pub fn parse_now(json: &[u8]) -> Option<Weather> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let cur = v.get("current")?;
    let day = v.get("daily")?;
    let first = |k: &str| day.get(k)?.get(0)?.as_f64();
    Some(Weather {
        temp: cur.get("temperature_2m")?.as_f64()? as f32,
        code: cur.get("weather_code")?.as_u64()? as u32,
        is_day: match cur.get("is_day")?.as_u64()? {
            0 => false,
            1 => true,
            _ => return None,
        },
        high: first("temperature_2m_max")? as f32,
        low: first("temperature_2m_min")? as f32,
    })
}

/// A weather code (WMO) as a word and a picture.
pub fn describe(code: u32, is_day: bool) -> (&'static str, &'static str) {
    match code {
        0 if !is_day => ("Clear", "\u{1F319}"),
        1 if !is_day => ("Mostly clear", "\u{1F319}"),
        2 if !is_day => ("Partly cloudy", "\u{2601}\u{FE0F}"),
        0 => ("Clear", "\u{2600}\u{FE0F}"),
        1 => ("Mostly clear", "\u{1F324}\u{FE0F}"),
        2 => ("Partly cloudy", "\u{26C5}"),
        3 => ("Cloudy", "\u{2601}\u{FE0F}"),
        45 | 48 => ("Fog", "\u{1F32B}\u{FE0F}"),
        51..=57 => ("Drizzle", "\u{1F326}\u{FE0F}"),
        61..=67 | 80..=82 => ("Rain", "\u{1F327}\u{FE0F}"),
        71..=77 | 85 | 86 => ("Snow", "\u{1F328}\u{FE0F}"),
        95..=99 => ("Thunderstorm", "\u{26C8}\u{FE0F}"),
        _ => ("Cloudy", "\u{2601}\u{FE0F}"),
    }
}

/// Text made safe to put in a web address.
fn escape(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn place_url(city: &str) -> String {
    format!("https://geocoding-api.open-meteo.com/v1/search?name={}&count=1", escape(city.trim()))
}

fn forecast_url(lat: f64, lon: f64, fahrenheit: bool) -> String {
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,weather_code,is_day&daily=temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=1{}",
        if fahrenheit { "&temperature_unit=fahrenheit" } else { "" }
    )
}

/// What the reader thread knows.
#[derive(Default)]
struct State {
    /// The city and unit wanted (set by the widget), and the ones last fetched for.
    want: (String, bool),
    got_for: (String, bool),
    place: Option<(f64, f64, String)>,
    now: Option<Weather>,
    fetched: Option<Instant>,
    /// The last try failed: the reading shown is old.
    failed: bool,
    /// No such city.
    unknown: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static WANTED: AtomicUsize = AtomicUsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
/// Wakes the reader early (the city or unit changed).
static NUDGE: AtomicBool = AtomicBool::new(false);

const EVERY: Duration = Duration::from_secs(15 * 60);
const RETRY: Duration = Duration::from_secs(2 * 60);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let mut g = STATE.lock().ok()?;
    Some(f(g.get_or_insert_with(State::default)))
}

/// Fetches when the city or unit changed, every 15 minutes, and every 2 after a failure.
fn start() {
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        loop {
            if WANTED.load(Ordering::Relaxed) == 0 {
                STARTED.store(false, Ordering::Relaxed);
                return;
            }
            let job = with_state(|st| {
                let due = match st.fetched {
                    None => true,
                    Some(t) => t.elapsed() >= if st.failed { RETRY } else { EVERY },
                };
                (st.want != st.got_for || due).then(|| (st.want.clone(), st.place.clone().filter(|_| st.want.0 == st.got_for.0)))
            })
            .flatten();
            if let Some(((city, fahrenheit), known)) = job {
                if !city.trim().is_empty() && super::dock_shown() {
                    fetch(&city, fahrenheit, known);
                    crate::media::poke();
                }
            }
            // Sleep, waking early when nudged.
            for _ in 0..50 {
                if NUDGE.swap(false, Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    });
}

fn fetch(city: &str, fahrenheit: bool, known: Option<(f64, f64, String)>) {
    use crate::diagnostics::{self, Operation, Outcome};
    let activity = diagnostics::begin_activity(Operation::Weather);
    let place = match known {
        Some(p) => Some(p),
        None => match crate::net::get(&place_url(city), 256 * 1024, "application/json") {
            Ok(body) => match parse_place(&body) {
                Some(p) => Some(p),
                None => {
                    diagnostics::finish_activity(activity, Outcome::Unavailable);
                    with_state(|st| {
                        st.unknown = true;
                        st.now = None;
                        st.place = None;
                        st.fetched = Some(Instant::now());
                        st.got_for = (city.to_string(), fahrenheit);
                    });
                    return;
                }
            },
            Err(_) => None,
        },
    };
    let now = place.as_ref().and_then(|p| crate::net::get(&forecast_url(p.0, p.1, fahrenheit), 256 * 1024, "application/json").ok()).and_then(|b| parse_now(&b));
    diagnostics::finish_activity(activity, Outcome::result(now.is_some()));
    with_state(|st| {
        st.fetched = Some(Instant::now());
        st.unknown = false;
        match now {
            Some(w) => {
                st.now = Some(w);
                st.place = place;
                st.failed = false;
                st.got_for = (city.to_string(), fahrenheit);
            }
            None => {
                st.failed = true;
                // A different city: the old one's reading would be wrong.
                if st.got_for.0 != city {
                    st.now = None;
                    st.place = place;
                } else if st.got_for.1 != fahrenheit {
                    // Same city, other unit: show the reading it has, in the new unit.
                    if let Some(w) = st.now.as_mut() {
                        let conv = |t: f32| if fahrenheit { t * 9.0 / 5.0 + 32.0 } else { (t - 32.0) * 5.0 / 9.0 };
                        w.temp = conv(w.temp);
                        w.high = conv(w.high);
                        w.low = conv(w.low);
                    }
                }
                st.got_for = (city.to_string(), fahrenheit);
            }
        }
    });
}

/// What's shown.
#[derive(Clone, Default, PartialEq)]
struct Look {
    city: String,
    now: Option<Weather>,
    stale: bool,
    unknown: bool,
    fahrenheit: bool,
}

pub struct WeatherWidget {
    look: Look,
    engine: Option<Rc<crate::gfx::Engine>>,
    /// Its parts gliding to their places as it's made wider or narrower.
    flow: super::flow::Flow,
}

impl Default for WeatherWidget {
    fn default() -> Self {
        WANTED.fetch_add(1, Ordering::Relaxed);
        WeatherWidget { look: Look::default(), engine: None, flow: Default::default() }
    }
}

impl Drop for WeatherWidget {
    fn drop(&mut self) {
        WANTED.fetch_sub(1, Ordering::Relaxed);
    }
}

impl WeatherWidget {
    /// The words for the label and the widest view.
    fn words(&self) -> (String, String, String) {
        let l = &self.look;
        match l.now {
            Some(w) => {
                let deg = |t: f32| format!("{:.0}\u{B0}", t);
                (deg(w.temp), describe(w.code, w.is_day).0.to_string(), format!("H {} L {}", deg(w.high), deg(w.low)))
            }
            None => (String::new(), String::new(), String::new()),
        }
    }
}

impl Widget for WeatherWidget {
    fn id(&self) -> WidgetId {
        WidgetId::Weather
    }

    fn update(&mut self, cfg: &Config) -> bool {
        start();
        let want = (cfg.weather_city.trim().to_string(), cfg.weather_fahrenheit);
        let look = with_state(|st| {
            if st.want != want {
                st.want = want.clone();
                NUDGE.store(true, Ordering::Relaxed);
            }
            let fresh = st.got_for == want;
            Look {
                city: st.place.as_ref().filter(|_| fresh).map_or(want.0.clone(), |p| p.2.clone()),
                // A reading in the other unit or for another city isn't shown.
                now: st.now.filter(|_| fresh),
                stale: st.failed,
                unknown: st.unknown && fresh,
                fahrenheit: want.1,
            }
        });
        self.look = look.unwrap_or_default();
        true
    }

    fn moving(&self) -> bool {
        self.flow.moving(std::time::Instant::now())
    }

    fn key(&self, _ctx: &Ctx) -> String {
        let l = &self.look;
        format!("{}|{:?}|{}|{}|{}", l.city, l.now, l.stale, l.unknown, l.fahrenheit)
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        self.engine = Some(ctx.gfx.engine());
        let s = ctx.s;
        let (pad, size) = (14.0 * s, 13.0 * s);
        let l = self.look.clone();
        let (temp, word, range) = self.words();
        // Without a reading: a short message in place of the temperature.
        let message = if l.city.is_empty() {
            Some("Set city")
        } else if l.unknown {
            Some("City not found")
        } else if l.now.is_none() {
            Some(if l.stale { "Can't update" } else { "Loading\u{2026}" })
        } else {
            None
        };
        let icon = l.now.map_or("\u{1F321}\u{FE0F}", |w| describe(w.code, w.is_day).1);
        let icon_w = 24.0 * s;
        let big = 16.0 * s;
        let main = message.map_or(temp.clone(), |m| m.to_string());
        let main_face = if message.is_some() { Face::Text } else { Face::Bold };
        let main_size = if message.is_some() { size } else { big };
        let main_w = measure(ctx, &main, main_face, main_size).ceil();
        let base = 2.0 * pad + icon_w + 8.0 * s + main_w;
        // Wider: the sky in words; widest: today's high and low and the city.
        let word_w = measure(ctx, &word, Face::Text, size).ceil();
        let extra_text = format!("{range} \u{B7} {}", l.city);
        let extra_w = measure(ctx, &extra_text, Face::Text, 11.5 * s).ceil();
        let with_word = base + 10.0 * s + word_w.max(extra_w.min(word_w));
        let full = base + 10.0 * s + word_w.max(extra_w);
        let min = base.ceil();
        let max = (520.0 * s).max(min);
        let natural = if message.is_some() { base } else { full };
        let w = ctx.width.unwrap_or(natural).clamp(min, max).round();
        let show_word = message.is_none() && w + 0.5 >= with_word;
        let show_extra = message.is_none() && w + 0.5 >= full;
        let alpha = if l.stale { 0.5 } else { 0.96 };
        let (hover, pressed) = (ctx.hover == Some(0), ctx.pressed == Some(0));
        // Its parts: 0 the icon, 1 the temperature, 2 the sky in words, 3 the high/low and city.
        // Made wider or narrower, they glide to their places, the words fading in or out.
        let used = if show_extra { full } else if show_word { with_word } else { base };
        let x0 = ((w - used) / 2.0 + pad).round();
        let tx = x0 + icon_w + 8.0 * s;
        let wx = tx + main_w + 10.0 * s;
        let c = w / 2.0;
        let mut target = vec![(0, x0 - c, 0.0), (1, tx - c, 0.0)];
        if show_extra {
            target.push((2, wx - c, -8.0 * s));
            target.push((3, wx - c, 9.0 * s));
        } else if show_word {
            target.push((2, wx - c, 0.0));
        }
        let parts = self.flow.at(&target, std::time::Instant::now(), ctx.animate(), s);
        paint(ctx, surface, w, |p| {
            if hover {
                p.hover(0.0, w, pressed)?;
            }
            let mid = (p.h / 2.0).round();
            for part in &parts {
                let (x, y, a) = (part.x + c, mid + part.y, part.a);
                match part.id {
                    0 => p.text(icon, x, y, x + icon_w + 4.0 * s, Face::Emoji, 18.0 * s, p.ink(), if l.stale { 0.55 } else { 1.0 } * a)?,
                    1 => p.text(&main, x, y, x + main_w + 2.0 * s, main_face, main_size, p.ink(), alpha * a)?,
                    2 => p.text(&word, x, y, w - pad, Face::Text, size, p.ink(), alpha * a)?,
                    _ => p.text(&extra_text, x, y, w - pad, Face::Text, 11.5 * s, p.ink(), alpha * 0.65 * a)?,
                };
            }
            Ok(())
        })?;
        Ok(Drawn { w, zones: vec![[0.0, w]], min, max, form: if show_extra { 2 } else if show_word { 1 } else { 0 }, page: 0 })
    }

    fn click(&mut self, _zone: usize) {
        let city = self.look.city.trim().to_string();
        if city.is_empty() || self.look.unknown {
            if let Some(e) = &self.engine {
                crate::settings::open_widget(e, crate::widgets::WidgetId::Weather);
            }
            return;
        }
        // The Windows Weather app if it's there, or the forecast in the browser.
        let app = unsafe {
            use windows::Win32::System::Registry::*;
            let mut key = HKEY::default();
            let found = RegOpenKeyExW(HKEY_CLASSES_ROOT, w!("bingweather"), 0, KEY_READ, &mut key).is_ok();
            if found {
                let _ = RegCloseKey(key);
            }
            found
        };
        if app {
            crate::apps::launch("bingweather:", "");
        } else {
            crate::apps::launch(&format!("https://www.bing.com/search?q=weather+{}", escape(&city)), "");
        }
    }

    fn tip(&self, _zone: usize) -> String {
        let l = &self.look;
        if l.city.is_empty() {
            return "Weather: click to choose a city".into();
        }
        if l.unknown {
            return format!("Couldn't find \u{201C}{}\u{201D}: click to change it", l.city);
        }
        if l.now.is_none() {
            return format!("Weather for {}", l.city);
        }
        let (temp, word, range) = self.words();
        let mut t = format!("{word} \u{B7} {temp} \u{B7} {range} \u{B7} {}", l.city);
        if l.stale {
            t.push_str(" \u{B7} couldn't update");
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: &[u8] = br#"{"results":[{"id":292223,"name":"Dubai","latitude":25.07725,"longitude":55.30927,"elevation":7.0,"country":"United Arab Emirates","admin1":"Dubai"}],"generationtime_ms":0.6}"#;
    const NOW: &str = r#"{"latitude":25.0,"longitude":55.25,"current_units":{"temperature_2m":"C"},"current":{"time":"2026-12-09T03:00","interval":900,"temperature_2m":21.4,"weather_code":0,"is_day":0},"daily":{"time":["2026-12-09"],"temperature_2m_max":[26.1],"temperature_2m_min":[19.8]}}"#;

    #[test]
    fn parse_place_dubai() {
        let (lat, lon, name) = parse_place(PLACE).unwrap();
        assert!((lat - 25.07725).abs() < 1e-6 && (lon - 55.30927).abs() < 1e-6);
        assert_eq!(name, "Dubai");
        assert_eq!(parse_place(br#"{"generationtime_ms":0.2}"#), None);
    }

    #[test]
    fn parse_now_reads_temp_code_daylight_high_low() {
        assert_eq!(parse_now(NOW.as_bytes()), Some(Weather { temp: 21.4, code: 0, is_day: false, high: 26.1, low: 19.8 }));
    }

    #[test]
    fn parse_rejects_garbage() {
        assert_eq!(parse_now(b"<html>"), None);
        assert_eq!(parse_place(b"<html>"), None);
    }

    #[test]
    fn describe_codes() {
        assert_eq!(describe(61, true).0, "Rain");
        assert_eq!(describe(95, true).0, "Thunderstorm");
        assert_eq!(describe(3, true).0, "Cloudy");
    }

    #[test]
    fn forecast_daylight_selects_the_sky_icon() {
        let night = parse_now(NOW.as_bytes()).unwrap();
        let day = parse_now(NOW.replace(r#""is_day":0"#, r#""is_day":1"#).as_bytes()).unwrap();
        assert_eq!(describe(night.code, night.is_day), ("Clear", "\u{1F319}"));
        assert_eq!(describe(day.code, day.is_day), ("Clear", "\u{2600}\u{FE0F}"));
        assert_eq!(describe(1, false), ("Mostly clear", "\u{1F319}"));
        assert_eq!(describe(2, false), ("Partly cloudy", "\u{2601}\u{FE0F}"));
    }

    #[test]
    fn city_goes_into_the_address_safely() {
        assert_eq!(place_url("New York"), "https://geocoding-api.open-meteo.com/v1/search?name=New%20York&count=1");
        assert_eq!(place_url("Zürich&x"), "https://geocoding-api.open-meteo.com/v1/search?name=Z%C3%BCrich%26x&count=1");
    }
}
