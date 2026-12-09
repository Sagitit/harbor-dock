//! Steam downloads: while Steam downloads or updates a game, its name, % and a bar. Read from
//! Steam's own per-game files (`appmanifest_*.acf`) every 3 s while Steam runs; the widget
//! isn't on the dock the rest of the time.

use super::paint::{Face, measure, paint};
use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::UI::Composition::CompositionDrawingSurface;
use windows::core::*;

/// Steam's app state bits (in the manifest's "StateFlags").
const UPDATE_RUNNING: u64 = 256;
const UPDATE_PAUSED: u64 = 512;
const UPDATE_STARTED: u64 = 1024;
const DOWNLOADING: u64 = 1_048_576;

/// One game downloading.
#[derive(Clone, Debug, PartialEq)]
pub struct Download {
    pub name: String,
    pub done: u64,
    pub total: u64,
}

impl Download {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 { 0.0 } else { (self.done as f64 / self.total as f64).clamp(0.0, 1.0) as f32 }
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

/// The download a game's manifest describes, if it is downloading now (not done, not paused,
/// not just waiting in the queue).
pub fn parse_manifest(text: &str) -> Option<Download> {
    let flags: u64 = field(text, "StateFlags")?.parse().ok()?;
    let total: u64 = field(text, "BytesToDownload").and_then(|v| v.parse().ok()).unwrap_or(0);
    let done: u64 = field(text, "BytesDownloaded").and_then(|v| v.parse().ok()).unwrap_or(0);
    let started = flags & (UPDATE_STARTED | UPDATE_RUNNING | DOWNLOADING) != 0;
    if !started || flags & UPDATE_PAUSED != 0 || total == 0 || done >= total {
        return None;
    }
    // Waiting in the queue with nothing fetched yet doesn't count.
    if done == 0 && flags & (UPDATE_RUNNING | DOWNLOADING) == 0 {
        return None;
    }
    Some(Download { name: field(text, "name").unwrap_or("Steam").replace("\\\\", "\\"), done, total })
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

/// Everything downloading now, furthest along first.
fn read_downloads() -> Vec<Download> {
    if !steam_running() {
        return Vec::new();
    }
    let Some(dir) = steam_dir() else { return Vec::new() };
    let mut libs = std::fs::read_to_string(format!("{dir}\\steamapps\\libraryfolders.vdf")).map(|v| library_paths(&v)).unwrap_or_default();
    if libs.is_empty() {
        libs.push(dir);
    }
    let mut out = Vec::new();
    for lib in libs {
        let Ok(entries) = std::fs::read_dir(format!("{lib}\\steamapps")) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("appmanifest_") && name.ends_with(".acf") {
                if let Some(d) = std::fs::read_to_string(e.path()).ok().and_then(|t| parse_manifest(&t)) {
                    out.push(d);
                }
            }
        }
    }
    out.sort_by(|a, b| b.fraction().total_cmp(&a.fraction()));
    out
}

static DOWNLOADS: Mutex<Vec<Download>> = Mutex::new(Vec::new());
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
static STARTED: AtomicBool = AtomicBool::new(false);

fn start() {
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| loop {
        if !WATCH.load(Ordering::Relaxed) {
            STARTED.store(false, Ordering::Relaxed);
            return;
        }
        let now = read_downloads();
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
        std::thread::sleep(Duration::from_secs(3));
    });
}

pub struct SteamWidget {
    downloads: Vec<Download>,
}

impl Default for SteamWidget {
    fn default() -> Self {
        SteamWidget { downloads: Vec::new() }
    }
}

impl Widget for SteamWidget {
    fn id(&self) -> WidgetId {
        WidgetId::Steam
    }

    fn update(&mut self, _cfg: &Config) -> bool {
        start();
        if let Ok(d) = DOWNLOADS.lock() {
            self.downloads = d.clone();
        }
        !self.downloads.is_empty()
    }

