//! BatteryHub: the batteries of your wireless devices (keyboard, mouse, headset), as the
//! BatteryHub app last read them. It keeps a history file; this reads the newest line for each
//! device every 30 s, and its names for them from the registry.

use super::paint::{Face, measure, paint};
use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use windows::UI::Composition::CompositionDrawingSurface;
use windows::core::*;

/// Devices not heard from in this long are left out (switched off or put away).
const FRESH_SECS: u64 = 3 * 3600;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Keyboard,
    Mouse,
    Headset,
}

/// One device's last reading.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub percent: u32,
    pub charging: bool,
    pub kind: Kind,
    /// Hidden in BatteryHub (shown here only if you ask).
    pub hidden: bool,
}

/// BatteryHub writes device ids as UTF-32, each character as 8 hex digits.
pub fn decode_id(hex: &str) -> Option<String> {
    if hex.is_empty() || hex.len() % 8 != 0 {
        return None;
    }
    let mut s = String::new();
    for i in (0..hex.len()).step_by(8) {
        let v = u32::from_str_radix(hex.get(i..i + 8)?, 16).ok()?;
        s.push(char::from_u32(v)?);
    }
    Some(s)
}

/// A guess at what a device is, from its name or id: keyboard, headset, else a mouse.
pub fn kind(name: &str) -> Kind {
    let n = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| n.contains(w));
    if has(&["headset", "headphone", "arctis", "cloud", "buds", "earbud", "nova", "audio"]) {
        Kind::Headset
    } else if has(&["keyboard", "ajazz", "keychron", "semico", "kbd", "akko", "epomaker", "nuphy"]) {
        Kind::Keyboard
    } else {
        Kind::Mouse
    }
}

/// "redragon_evision:226F" → "Redragon Evision".
fn tidy(id: &str) -> String {
    let base = id.split(':').next().unwrap_or(id);
    base.split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The newest reading of each device in the history file (time, id, %, charging), oldest
/// device first; devices not heard from in 3 hours are left out.
pub fn latest(tsv: &str, now: u64) -> Vec<Device> {
    let mut out: Vec<(u64, Device)> = Vec::new();
    for line in tsv.lines() {
        let f: Vec<&str> = line.trim().split('\t').collect();
        if f.len() < 4 {
            continue;
        }
        let (Ok(t), Some(id), Ok(p)) = (f[0].parse::<u64>(), decode_id(f[1]), f[2].parse::<u32>()) else { continue };
        let d = Device { name: tidy(&id), kind: kind(&id), id, percent: p.min(100), charging: f[3].trim() == "1", hidden: false };
        match out.iter_mut().find(|(_, x)| x.id == d.id) {
            Some(slot) if t >= slot.0 => *slot = (t, d),
            Some(_) => {}
            None => out.push((t, d)),
        }
    }
    out.into_iter().filter(|(t, _)| now.saturating_sub(*t) <= FRESH_SECS).map(|(_, d)| d).collect()
}

/// BatteryHub's own settings: its names for devices (id, name pairs) and the ones it hides.
fn names_and_hidden() -> (Vec<(String, String)>, Vec<String>) {
    use windows::Win32::System::Registry::*;
    let read = |value: PCWSTR| -> Vec<String> {
        unsafe {
            let mut size = 0u32;
            if RegGetValueW(HKEY_CURRENT_USER, w!("Software\\WirelessBattery"), value, RRF_RT_REG_MULTI_SZ, None, None, Some(&mut size)).is_err() || size < 2 {
                return Vec::new();
            }
            let mut buf = vec![0u16; size as usize / 2 + 1];
            if RegGetValueW(HKEY_CURRENT_USER, w!("Software\\WirelessBattery"), value, RRF_RT_REG_MULTI_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)).is_err() {
                return Vec::new();
            }
            buf.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
        }
    };
    let aliases = read(w!("DeviceAliases"));
    let pairs = aliases.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0].clone(), c[1].clone())).collect();
    (pairs, read(w!("HiddenDevices")))
}

fn read_devices() -> Option<Vec<Device>> {
    let dir = std::env::var("LOCALAPPDATA").ok()?;
    let tsv = std::fs::read_to_string(format!("{dir}\\WirelessBattery\\battery_history.tsv")).ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let (names, hidden) = names_and_hidden();
    let mut devices = latest(&tsv, now);
    for d in &mut devices {
        d.hidden = hidden.iter().any(|h| h.eq_ignore_ascii_case(&d.id));
        if let Some((_, n)) = names.iter().find(|(id, _)| id.eq_ignore_ascii_case(&d.id)) {
            d.name = n.clone();
            let k = kind(n);
            if k != Kind::Mouse {
                d.kind = k;
            }
        }
    }
    Some(devices)
}

