//! Steam downloads: while Steam downloads or updates a game, the game's icon, name, progress
//! and a bar. The widget isn't on the dock the rest of the time.
//!
//! Steam only writes a game's status file (`appmanifest_*.acf`) at the start and end of an
//! update, so the live picture comes from Steam's own log (`logs\content_log.txt`): when an
//! update starts and how big it is, which stage it's at, and when it ends. How far it has got
//! comes from the bytes already written to the game's `steamapps\downloading\<id>` folder.

use super::paint::{Face, measure, paint};
use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::UI::Composition::CompositionDrawingSurface;
use windows::core::*;

/// The stage an update is at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Preparing,
    Downloading,
    Verifying,
    Installing,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Phase::Preparing => "Preparing\u{2026}",
            Phase::Downloading => "Downloading",
            Phase::Verifying => "Verifying\u{2026}",
            Phase::Installing => "Installing\u{2026}",
        }
    }
}

/// One update Steam's log says is running.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Active {
    pub phase: Phase,
    /// Bytes to download, and bytes to write into place (0: not said yet).
    pub total: u64,
    pub stage: u64,
}

/// What Steam's log says is updating now, by app id.
#[derive(Default)]
pub struct Updates {
    pub active: HashMap<u32, Active>,
}

impl Updates {
    /// Takes in one line of Steam's content log.
    pub fn feed(&mut self, line: &str) {
        let Some(rest) = line.split_once("] AppID ").map(|(_, r)| r) else { return };
        let Some((id, what)) = rest.split_once(' ') else { return };
        let Ok(id) = id.parse::<u32>() else { return };
        if let Some(sizes) = what.strip_prefix("update started : ") {
            // "download 0/204502592, store 0/0, …, stage 0/263174264"
            let total_of = |name: &str| {
                sizes
                    .split(',')
                    .map(str::trim)
                    .find_map(|p| p.strip_prefix(name))
                    .and_then(|p| p.trim().split('/').nth(1))
                    .and_then(|n| n.trim().parse::<u64>().ok())
                    .unwrap_or(0)
            };
            let a = self.active.entry(id).or_insert(Active { phase: Phase::Downloading, total: 0, stage: 0 });
            a.total = total_of("download");
            a.stage = total_of("stage");
            a.phase = Phase::Downloading;
        } else if let Some(state) = what.strip_prefix("App update changed : ") {
            let state = state.trim();
            if state == "None" {
                self.active.remove(&id);
                return;
            }
            let phase = if state.contains("Downloading") {
                Some(Phase::Downloading)
            } else if state.contains("Committing") || state.contains("Staging") {
                Some(Phase::Installing)
            } else if state.contains("Verifying") || state.contains("Validating") {
                Some(Phase::Verifying)
            } else if state.contains("Preallocating") || state.contains("Reconfiguring") {
                Some(Phase::Preparing)
            } else {
                None
            };
            if let Some(phase) = phase {
                self.active.entry(id).or_insert(Active { phase, total: 0, stage: 0 }).phase = phase;
            }
        } else if let Some(state) = what.strip_prefix("state changed : ") {
            if state.contains("Update Paused") {
                self.active.remove(&id);
            }
        } else if what.starts_with("finished update") {
            self.active.remove(&id);
        }
    }
}

/// The value of a top-level `"key"  "value"` line in a Steam text file.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let want = format!("\"{key}\"");
    text.lines().find_map(|l| {
        let l = l.trim();
        let rest = l.strip_prefix(&want)?.trim();
        rest.strip_prefix('"')?.strip_suffix('"')
    })
}

/// The library folders listed in `libraryfolders.vdf`.
pub fn library_paths(vdf: &str) -> Vec<String> {
    vdf.lines()
        .filter_map(|l| {
            let l = l.trim();
            let rest = l.strip_prefix("\"path\"")?.trim();
            Some(rest.strip_prefix('"')?.strip_suffix('"')?.replace("\\\\", "\\"))
        })
        .collect()
}

