//! Resources: how busy the PC is (processor, memory, graphics, network), read once a second
//! on a thread of its own while the widget is on the dock and the dock is showing.

use super::paint::{Face, measure, paint};
use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use windows::UI::Composition::CompositionDrawingSurface;
use windows::core::*;

/// How busy the processor was between two readings of (idle, kernel, user) time; kernel
/// time includes idle time. 0 to 100.
pub fn cpu_percent(prev: (u64, u64, u64), now: (u64, u64, u64)) -> f32 {
    let idle = now.0.saturating_sub(prev.0);
    let total = now.1.saturating_sub(prev.1) + now.2.saturating_sub(prev.2);
    if total == 0 {
        return 0.0;
    }
    (total.saturating_sub(idle) as f64 * 100.0 / total as f64).clamp(0.0, 100.0) as f32
}

/// A speed, short: "0 KB/s", "1.5 KB/s", "2.4 MB/s".
pub fn speed(bytes_per_s: f64) -> String {
    let kb = bytes_per_s / 1000.0;
    if kb < 0.05 {
        "0 KB/s".into()
    } else if kb < 1000.0 {
        if kb < 10.0 { format!("{kb:.1} KB/s") } else { format!("{kb:.0} KB/s") }
    } else {
        let mb = kb / 1000.0;
        if mb < 10.0 { format!("{mb:.1} MB/s") } else { format!("{mb:.0} MB/s") }
    }
}

/// The latest reading.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub cpu: f32,
    pub mem: f32,
    pub mem_used_gb: f32,
    pub mem_total_gb: f32,
    /// None: no reading (no graphics counters).
    pub gpu: Option<f32>,
    pub down_bps: f64,
    pub up_bps: f64,
}

static USAGE: Mutex<Option<Usage>> = Mutex::new(None);
/// How many Resources widgets there are (the reader stops when there are none).
static WANTED: AtomicUsize = AtomicUsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);

/// Reads the numbers once a second while wanted and the dock shows; tells the dock when they
/// change.
fn start() {
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        let mut sampler = Sampler::new();
        loop {
            std::thread::sleep(Duration::from_millis(1000));
            if WANTED.load(Ordering::Relaxed) == 0 {
                if let Ok(mut u) = USAGE.lock() {
                    *u = None;
                }
                STARTED.store(false, Ordering::Relaxed);
                return;
            }
            if !super::dock_shown() {
                sampler.pause();
                continue;
            }
            let Some(next) = sampler.read() else { continue };
            let changed = USAGE.lock().map(|mut u| {
                let changed = u.as_ref() != Some(&next);
                *u = Some(next);
                changed
            });
            if changed.unwrap_or(false) {
                crate::media::poke();
            }
        }
    });
}

/// Keeps the previous readings to work out rates.
struct Sampler {
    cpu: Option<(u64, u64, u64)>,
    net: Option<(u64, u64, Instant)>,
    gpu: Option<Gpu>,
}

impl Sampler {
    fn new() -> Sampler {
        Sampler { cpu: None, net: None, gpu: Gpu::open() }
    }

    /// The dock is hidden: the next reading starts afresh.
    fn pause(&mut self) {
        self.cpu = None;
        self.net = None;
    }

    fn read(&mut self) -> Option<Usage> {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        use windows::Win32::System::Threading::GetSystemTimes;
        let ticks = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)) }.ok()?;
        let now_cpu = (ticks(i), ticks(k), ticks(u));
        let cpu = self.cpu.map(|p| cpu_percent(p, now_cpu));
        self.cpu = Some(now_cpu);
        let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
        let gb = |b: u64| (b as f64 / 1_073_741_824.0) as f32;
        let total = gb(m.ullTotalPhys);
        let used = gb(m.ullTotalPhys.saturating_sub(m.ullAvailPhys));
        let (down, up) = match (network_bytes(), self.net) {
            (Some((rx, tx)), Some((prx, ptx, t))) => {
                let dt = t.elapsed().as_secs_f64().max(0.1);
                self.net = Some((rx, tx, Instant::now()));
                (rx.saturating_sub(prx) as f64 / dt, tx.saturating_sub(ptx) as f64 / dt)
            }
            (Some((rx, tx)), None) => {
                self.net = Some((rx, tx, Instant::now()));
                (0.0, 0.0)
            }
            _ => (0.0, 0.0),
        };
        let gpu = self.gpu.as_mut().and_then(|g| g.read());
        Some(Usage { cpu: cpu?, mem: m.dwMemoryLoad as f32, mem_used_gb: used, mem_total_gb: total, gpu, down_bps: down, up_bps: up })
    }
}