/// The devices to show: all of them, or (`with_hidden` off) not the ones hidden in BatteryHub.
pub fn on_show(devices: &[Device], with_hidden: bool) -> Vec<Device> {
    devices.iter().filter(|d| with_hidden || !d.hidden).cloned().collect()
}

static DEVICES: Mutex<Option<Vec<Device>>> = Mutex::new(None);
static WANTED: AtomicUsize = AtomicUsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);

fn start() {
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| loop {
        if WANTED.load(Ordering::Relaxed) == 0 {
            STARTED.store(false, Ordering::Relaxed);
            return;
        }
        if super::dock_shown() {
            let now = read_devices().unwrap_or_default();
            let changed = DEVICES.lock().map(|mut d| {
                if d.as_ref() == Some(&now) {
                    return false;
                }
                *d = Some(now);
                true
            });
            if changed.unwrap_or(false) {
                crate::media::poke();
            }
        }
        std::thread::sleep(Duration::from_secs(30));
    });
}

pub struct BatteryWidget {
    devices: Option<Vec<Device>>,
    shown: usize,
    /// Too narrow for them all: the first on show (the mouse wheel moves them on), and whether
    /// there are others to move on to.
    first: usize,
    scrolls: bool,
    /// Its devices gliding to their places as it's made wider or narrower, and the first it last drew.
    flow: super::flow::Flow,
    drawn_first: usize,
}

impl Default for BatteryWidget {
    fn default() -> Self {
        WANTED.fetch_add(1, Ordering::Relaxed);
        BatteryWidget { devices: None, shown: 0, first: 0, scrolls: false, flow: Default::default(), drawn_first: 0 }
    }
}

impl Drop for BatteryWidget {
    fn drop(&mut self) {
        WANTED.fetch_sub(1, Ordering::Relaxed);
    }
}

fn glyph(k: Kind) -> &'static str {
    match k {
        Kind::Keyboard => "\u{E92E}",
        Kind::Mouse => "\u{E962}",
        Kind::Headset => "\u{E95B}",
    }
}

impl Widget for BatteryWidget {
    fn id(&self) -> WidgetId {
        WidgetId::Battery
    }

    fn update(&mut self, cfg: &Config) -> bool {
        start();
        if let Some(d) = DEVICES.lock().ok().and_then(|d| d.clone()) {
            self.devices = Some(on_show(&d, cfg.battery_hub_hidden));
        }
        true
    }

    fn key(&self, _ctx: &Ctx) -> String {
        match &self.devices {
            None => "loading".into(),
            Some(d) => format!("{}#{}", self.first, d.iter().map(|x| format!("{}={}{}", x.id, x.percent, x.charging)).collect::<Vec<_>>().join(",")),
        }
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let s = ctx.s;
        let (pad, gap, size, icon) = (14.0 * s, 14.0 * s, 13.0 * s, 20.0 * s);
        let devices = self.devices.clone().unwrap_or_default();
        let message = match &self.devices {
            None => Some("Loading\u{2026}"),
            Some(d) if d.is_empty() => Some("No devices"),
            _ => None,
        };
        // Each device: its icon, (a bolt), its %.
        let bolt = 12.0 * s;
        let widths: Vec<f32> = devices
            .iter()
            .map(|d| icon + 4.0 * s + if d.charging { bolt } else { 0.0 } + measure(ctx, &format!("{}%", d.percent), Face::Bold, size).ceil())
            .collect();
        let msg_w = message.map_or(0.0, |m| measure(ctx, m, Face::Text, size).ceil());
        let natural = if message.is_some() { 2.0 * pad + msg_w } else { 2.0 * pad + widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32 };
        let min = if message.is_some() { natural.ceil() } else { (2.0 * pad + widths.iter().cloned().fold(0.0, f32::max)).ceil() };
        let max = (520.0 * s).max(min);
        let w = ctx.width.unwrap_or(natural).clamp(min, max).round();
        // As many devices as fit (from wherever the mouse wheel moved them on to).
        let all = super::pages::shown(&widths, 0, w - 2.0 * pad, gap).len() == widths.len();
        if all {
            self.first = 0;
        }
        let on_show = super::pages::shown(&widths, self.first, w - 2.0 * pad, gap);
        let shown = on_show.len();
        let used = 2.0 * pad + on_show.iter().map(|&k| widths[k]).sum::<f32>() + gap * shown.saturating_sub(1) as f32;
        self.shown = shown;
        self.scrolls = !all;
        // Made wider or narrower, each device glides to its place (scrolled on, they slide in whole).
        if self.first != self.drawn_first {
            self.flow.jump();
            self.drawn_first = self.first;
        }
        let mut target = Vec::new();
        let mut tx = ((w - used) / 2.0 + pad).round();
        if message.is_none() {
            for &k in &on_show {
                target.push((k as u32, tx - w / 2.0, 0.0));
                tx += widths[k] + gap;
            }
        }
        let parts = self.flow.at(&target, std::time::Instant::now(), ctx.animate(), s);
        let (hover, pressed) = (ctx.hover == Some(0), ctx.pressed == Some(0));
        paint(ctx, surface, w, |p| {
            if hover {
                p.hover(0.0, w, pressed)?;
            }
            let mid = (p.h / 2.0).round();
            if let Some(m) = message {
                let x = ((w - msg_w) / 2.0).round();
                p.text(m, x, mid, x + msg_w + 2.0, Face::Text, size, p.ink(), 0.6)?;
                return Ok(());
            }
            for part in &parts {
                let Some(d) = devices.get(part.id as usize) else { continue };
                let (mut x, a) = (part.x + w / 2.0, part.a);
                let low = d.percent <= 20 && !d.charging;
                let colour = if low { (1.0, 0.33, 0.30) } else { p.ink() };
                p.text(glyph(d.kind), x, mid, x + icon + 2.0, Face::Icon, 16.0 * s, p.ink(), 0.9 * a)?;
                x += icon + 4.0 * s;
                if d.charging {
                    p.text("\u{E945}", x, mid, x + bolt + 2.0, Face::Icon, 11.0 * s, (0.35, 0.85, 0.45), a)?;
                    x += bolt;
                }
                let t = format!("{}%", d.percent);
                let tw = measure(ctx, &t, Face::Bold, size).ceil();
                p.text(&t, x, mid, x + tw + 2.0, Face::Bold, size, colour, 0.96 * a)?;
            }
            Ok(())
        })?;
        Ok(Drawn { w, zones: vec![[0.0, w]], min, max, form: shown as u8, page: if all { 0 } else { self.first as u32 } })
    }