fn steam_dir() -> Option<String> {
    use windows::Win32::System::Registry::*;
    unsafe {
        let mut buf = [0u16; 520];
        let mut size = (buf.len() * 2) as u32;
        RegGetValueW(HKEY_CURRENT_USER, w!("Software\\Valve\\Steam"), w!("SteamPath"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)).ok().ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        Some(String::from_utf16_lossy(&buf[..n]).replace('/', "\\"))
    }
}

fn steam_running() -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case("steam.exe") {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
        found
    }
}

/// Bytes actually on disk under a folder (Steam pre-sizes files as sparse files, so their
/// length says nothing; what's been written does).
fn bytes_on_disk(dir: &std::path::Path) -> u64 {
    use windows::Win32::Storage::FileSystem::GetCompressedFileSizeW;
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            total += bytes_on_disk(&p);
        } else {
            let wide = HSTRING::from(p.as_os_str());
            let mut high = 0u32;
            let low = unsafe { GetCompressedFileSizeW(&wide, Some(&mut high)) };
            if low != u32::MAX {
                total += ((high as u64) << 32) | low as u64;
            }
        }
    }
    total
}

/// A picture file (the game's icon), as premultiplied BGRA pixels.
fn load_picture(path: &std::path::Path) -> Option<(Vec<u8>, u32, u32)> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    unsafe {
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        conv.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 1024 || h > 1024 {
            return None;
        }
        let mut px = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px).ok()?;
        Some((px, w, h))
    }
}

/// The small icon Steam keeps for a game: `appcache\librarycache\<id>\<hash>.jpg` (or the
/// older `<id>_icon.jpg`).
fn game_icon(steam: &str, id: u32) -> Option<(Vec<u8>, u32, u32)> {
    let cache = std::path::Path::new(steam).join("appcache").join("librarycache");
    let old = cache.join(format!("{id}_icon.jpg"));
    if old.exists() {
        return load_picture(&old);
    }
    let dir = std::fs::read_dir(cache.join(id.to_string())).ok()?;
    let icon = dir.flatten().map(|e| e.path()).find(|p| {
        p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg"))
            && p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.len() == 40 && s.chars().all(|c| c.is_ascii_hexdigit()))
    })?;
    load_picture(&icon)
}

type Picture = Arc<(Vec<u8>, u32, u32)>;

/// One game updating, ready to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub id: u32,
    pub name: String,
    pub phase: Phase,
    /// How far (0-1); only meaningful while downloading.
    pub frac: f32,
    pub done: u64,
    pub total: u64,
    pub icon: Option<Picture>,
}

/// What the watch keeps between looks.
struct Watch {
    steam: String,
    log_at: u64,
    partial: String,
    updates: Updates,
    /// Per game: its name, its library folder and its icon (looked up once).
    games: HashMap<u32, (String, String, Option<Picture>)>,
    steam_icon: Option<Picture>,
    /// Per game: bytes on disk so far, and when they were counted (counting walks every
    /// file of the download, so not more than every few seconds).
    disk: HashMap<u32, (std::time::Instant, u64)>,
}

impl Watch {
    fn new(steam: String) -> Self {
        let steam_icon = crate::apps::load_icon(&format!("{steam}\\steam.exe"), 64).map(Arc::new);
        Watch { steam, log_at: u64::MAX, partial: String::new(), updates: Updates::default(), games: HashMap::new(), steam_icon, disk: HashMap::new() }
    }