/// Bytes received and sent so far by the PC's real network adapters.
fn network_bytes() -> Option<(u64, u64)> {
    use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table).is_err() || table.is_null() {
            return None;
        }
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        let (mut rx, mut tx) = (0u64, 0u64);
        for r in rows {
            // Real adapters only (each also shows up through filter layers), not loopback.
            if r.InterfaceAndOperStatusFlags._bitfield & 1 == 0 || r.Type == 24 {
                continue;
            }
            rx += r.InOctets;
            tx += r.OutOctets;
        }
        FreeMibTable(table as *const _);
        Some((rx, tx))
    }
}

/// The graphics card's 3D engines' use, from Windows' performance counters.
struct Gpu {
    query: isize,
    counter: isize,
}

impl Gpu {
    fn open() -> Option<Gpu> {
        use windows::Win32::System::Performance::*;
        unsafe {
            let mut query = 0isize;
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                return None;
            }
            let mut counter = 0isize;
            if PdhAddEnglishCounterW(query, w!("\\GPU Engine(*engtype_3D)\\Utilization Percentage"), 0, &mut counter) != 0 {
                let _ = PdhCloseQuery(query);
                return None;
            }
            let _ = PdhCollectQueryData(query);
            Some(Gpu { query, counter })
        }
    }

    fn read(&mut self) -> Option<f32> {
        use windows::Win32::System::Performance::*;
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return None;
            }
            let (mut size, mut count) = (0u32, 0u32);
            let _ = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if size == 0 {
                return Some(0.0);
            }
            // u64s, so the items inside are aligned.
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return None;
            }
            let total: f64 = std::slice::from_raw_parts(items, count as usize).iter().filter(|i| i.FmtValue.CStatus == 0).map(|i| i.FmtValue.Anonymous.doubleValue).sum();
            Some(total.clamp(0.0, 100.0) as f32)
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Performance::PdhCloseQuery(self.query);
        }
    }
}

/// One thing shown: its icon, its number, and how full its bar is (None: no bar).
struct Item {
    icon: char,
    value: String,
    frac: Option<f32>,
    /// The widest its number gets (so the widget doesn't jump about as numbers change).
    widest: &'static str,
}

/// Which readings are switched on in Settings.
#[derive(Clone, Copy, Default)]
pub struct Shown {
    pub cpu: bool,
    pub memory: bool,
    pub gpu: bool,
    pub network: bool,
}

/// The hover label: the readings that are switched on (the processor if none are).
pub fn tip_text(u: &Usage, show: Shown) -> String {
    let mut parts = Vec::new();
    if show.memory {
        parts.push(format!("Memory {:.0}% ({:.1} of {:.0} GB)", u.mem, u.mem_used_gb, u.mem_total_gb));
    }
    if show.gpu {
        if let Some(g) = u.gpu {
            parts.push(format!("GPU {g:.0}%"));
        }
    }
    if show.network {
        parts.push(format!("\u{2193} {}  \u{2191} {}", speed(u.down_bps), speed(u.up_bps)));
    }
    if show.cpu || parts.is_empty() {
        parts.insert(0, format!("CPU {:.0}%", u.cpu));
    }
    parts.join(" \u{B7} ")
}