    fn key(&self, _ctx: &Ctx) -> String {
        self.downloads.iter().map(|d| format!("{}={}", d.name, (d.fraction() * 100.0).floor())).collect::<Vec<_>>().join(",")
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let s = ctx.s;
        let (pad, size, icon) = (14.0 * s, 13.0 * s, 22.0 * s);
        let Some(first) = self.downloads.first().cloned() else {
            return Ok(Drawn { w: 0.0, zones: vec![], min: 0.0, max: 0.0 });
        };
        let pct = format!("{}%", (first.fraction() * 100.0).floor() as u32);
        let more = if self.downloads.len() > 1 { format!("+{}", self.downloads.len() - 1) } else { String::new() };
        let pct_w = measure(ctx, &pct, Face::Bold, size).ceil();
        let more_w = if more.is_empty() { 0.0 } else { measure(ctx, &more, Face::Text, size).ceil() + 6.0 * s };
        let name_w = measure(ctx, &first.name, Face::Text, size).ceil().min(200.0 * s);
        let min = (2.0 * pad + icon + pct_w + more_w).ceil();
        let natural = 2.0 * pad + icon + name_w.max(90.0 * s) + 8.0 * s + pct_w + more_w;
        let max = (520.0 * s).max(min);
        let w = ctx.width.unwrap_or(natural).clamp(min, max).round();
        let (hover, pressed) = (ctx.hover == Some(0), ctx.pressed == Some(0));
        let frac = first.fraction();
        paint(ctx, surface, w, |p| {
            if hover {
                p.hover(4.0 * s, w - 4.0 * s, pressed)?;
            }
            let mid = (p.h / 2.0).round();
            let x = pad;
            // A download arrow.
            p.text("\u{E896}", x, mid, x + icon, Face::Icon, 16.0 * s, p.ink(), 0.9)?;
            let left = x + icon;
            let right = w - pad;
            let text_room = right - left - pct_w - more_w;
            if text_room >= 40.0 * s {
                // Name and % above, the bar below.
                let top = mid - 6.0 * s;
                p.text(&first.name, left, top, left + text_room - 8.0 * s, Face::Text, size, p.ink(), 0.9)?;
                p.text(&pct, right - more_w - pct_w, top, right - more_w + 2.0, Face::Bold, size, p.ink(), 0.96)?;
                if !more.is_empty() {
                    p.text(&more, right - more_w + 6.0 * s, top, right + 2.0, Face::Text, size, p.ink(), 0.6)?;
                }
                p.bar(left, mid + 7.0 * s, right - left, frac, (0.40, 0.65, 1.0))?;
            } else {
                p.text(&pct, left, mid, left + pct_w + 2.0, Face::Bold, size, p.ink(), 0.96)?;
                if !more.is_empty() {
                    p.text(&more, left + pct_w + 6.0 * s, mid, right + 2.0, Face::Text, size, p.ink(), 0.6)?;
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
        let gb = |b: u64| b as f64 / 1_073_741_824.0;
        self.downloads
            .iter()
            .map(|d| format!("{} \u{B7} {}% \u{B7} {:.1} of {:.1} GB", d.name, (d.fraction() * 100.0).floor(), gb(d.done), gb(d.total)))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOWNLOADING: &str = r#""AppState"
{
	"appid"		"1174180"
	"name"		"Red Dead Redemption 2"
	"StateFlags"		"1026"
	"BytesToDownload"		"2000000000"
	"BytesDownloaded"		"500000000"
	"InstalledDepots"
	{
		"1174181"
		{
			"manifest"		"1"
			"size"		"2"
		}
	}
}"#;

    const IDLE: &str = r#""AppState"
{
	"appid"		"228980"
	"name"		"Steamworks Common Redistributables"
	"StateFlags"		"4"
	"BytesToDownload"		"0"
	"BytesDownloaded"		"0"
}"#;

    #[test]
    fn parse_manifest_progress() {
        let d = parse_manifest(DOWNLOADING).expect("downloading");
        assert_eq!(d.name, "Red Dead Redemption 2");
        assert_eq!(d.done, 500_000_000);
        assert_eq!(d.total, 2_000_000_000);
        assert!((d.fraction() - 0.25).abs() < 1e-6);
    }

    #[test]
    fn idle_manifest_is_not_downloading() {
        assert!(parse_manifest(IDLE).is_none());
        // Queued but paused: not shown either.
        assert!(parse_manifest(&DOWNLOADING.replace("\"1026\"", "\"1542\"")).is_none());
    }

    #[test]
    fn library_paths_from_vdf() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t}\n}";
        assert_eq!(library_paths(vdf), vec!["C:\\Program Files (x86)\\Steam".to_string(), "D:\\SteamLibrary".to_string()]);
    }
}