    /// Reads what Steam has added to its log since the last look.
    fn read_log(&mut self) {
        use std::io::{Read, Seek, SeekFrom};
        let path = format!("{}\\logs\\content_log.txt", self.steam);
        let Ok(mut f) = std::fs::File::open(&path) else { return };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if self.log_at == u64::MAX || len < self.log_at {
            // First look (or the log started over): the last 256 KB, to catch an update that
            // is already running.
            self.log_at = len.saturating_sub(256 * 1024);
            self.partial.clear();
            self.updates = Updates::default();
        }
        if len == self.log_at || f.seek(SeekFrom::Start(self.log_at)).is_err() {
            return;
        }
        let mut buf = Vec::new();
        let _ = f.take(8 << 20).read_to_end(&mut buf);
        self.log_at += buf.len() as u64;
        let text = std::mem::take(&mut self.partial) + &String::from_utf8_lossy(&buf);
        let mut lines: Vec<&str> = text.split('\n').collect();
        // The last piece has no line end yet: keep it for next time.
        let last = lines.pop().unwrap_or("");
        for line in lines {
            self.updates.feed(line);
        }
        self.partial = last.to_string();
    }

    fn game(&mut self, id: u32) -> (String, String, Option<Picture>) {
        if let Some(g) = self.games.get(&id) {
            return g.clone();
        }
        let libs = std::fs::read_to_string(format!("{}\\steamapps\\libraryfolders.vdf", self.steam)).map(|v| library_paths(&v)).unwrap_or_default();
        let mut found = (format!("App {id}"), self.steam.clone());
        for lib in libs {
            if let Ok(acf) = std::fs::read_to_string(format!("{lib}\\steamapps\\appmanifest_{id}.acf")) {
                found = (field(&acf, "name").unwrap_or("Steam").replace("\\\\", "\\"), lib);
                break;
            }
        }
        let icon = game_icon(&self.steam, id).map(Arc::new).or_else(|| self.steam_icon.clone());
        let g = (found.0, found.1, icon);
        self.games.insert(id, g.clone());
        g
    }

    fn downloads(&mut self) -> Vec<Download> {
        self.read_log();
        let active: Vec<(u32, Active)> = self.updates.active.iter().map(|(k, v)| (*k, *v)).collect();
        let mut out = Vec::new();
        for (id, a) in active {
            let (name, lib, icon) = self.game(id);
            let total = if a.stage > 0 { a.stage } else { a.total };
            let done = match a.phase {
                Phase::Downloading | Phase::Preparing => {
                    let fresh = self.disk.get(&id).filter(|(at, _)| at.elapsed() < std::time::Duration::from_secs(3)).map(|(_, b)| *b);
                    let bytes = fresh.unwrap_or_else(|| {
                        let b = bytes_on_disk(&std::path::Path::new(&lib).join("steamapps").join("downloading").join(id.to_string()));
                        self.disk.insert(id, (std::time::Instant::now(), b));
                        b
                    });
                    bytes.min(total)
                }
                _ => total,
            };
            let frac = if total == 0 { 0.0 } else { (done as f64 / total as f64).clamp(0.0, 0.99) as f32 };
            out.push(Download { id, name, phase: a.phase, frac, done, total, icon });
        }
        self.disk.retain(|id, _| self.updates.active.contains_key(id));
        out.sort_by(|a, b| b.frac.total_cmp(&a.frac).then(a.id.cmp(&b.id)));
        out
    }
}

static DOWNLOADS: Mutex<Vec<Download>> = Mutex::new(Vec::new());
static STARTED: AtomicBool = AtomicBool::new(false);
/// Watching for downloads: on while the Steam switch is (the widget itself only exists
/// while something downloads, so it can't be what keeps the watch going).
static WATCH: AtomicBool = AtomicBool::new(false);

/// Called whenever the dock reads its settings.
pub fn keep_watching(on: bool) {
    WATCH.store(on, Ordering::Relaxed);
    if on {
        start();
    }
}

fn publish(now: Vec<Download>) {
    let changed = DOWNLOADS.lock().map(|mut d| {
        if *d == now {
            return false;
        }
        *d = now;
        true
    });
    if changed.unwrap_or(false) {
        crate::media::poke();
    }
}