    fn moving(&self) -> bool {
        self.flow.moving(std::time::Instant::now())
    }

    fn scroll(&mut self, steps: i32) -> bool {
        let n = self.devices.as_ref().map_or(0, Vec::len);
        if !self.scrolls || n < 2 {
            return false;
        }
        self.first = super::pages::scrolled(self.first, n, steps);
        true
    }

    fn click(&mut self, _zone: usize) {
        if let Ok(dir) = std::env::var("LOCALAPPDATA") {
            let exe = format!("{dir}\\Programs\\BatteryHub\\BatteryHub.exe");
            if std::path::Path::new(&exe).exists() {
                crate::status::open(&exe);
            }
        }
    }

    fn tip(&self, _zone: usize) -> String {
        match &self.devices {
            None => "BatteryHub".into(),
            Some(d) if d.is_empty() => "No devices: BatteryHub hasn't seen any wireless devices lately".into(),
            Some(d) => d
                .iter()
                .map(|x| format!("{} {}%{}", x.name, x.percent, if x.charging { " (charging)" } else { "" }))
                .collect::<Vec<_>>()
                .join(" \u{B7} "),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEMICO: &str = "00000073000000650000006D00000069000000630000006F0000003A00000031000000410000003200000043";
    const REDRAGON: &str = "0000007200000065000000640000007200000061000000670000006F0000006E0000005F00000065000000760000006900000073000000690000006F0000006E0000003A00000032000000320000003600000046";

    #[test]
    fn decode_id_reads_utf32_hex() {
        assert_eq!(decode_id(SEMICO).as_deref(), Some("semico:1A2C"));
        assert_eq!(decode_id(REDRAGON).as_deref(), Some("redragon_evision:226F"));
        assert_eq!(decode_id("zz"), None);
    }

    #[test]
    fn latest_per_device() {
        let tsv = format!("100\t{SEMICO}\t80\t0\n100\t{REDRAGON}\t50\t0\n9000\t{SEMICO}\t77\t1\n");
        let d = latest(&tsv, 9000 + 60);
        assert_eq!(d.len(), 2);
        assert_eq!(d.iter().find(|x| x.id == "semico:1A2C").map(|x| (x.percent, x.charging)), Some((77, true)));
        // Three hours later the Redragon reading (from time 100) is too old to show.
        let d = latest(&tsv, 100 + 3 * 3600 + 1);
        assert_eq!(d.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), vec!["semico:1A2C"]);
    }

    #[test]
    fn devices_hidden_in_batteryhub_show_only_when_asked() {
        let dev = |id: &str, hidden| Device { id: id.into(), name: id.into(), percent: 50, charging: false, kind: Kind::Mouse, hidden };
        let all = vec![dev("a", false), dev("b", true)];
        assert_eq!(on_show(&all, false), vec![dev("a", false)]);
        assert_eq!(on_show(&all, true), all);
    }

    #[test]
    fn icon_from_name() {
        assert_eq!(kind("AJAZZ 820 Max Plus Keyboard"), Kind::Keyboard);
        assert_eq!(kind("SteelSeries Arctis headset"), Kind::Headset);
        assert_eq!(kind("redragon_evision:226F"), Kind::Mouse);
    }
}