pub struct ResourcesWidget {
    usage: Option<Usage>,
    items: Vec<Item>,
    shown: Shown,
    /// Too narrow for them all: the first on show (the mouse wheel moves them on), and whether
    /// there are others to move on to.
    first: usize,
    scrolls: bool,
    /// Its readings gliding to their places as it's made wider or narrower, and the first it last drew.
    flow: super::flow::Flow,
    drawn_first: usize,
}

impl Default for ResourcesWidget {
    fn default() -> Self {
        WANTED.fetch_add(1, Ordering::Relaxed);
        ResourcesWidget { usage: None, items: Vec::new(), shown: Shown::default(), first: 0, scrolls: false, flow: Default::default(), drawn_first: 0 }
    }
}

impl Drop for ResourcesWidget {
    fn drop(&mut self) {
        WANTED.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Widget for ResourcesWidget {
    fn id(&self) -> WidgetId {
        WidgetId::Resources
    }

    fn update(&mut self, cfg: &Config) -> bool {
        self.shown = Shown { cpu: cfg.resources_cpu, memory: cfg.resources_memory, gpu: cfg.resources_gpu, network: cfg.resources_network };
        start();
        self.usage = USAGE.lock().ok().and_then(|u| u.clone());
        let u = self.usage.clone().unwrap_or_default();
        let ready = self.usage.is_some();
        let pct = |v: f32| if ready { format!("{v:.0}%") } else { "\u{2013}".into() };
        let cpu = Item { icon: '\u{E950}', value: pct(u.cpu), frac: Some(u.cpu / 100.0), widest: "100%" };
        let mut items = Vec::new();
        if cfg.resources_memory {
            items.push(Item { icon: '\u{E964}', value: pct(u.mem), frac: Some(u.mem / 100.0), widest: "100%" });
        }
        if cfg.resources_gpu && (u.gpu.is_some() || !ready) {
            let g = u.gpu.unwrap_or(0.0);
            items.push(Item { icon: '\u{E7F4}', value: pct(g), frac: Some(g / 100.0), widest: "100%" });
        }
        if cfg.resources_network {
            items.push(Item { icon: '\u{E896}', value: speed(u.down_bps), frac: None, widest: "999 KB/s" });
            items.push(Item { icon: '\u{E898}', value: speed(u.up_bps), frac: None, widest: "999 KB/s" });
        }
        // The processor first; and if everything is switched off, at least the processor.
        if cfg.resources_cpu || items.is_empty() {
            items.insert(0, cpu);
        }
        self.items = items;
        true
    }

    fn key(&self, _ctx: &Ctx) -> String {
        format!("{}#{}", self.first, self.items.iter().map(|i| format!("{}{}{:.2}", i.icon, i.value, i.frac.unwrap_or(-1.0))).collect::<Vec<_>>().join("|"))
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let s = ctx.s;
        let (pad, gap, icon_w, size) = (14.0 * s, 16.0 * s, 18.0 * s, 13.0 * s);
        let item_w: Vec<f32> = self.items.iter().map(|i| icon_w + 6.0 * s + measure(ctx, i.widest, Face::Bold, size).ceil()).collect();
        let full = 2.0 * pad + item_w.iter().sum::<f32>() + gap * (item_w.len().saturating_sub(1)) as f32;
        let min = (2.0 * pad + item_w[0]).ceil();
        let max = (520.0 * s).max(min);
        let w = ctx.width.unwrap_or(full).clamp(min, max).round();
        // As many as fit, in order (from wherever the mouse wheel moved them on to).
        let n = item_w.len();
        let all = super::pages::shown(&item_w, 0, w - 2.0 * pad, gap).len() == n;
        if all {
            self.first = 0;
        }
        let on_show = super::pages::shown(&item_w, self.first, w - 2.0 * pad, gap);
        let shown = on_show.len();
        let used = 2.0 * pad + on_show.iter().map(|&k| item_w[k]).sum::<f32>() + gap * shown.saturating_sub(1) as f32;
        self.scrolls = !all;
        // What's shown sits in the middle of the glass; made wider or narrower, each glides to its
        // place (scrolled on to others, they slide in whole instead).
        let x0 = ((w - used) / 2.0 + pad).round();
        if self.first != self.drawn_first {
            self.flow.jump();
            self.drawn_first = self.first;
        }
        let mut target = Vec::new();
        let mut tx = x0;
        for &k in &on_show {
            target.push((k as u32, tx - w / 2.0, 0.0));
            tx += item_w[k] + gap;
        }
        let parts = self.flow.at(&target, std::time::Instant::now(), ctx.animate(), s);
        let items = &self.items;
        let (hover, pressed) = (ctx.hover == Some(0), ctx.pressed == Some(0));
        paint(ctx, surface, w, |p| {
            if hover {
                p.hover(0.0, w, pressed)?;
            }
            let mid = (p.h / 2.0).round();
            for part in &parts {
                let k = part.id as usize;
                let (Some(it), Some(&iw)) = (items.get(k), item_w.get(k)) else { continue };
                let (x, a) = (part.x + w / 2.0, part.a);
                let tmid = if it.frac.is_some() { mid - 3.0 * s } else { mid };
                p.text(&it.icon.to_string(), x, tmid, x + icon_w, Face::Icon, 15.0 * s, p.ink(), 0.85 * a)?;
                let tx = x + icon_w + 6.0 * s;
                let tw = iw - icon_w - 6.0 * s;
                let face = if it.frac.is_some() { Face::Bold } else { Face::Text };
                p.text(&it.value, tx, tmid, tx + tw + 2.0 * s, face, size, p.ink(), 0.96 * a)?;
                if let Some(f) = it.frac {
                    // Busy: the bar turns amber, then red.
                    let colour = if f > 0.9 { (1.0, 0.35, 0.3) } else if f > 0.75 { (1.0, 0.7, 0.2) } else { p.ink() };
                    p.bar_faded(x, mid + 9.0 * s, iw, f, colour, a)?;
                }
            }
            Ok(())
        })?;
        Ok(Drawn { w, zones: vec![[0.0, w]], min, max, form: shown as u8, page: if all { 0 } else { self.first as u32 } })
    }

    fn moving(&self) -> bool {
        self.flow.moving(std::time::Instant::now())
    }

    fn scroll(&mut self, steps: i32) -> bool {
        if !self.scrolls {
            return false;
        }
        self.first = super::pages::scrolled(self.first, self.items.len(), steps);
        true
    }

    fn click(&mut self, _zone: usize) {
        crate::apps::launch(&crate::apps::system_program("taskmgr.exe"), "");
    }

    fn tip(&self, _zone: usize) -> String {
        let Some(u) = &self.usage else { return "Resources".into() };
        tip_text(u, self.shown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tip_lists_only_what_is_switched_on() {
        let u = Usage { cpu: 12.0, mem: 40.0, mem_used_gb: 12.8, mem_total_gb: 32.0, gpu: Some(5.0), down_bps: 0.0, up_bps: 0.0 };
        let t = tip_text(&u, Shown { cpu: true, memory: true, gpu: false, network: false });
        assert!(t.contains("CPU 12%") && t.contains("Memory 40%"), "{t}");
        assert!(!t.contains("GPU") && !t.contains('\u{2193}'), "{t}");
        let t = tip_text(&u, Shown { cpu: false, memory: false, gpu: true, network: true });
        assert!(!t.contains("CPU") && t.contains("GPU 5%") && t.contains('\u{2193}'), "{t}");
    }

    #[test]
    fn cpu_percent_half_busy() {
        assert_eq!(cpu_percent((0, 0, 0), (50, 100, 0)), 50.0);
    }

    #[test]
    fn cpu_percent_no_time_is_zero() {
        assert_eq!(cpu_percent((10, 20, 30), (10, 20, 30)), 0.0);
    }

    #[test]
    fn speeds_read_short() {
        assert_eq!(speed(0.0), "0 KB/s");
        assert_eq!(speed(1_500.0), "1.5 KB/s");
        assert_eq!(speed(2_400_000.0), "2.4 MB/s");
    }
}