fn start() {
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let mut watch: Option<Watch> = None;
        loop {
            if !WATCH.load(Ordering::Relaxed) {
                STARTED.store(false, Ordering::Relaxed);
                publish(Vec::new());
                // Switched back on just now (and nothing else took over): carry on.
                if !WATCH.load(Ordering::Relaxed) || STARTED.swap(true, Ordering::Relaxed) {
                    return;
                }
            }
            if !super::dock_shown() {
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
            if steam_running() {
                if watch.is_none() {
                    watch = steam_dir().map(Watch::new);
                }
                let now = watch.as_mut().map(|w| w.downloads()).unwrap_or_default();
                let busy = !now.is_empty();
                publish(now);
                std::thread::sleep(Duration::from_secs(if busy { 1 } else { 3 }));
            } else {
                watch = None;
                publish(Vec::new());
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    });
}

#[derive(Default)]
pub struct SteamWidget {
    downloads: Vec<Download>,
}

impl Widget for SteamWidget {
    fn id(&self) -> WidgetId {
        WidgetId::Steam
    }

    fn update(&mut self, _cfg: &Config) -> bool {
        if let Ok(d) = DOWNLOADS.lock() {
            self.downloads = d.clone();
        }
        !self.downloads.is_empty()
    }

    fn key(&self, _ctx: &Ctx) -> String {
        self.downloads.iter().map(|d| format!("{}={:?}{}", d.id, d.phase, (d.frac * 100.0).floor())).collect::<Vec<_>>().join(",")
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let s = ctx.s;
        let (pad, size, icon) = (12.0 * s, 13.0 * s, 26.0 * s);
        let Some(first) = self.downloads.first().cloned() else {
            return Ok(Drawn { w: 0.0, zones: vec![], min: 0.0, max: 0.0 });
        };
        let status = if first.phase == Phase::Downloading { format!("{}%", (first.frac * 100.0).floor() as u32) } else { first.phase.label().to_string() };
        let more = if self.downloads.len() > 1 { format!("+{}", self.downloads.len() - 1) } else { String::new() };
        let status_w = measure(ctx, &status, Face::Bold, size).ceil();
        let more_w = if more.is_empty() { 0.0 } else { measure(ctx, &more, Face::Text, size).ceil() + 6.0 * s };
        let name_w = measure(ctx, &first.name, Face::Text, size).ceil().min(200.0 * s);
        let gap = 10.0 * s;
        let min = (2.0 * pad + icon + gap + status_w + more_w).ceil();
        let natural = 2.0 * pad + icon + gap + name_w.max(90.0 * s) + 8.0 * s + status_w + more_w;
        let max = (520.0 * s).max(min);
        let w = ctx.width.unwrap_or(natural).clamp(min, max).round();
        let (hover, pressed) = (ctx.hover == Some(0), ctx.pressed == Some(0));
        let frac = match first.phase {
            Phase::Downloading => first.frac,
            Phase::Installing | Phase::Verifying => 1.0,
            Phase::Preparing => 0.0,
        };
        paint(ctx, surface, w, |p| {
            if hover {
                p.hover(4.0 * s, w - 4.0 * s, pressed)?;
            }
            let mid = (p.h / 2.0).round();
            // The game's icon (Steam's when the game has none).
            match first.icon.as_deref() {
                Some(pic) => p.image(pic, pad, mid - icon / 2.0, icon, 6.0 * s)?,
                None => p.text("\u{E896}", pad, mid, pad + icon, Face::Icon, 16.0 * s, p.ink(), 0.9).map(|_| ())?,
            }
            let left = pad + icon + gap;
            let right = w - pad;
            let text_room = right - left - status_w - more_w;
            if text_room >= 40.0 * s {
                // Name and progress above, the bar below.
                let top = mid - 6.0 * s;
                p.text(&first.name, left, top, left + text_room - 8.0 * s, Face::Text, size, p.ink(), 0.9)?;
                p.text(&status, right - more_w - status_w, top, right - more_w + 2.0, Face::Bold, size, p.ink(), 0.96)?;
                if !more.is_empty() {
                    p.text(&more, right - more_w + 6.0 * s, top, right + 2.0, Face::Text, size, p.ink(), 0.6)?;
                }
                p.bar(left, mid + 7.0 * s, right - left, frac, (0.40, 0.65, 1.0))?;
            } else {
                p.text(&status, left, mid, left + status_w + 2.0, Face::Bold, size, p.ink(), 0.96)?;
                if !more.is_empty() {
                    p.text(&more, left + status_w + 6.0 * s, mid, right + 2.0, Face::Text, size, p.ink(), 0.6)?;
                }
            }
            Ok(())
        })?;
        Ok(Drawn { w, zones: vec![[0.0, w]], min, max })
    }

    fn click(&mut self, _zone: usize) {
        crate::status::open("steam://open/downloads");
    }

    fn tip(&self, _zone: usize) -> String {
        let mb = |b: u64| b as f64 / 1_048_576.0;
        self.downloads
            .iter()
            .map(|d| match d.phase {
                Phase::Downloading => format!("{} \u{B7} {}% \u{B7} {:.0} of {:.0} MB", d.name, (d.frac * 100.0).floor(), mb(d.done), mb(d.total)),
                p => format!("{} \u{B7} {}", d.name, p.label()),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WILDLANDS: &str = "[2026-12-09 03:18:14] AppID 460930 state changed : Update Required,Fully Installed,Update Queued,Update Running,
[2026-12-09 03:18:14] AppID 460930 App update changed : Running Update,Reconfiguring,
[2026-12-09 03:18:16] AppID 460930 App update changed : Running Update,Preallocating,
[2026-12-09 03:18:16] AppID 460930 update started : download 0/204502592, store 0/0, reuse 0/58556278, delta 0/7004106, stage 0/263174264
[2026-12-09 03:18:16] AppID 460930 App update changed : Running Update,Downloading,Staging,
[2026-12-09 03:18:23] AppID 460930 App update changed : Running Update,Verifying Staged,
[2026-12-09 03:18:28] AppID 460930 App update changed : Running Update,Committing,
[2026-12-09 03:18:28] AppID 460930 App update changed : None
";

    fn feed_until(log: &str, n: usize) -> Updates {
        let mut u = Updates::default();
        for line in log.lines().take(n) {
            u.feed(line);
        }
        u
    }

    #[test]
    fn log_tracks_an_update_from_start_to_end() {
        let u = feed_until(WILDLANDS, 2);
        assert_eq!(u.active.get(&460930).map(|a| a.phase), Some(Phase::Preparing));
        let u = feed_until(WILDLANDS, 5);
        let a = u.active.get(&460930).expect("active");
        assert_eq!((a.phase, a.total, a.stage), (Phase::Downloading, 204502592, 263174264));
        let u = feed_until(WILDLANDS, 6);
        assert_eq!(u.active.get(&460930).map(|a| a.phase), Some(Phase::Verifying));
        let u = feed_until(WILDLANDS, 7);
        assert_eq!(u.active.get(&460930).map(|a| a.phase), Some(Phase::Installing));
        let u = feed_until(WILDLANDS, 8);
        assert!(u.active.is_empty());
    }

    #[test]
    fn paused_update_is_dropped() {
        let mut u = feed_until(WILDLANDS, 5);
        u.feed("[2026-12-09 03:18:20] AppID 460930 state changed : Update Required,Fully Installed,Update Paused,");
        assert!(u.active.is_empty());
    }

    #[test]
    fn other_lines_are_ignored() {
        let mut u = Updates::default();
        u.feed("[2026-12-09 03:18:20] Some other line");
        u.feed("garbage");
        u.feed("[2026-12-09 03:18:20] AppID notanumber App update changed : Running Update,Downloading,");
        assert!(u.active.is_empty());
    }

    #[test]
    fn library_paths_from_vdf() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t}\n}";
        assert_eq!(library_paths(vdf), vec!["C:\\Program Files (x86)\\Steam".to_string(), "D:\\SteamLibrary".to_string()]);
    }
}
