//! Steam downloads: while Steam downloads or updates a game, the game's icon, name, progress
//! and a bar. The widget isn't on the dock the rest of the time.
//!
//! Steam only writes a game's status file (`appmanifest_*.acf`) at the start and end of an
//! update, so the live picture comes from Steam's own log (`logs\content_log.txt`): when an
//! update starts and how big it is, which stage it's at, and when it ends. How far it has got
//! comes from the bytes already written to the game's `steamapps\downloading\<id>` folder.

use super::paint::{Face, fit, measure, paint};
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
    /// Bytes already written into place when it (re)started: a paused download goes on from there.
    pub stage_done: u64,
    /// The same for the bytes to download (for updates that say no stage size).
    pub download_done: u64,
}

/// What Steam's log says is updating now, by app id.
#[derive(Default)]
pub struct Updates {
    pub active: HashMap<u32, Active>,
    /// Updates Steam has started but queued behind another (their sizes, until it gets to them).
    waiting: HashMap<u32, Active>,
}

impl Updates {
    /// Takes in one line of Steam's content log.
    pub fn feed(&mut self, line: &str) {
        let Some(rest) = line.split_once("] AppID ").map(|(_, r)| r) else { return };
        let Some((id, what)) = rest.split_once(' ') else { return };
        let Ok(id) = id.parse::<u32>() else { return };
        if let Some(sizes) = what.strip_prefix("update started : ") {
            // "download 0/204502592, store 0/0, …, stage 0/263174264"
            // Part `k` (0: done so far, 1: in all) of "name done/all".
            let part = |name: &str, k: usize| {
                sizes
                    .split(',')
                    .map(str::trim)
                    .find_map(|p| p.strip_prefix(name))
                    .and_then(|p| p.trim().split('/').nth(k))
                    .and_then(|n| n.trim().parse::<u64>().ok())
                    .unwrap_or(0)
            };
            // Steam says this for every update it starts, also ones queued behind another: only
            // one it's already working on is downloading now.
            let a = match self.active.get_mut(&id) {
                Some(a) => {
                    a.phase = Phase::Downloading;
                    a
                }
                None => self.waiting.entry(id).or_insert(Active { phase: Phase::Downloading, total: 0, stage: 0, stage_done: 0, download_done: 0 }),
            };
            a.total = part("download", 1);
            a.stage = part("stage", 1);
            a.stage_done = part("stage", 0);
            a.download_done = part("download", 0);
        } else if let Some(state) = what.strip_prefix("App update changed : ") {
            let state = state.trim();
            if state == "None" {
                self.active.remove(&id);
                self.waiting.remove(&id);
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
                let sizes = self.waiting.remove(&id);
                self.active.entry(id).or_insert(sizes.unwrap_or(Active { phase, total: 0, stage: 0, stage_done: 0, download_done: 0 })).phase = phase;
            }
        } else if let Some(state) = what.strip_prefix("state changed : ") {
            // Paused on its own, or with all of Steam's downloads ("(Suspended)").
            if state.contains("Update Paused") || state.contains("(Suspended)") {
                self.active.remove(&id);
                self.waiting.remove(&id);
            }
        } else if what.starts_with("finished update") {
            self.active.remove(&id);
            self.waiting.remove(&id);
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

/// Steam's process id, if it's running.
fn steam_pid() -> Option<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return None };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case("steam.exe") {
                    found = Some(e.th32ProcessID);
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

/// Bytes actually written under a folder. Steam usually pre-sizes the files as sparse files,
/// so their length says nothing and what's on disk is what's been written. But it sometimes
/// reserves the whole game up front (a new install, say): then every file is already full
/// size on disk, and this can't tell (None).
fn bytes_on_disk(dir: &std::path::Path) -> Option<u64> {
    let (mut total, mut files, mut sparse) = (0u64, 0u32, 0u32);
    let whole = tally(dir, &mut total, &mut files, &mut sparse);
    // Only when every file is sparse: one reserved in full would count as done. An empty or
    // missing folder, or one that couldn't all be read, can't tell either.
    (whole && files > 0 && sparse == files).then_some(total)
}

/// Adds up `dir`; false if any of it couldn't be read.
fn tally(dir: &std::path::Path, total: &mut u64, files: &mut u32, sparse: &mut u32) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_SPARSE_FILE, GetCompressedFileSizeW};
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    let mut whole = true;
    for e in entries {
        let Ok(e) = e else { return false };
        let p = e.path();
        let Ok(meta) = e.metadata() else { return false };
        if meta.is_dir() {
            whole &= tally(&p, total, files, sparse);
        } else {
            *files += 1;
            if meta.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE.0 != 0 {
                *sparse += 1;
            }
            let wide = HSTRING::from(p.as_os_str());
            let mut high = 0u32;
            let low = unsafe { GetCompressedFileSizeW(&wide, Some(&mut high)) };
            if low == u32::MAX {
                return false;
            }
            *total += ((high as u64) << 32) | low as u64;
        }
    }
    whole
}

/// Everything Steam has written to disk since it started (bytes), or None if Windows won't say.
fn steam_written(pid: u32) -> Option<u64> {
    use windows::Win32::System::Threading::{GetProcessIoCounters, IO_COUNTERS, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut io = IO_COUNTERS::default();
        let ok = GetProcessIoCounters(h, &mut io).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(h);
        ok.then_some(io.WriteTransferCount)
    }
}

/// How many of a download's `total` bytes are done. `on_disk`: what the download folder holds,
/// when that can tell (see [`bytes_on_disk`]). Otherwise: `at_start` (done when it last
/// started, from Steam's log) plus `written_since` (what Steam has written since then), or
/// Steam's own saved count `saved` if that's further on.
pub fn progress(on_disk: Option<u64>, at_start: u64, written_since: u64, saved: u64, total: u64) -> u64 {
    on_disk.unwrap_or_else(|| (at_start + written_since).max(saved)).min(total)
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
    /// A small logo on the icon's corner: where it comes from (Steam, for a game).
    pub badge: Option<Picture>,
    /// Bytes a second (browser downloads, whose size isn't known: `total` is 0).
    pub speed: u64,
    /// The app downloading it (browser downloads).
    pub app: String,
    /// The folder it's going into (browser downloads; Steam's list for a game).
    pub folder: Option<String>,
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
    /// Per game: bytes on disk so far (None: can't tell, see `bytes_on_disk`) and Steam's own
    /// saved count, and when they were looked at (counting walks every file of the download,
    /// so not more than every few seconds).
    disk: HashMap<u32, (std::time::Instant, Phase, (Option<u64>, u64))>,
    /// Per game: done when its download last started (the log's count, and where the bar starts
    /// from), and which Steam had written how much by then.
    base: HashMap<u32, (u64, u64, u32, Option<u64>)>,
    /// Per game: the most it has shown done (the bar never goes back).
    shown: HashMap<u32, u64>,
}

impl Watch {
    fn new(steam: String) -> Self {
        let steam_icon = crate::apps::load_icon(&format!("{steam}\\steam.exe"), 64).map(Arc::new);
        Watch { steam, log_at: u64::MAX, partial: String::new(), updates: Updates::default(), games: HashMap::new(), steam_icon, disk: HashMap::new(), base: HashMap::new(), shown: HashMap::new() }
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

    fn downloads(&mut self, pid: u32) -> Vec<Download> {
        self.read_log();
        // Steam's logo can fail to load just as the dock starts: try again until it does (a
        // fresh look each time, not the remembered failure).
        if self.steam_icon.is_none() && !self.updates.active.is_empty() {
            self.steam_icon = crate::apps::load_icon_now(&format!("{}\\steam.exe", self.steam), 64).map(Arc::new);
        }
        let active: Vec<(u32, Active)> = self.updates.active.iter().map(|(k, v)| (*k, *v)).collect();
        let written = steam_written(pid);
        // Steam downloads one game at a time; if more than one is going, its writes can't be
        // shared out between them, so none gets them.
        let downloading = active.iter().filter(|(_, a)| matches!(a.phase, Phase::Downloading | Phase::Preparing)).count();
        let mut out = Vec::new();
        for (id, a) in active {
            let (name, lib, icon) = self.game(id);
            let total = if a.stage > 0 { a.stage } else { a.total };
            let done = match a.phase {
                Phase::Downloading | Phase::Preparing => {
                    // Looked at again every few seconds, and afresh when the stage changes.
                    let fresh = self.disk.get(&id).filter(|(at, phase, _)| *phase == a.phase && at.elapsed() < std::time::Duration::from_secs(3)).map(|(_, _, b)| *b);
                    let (on_disk, saved) = fresh.unwrap_or_else(|| {
                        let on_disk = bytes_on_disk(&std::path::Path::new(&lib).join("steamapps").join("downloading").join(id.to_string()));
                        // Steam's own count, saved in the game's manifest now and then: only while
                        // that manifest is about this same download (the same size), not the last one.
                        let saved = if on_disk.is_some() || a.stage == 0 {
                            0
                        } else {
                            let acf = std::fs::read_to_string(std::path::Path::new(&lib).join("steamapps").join(format!("appmanifest_{id}.acf"))).unwrap_or_default();
                            let num = |k: &str| field(&acf, k).and_then(|v| v.parse::<u64>().ok());
                            if num("BytesToStage") == Some(total) { num("BytesStaged").unwrap_or(0) } else { 0 }
                        };
                        self.disk.insert(id, (std::time::Instant::now(), a.phase, (on_disk, saved)));
                        (on_disk, saved)
                    });
                    let logged = if a.stage > 0 { a.stage_done } else { a.download_done };
                    // Where it was when this (re)start was first seen (the saved count, if that's
                    // further on: the log's may be old), and what Steam had written by then. It
                    // counts from there again on a new start (resumed after a pause), another
                    // Steam or a counter that went back (Steam restarted), and until the download
                    // proper starts (making room for the game isn't progress), and while another
                    // game downloads too (its writes aren't this one's).
                    let base = self.base.get(&id).copied();
                    let restarted = base.is_some_and(|b| b.0 != logged || b.2 != pid);
                    let stale = restarted || base.is_none_or(|b| b.3.is_none() || written.is_some_and(|w| Some(w) < b.3)) || a.phase != Phase::Downloading || downloading > 1;
                    if stale {
                        let start = if base.is_some() && !restarted { self.shown.get(&id).copied().unwrap_or(0) } else { logged.max(saved) };
                        self.base.insert(id, (logged, start, pid, written));
                    }
                    if restarted {
                        // Steam says where it is now: start from that, even if it's further back.
                        self.shown.remove(&id);
                    }
                    let (_, start, _, at) = self.base[&id];
                    // Steam's writes are bytes written into place: they only measure against a
                    // stage size, not against the (compressed) bytes to download.
                    let since = match (written, at) {
                        (Some(w), Some(a0)) if a.stage > 0 => w.saturating_sub(a0),
                        _ => 0,
                    };
                    let now = progress(on_disk, start, since, saved, total);
                    // Never backwards (a counter that couldn't be read for a moment, say).
                    let shown = self.shown.entry(id).or_insert(0);
                    *shown = (*shown).max(now).min(total);
                    *shown
                }
                _ => total,
            };
            let frac = if total == 0 { 0.0 } else { (done as f64 / total as f64).clamp(0.0, 0.99) as f32 };
            // Steam's logo on the game's own icon (not on Steam's, when the game has none).
            let badge = icon.as_ref().filter(|i| !self.steam_icon.as_ref().is_some_and(|s| Arc::ptr_eq(i, s))).and(self.steam_icon.clone());
            out.push(Download { id, name, phase: a.phase, frac, done, total, icon, badge, speed: 0, app: "Steam".into(), folder: None });
        }
        let active = &self.updates.active;
        self.disk.retain(|id, _| active.contains_key(id));
        self.base.retain(|id, _| active.contains_key(id));
        self.shown.retain(|id, _| active.contains_key(id));
        out.sort_by(|a, b| b.frac.total_cmp(&a.frac).then(a.id.cmp(&b.id)));
        out
    }
}

static DOWNLOADS: Mutex<Vec<Download>> = Mutex::new(Vec::new());
static STARTED: AtomicBool = AtomicBool::new(false);
/// Watching for downloads: on while the Steam switch is (the widget itself only exists
/// while something downloads, so it can't be what keeps the watch going).
static WATCH: AtomicBool = AtomicBool::new(false);
/// Browser downloads too.
static BROWSERS: AtomicBool = AtomicBool::new(true);

/// Called whenever the dock reads its settings.
pub fn keep_watching(on: bool, browsers: bool) {
    BROWSERS.store(browsers, Ordering::Relaxed);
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
        let mut files = super::files::Look::default();
        // Each browser's logo (looked up once).
        let mut logos: HashMap<String, Option<Picture>> = HashMap::new();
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
            let mut now = Vec::new();
            if let Some(pid) = steam_pid() {
                if watch.is_none() {
                    watch = steam_dir().map(Watch::new);
                }
                now = watch.as_mut().map(|w| w.downloads(pid)).unwrap_or_default();
            } else {
                watch = None;
            }
            if BROWSERS.load(Ordering::Relaxed) {
                now.extend(files.downloads().into_iter().map(|p| browser_download(p, &mut logos)));
            }
            let busy = !now.is_empty();
            publish(now);
            std::thread::sleep(Duration::from_secs(if busy { 1 } else { 3 }));
        }
    });
}

/// A browser download, ready to show: the browser's logo, the file's name, how much has come.
fn browser_download(p: super::files::Partial, logos: &mut HashMap<String, Option<Picture>>) -> Download {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    p.path.hash(&mut h);
    let icon = p.app.as_ref().and_then(|exe| logos.entry(exe.to_lowercase()).or_insert_with(|| crate::apps::load_icon(exe, 64).map(Arc::new)).clone());
    if logos.len() > 16 {
        logos.clear();
    }
    let app = p.app.as_deref().and_then(|exe| std::path::Path::new(exe).file_stem()).map(|s| s.to_string_lossy().into_owned()).map(|s| app_name(&s)).unwrap_or_default();
    Download {
        // Apart from Steam's game numbers (which stay below this).
        id: (h.finish() as u32) | 0x8000_0000,
        name: p.name,
        phase: Phase::Downloading,
        frac: 0.0,
        done: p.size,
        total: 0,
        icon,
        badge: None,
        speed: p.speed,
        app,
        folder: p.path.parent().map(|d| d.to_string_lossy().into_owned()),
    }
}

/// A program's file name as a name to show ("zen" → "Zen", "msedge" → "Edge").
fn app_name(stem: &str) -> String {
    match stem.to_lowercase().as_str() {
        "msedge" => "Edge".into(),
        "chrome" => "Chrome".into(),
        "firefox" => "Firefox".into(),
        "brave" => "Brave".into(),
        _ => {
            let mut c = stem.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
    }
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
        self.downloads.iter().map(|d| format!("{}={:?}{}|{}|{}|{}|{}", d.id, d.phase, (d.frac * 100.0).floor(), super::files::size_text(d.done), super::files::size_text(d.speed), d.speed > 0, d.icon.is_some())).collect::<Vec<_>>().join(",")
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let s = ctx.s;
        let (pad, size, icon) = (12.0 * s, 13.0 * s, 30.0 * s);
        let Some(first) = self.downloads.first().cloned() else {
            return Ok(Drawn { w: 0.0, zones: vec![], min: 0.0, max: 0.0, form: 0, page: 0 });
        };
        // A browser download's size isn't known: how much has come, and how fast, instead.
        let known = first.total > 0;
        let status = match first.phase {
            Phase::Downloading if known => format!("{}%", (first.frac * 100.0).floor() as u32),
            Phase::Downloading => super::files::size_text(first.done),
            p => p.label().to_string(),
        };
        let more = if self.downloads.len() > 1 { format!("+{}", self.downloads.len() - 1) } else { String::new() };
        // Room for the size as it grows, so the widget doesn't change width every second.
        let status_w = measure(ctx, &status, Face::Bold, size).ceil().max(if known { 0.0 } else { measure(ctx, "000 MB", Face::Bold, size).ceil() });
        let more_w = if more.is_empty() { 0.0 } else { measure(ctx, &more, Face::Text, size).ceil() + 6.0 * s };
        let names = names(&first);
        let name_w = measure(ctx, &names[0], Face::Text, size).ceil().min(200.0 * s);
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
                p.hover(0.0, w, pressed)?;
            }
            let mid = (p.h / 2.0).round();
            // The game's (or the browser's) icon.
            let top_y = mid - icon / 2.0;
            match first.icon.as_deref() {
                Some(pic) => p.image(pic, pad, top_y, icon, 6.0 * s)?,
                None => p.text("\u{E896}", pad, mid, pad + icon, Face::Icon, 16.0 * s, p.ink(), 0.9).map(|_| ())?,
            }
            // Where it comes from: a small logo on the icon's corner (its own shape, no box
            // behind it).
            if let Some(badge) = first.badge.as_deref() {
                let side = (icon * 0.58).round();
                let (bl, bt) = (pad + icon - side + 3.0 * s, top_y + icon - side + 3.0 * s);
                p.image(badge, bl, bt, side, side * 0.3)?;
            }
            let left = pad + icon + gap;
            let right = w - pad;
            let text_room = right - left - status_w - more_w;
            if text_room >= 40.0 * s {
                // Name and progress above, the bar (or the speed) below.
                let top = mid - 6.0 * s;
                let name = fit(ctx, &names, Face::Text, size, text_room - 8.0 * s);
                p.text(name, left, top, left + text_room - 8.0 * s, Face::Text, size, p.ink(), 0.9)?;
                p.text(&status, right - more_w - status_w, top, right - more_w + 2.0, Face::Bold, size, p.ink(), 0.96)?;
                if !more.is_empty() {
                    p.text(&more, right - more_w + 6.0 * s, top, right + 2.0, Face::Text, size, p.ink(), 0.6)?;
                }
                if known || first.phase != Phase::Downloading {
                    p.bar(left, mid + 7.0 * s, right - left, frac, (0.40, 0.65, 1.0))?;
                } else {
                    let speed = if first.speed > 0 { format!("{}/s", super::files::size_text(first.speed)) } else { "Waiting\u{2026}".into() };
                    p.text(&speed, left, mid + 9.0 * s, right, Face::Text, 10.5 * s, p.ink(), 0.6)?;
                }
            } else {
                p.text(&status, left, mid, left + status_w + 2.0, Face::Bold, size, p.ink(), 0.96)?;
                if !more.is_empty() {
                    p.text(&more, left + status_w + 6.0 * s, mid, right + 2.0, Face::Text, size, p.ink(), 0.6)?;
                }
            }
            Ok(())
        })?;
        Ok(Drawn { w, zones: vec![[0.0, w]], min, max, form: 0, page: 0 })
    }

    fn click(&mut self, _zone: usize) {
        if let Some(id) = self.downloads.first().map(|d| d.id as usize) {
            self.picked(id);
        }
    }

    /// Several at once: a small list of them all, each opening where it can be seen.
    /// Each row is the download's own id, so it still means the same one as rows come and go.
    fn list(&self, open: bool) -> Option<Vec<crate::menu::Entry>> {
        if self.downloads.len() < 2 && !open {
            return None;
        }
        if self.downloads.is_empty() {
            return Some(vec![crate::menu::Entry::item(usize::MAX, "Nothing downloading now", Some('\u{E73E}')).enabled(false)]);
        }
        Some(
            self.downloads
                .iter()
                .map(|d| crate::menu::Entry::Rich {
                    id: d.id as usize,
                    pic: d.icon.clone(),
                    badge: d.badge.clone(),
                    title: names(d).swap_remove(0),
                    detail: detail(d),
                    frac: (d.phase != Phase::Downloading || d.total > 0).then_some(match d.phase {
                        Phase::Downloading => d.frac,
                        Phase::Preparing => 0.0,
                        _ => 1.0,
                    }),
                })
                .collect(),
        )
    }

    fn picked(&mut self, id: usize) {
        match self.downloads.iter().find(|d| d.id as usize == id).map(|d| d.folder.clone()) {
            Some(Some(folder)) => crate::status::open(&folder),
            Some(None) => crate::status::open("steam://open/downloads"),
            None => {}
        }
    }

    fn tip(&self, _zone: usize) -> String {
        if self.downloads.len() > 1 {
            return format!("{} downloads \u{B7} click to see them all", self.downloads.len());
        }
        self.downloads.iter().map(|d| format!("{} \u{B7} {}", d.name, detail(d))).collect::<Vec<_>>().join("\n")
    }
}

/// The ways to write a download's name, longest first: a game's without its extras; a
/// file's as it is (two files may differ only in what a tidy-up would take away).
fn names(d: &Download) -> Vec<String> {
    if d.folder.is_some() { vec![d.name.clone()] } else { super::names::choices(&d.name) }
}

/// How a download is going, in words: "18% · 12.1 GB of 65.0 GB · Steam", or for a browser
/// download (whose size isn't known) "40 MB so far · 2 MB/s · Zen".
fn detail(d: &Download) -> String {
    use super::files::size_text;
    let mut parts = match d.phase {
        Phase::Downloading if d.total > 0 => vec![format!("{}%", (d.frac * 100.0).floor()), format!("{} of {}", size_text(d.done), size_text(d.total))],
        Phase::Downloading if d.speed > 0 => vec![format!("{} so far", size_text(d.done)), format!("{}/s", size_text(d.speed))],
        Phase::Downloading => vec![format!("{} so far", size_text(d.done))],
        p => vec![p.label().to_string()],
    };
    if !d.app.is_empty() {
        parts.push(d.app.clone());
    }
    parts.join(" \u{B7} ")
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
    fn a_resumed_download_remembers_how_far_it_had_got() {
        let mut u = Updates::default();
        u.feed("[2026-12-09 14:31:12] AppID 292030 update started : download 481266176/64516970512, store 0/0, reuse 0/0, delta 0/0, stage 534847678/69810855672 ");
        u.feed("[2026-12-09 14:31:12] AppID 292030 App update changed : Running Update,Downloading,Staging,");
        let a = u.active.get(&292030).expect("active");
        assert_eq!((a.total, a.stage, a.stage_done), (64516970512, 69810855672, 534847678));
    }

    #[test]
    fn progress_of_a_download_steam_reserved_in_full() {
        // Sparse files (an update): what's on disk is what's been written.
        assert_eq!(progress(Some(300), 100, 50, 0, 1000), 300);
        // Reserved in full (a new install): where it was at its start, plus what Steam wrote since.
        assert_eq!(progress(None, 100, 50, 0, 1000), 150);
        // Steam's own saved count, when it's further on.
        assert_eq!(progress(None, 100, 50, 400, 1000), 400);
        // Never past the end.
        assert_eq!(progress(None, 900, 500, 0, 1000), 1000);
    }

    #[test]
    fn byte_counts_from_a_manifest() {
        let acf = "\"AppState\"\n{\n\t\"BytesToStage\"\t\t\"69810855672\"\n\t\"BytesStaged\"\t\t\"638971150\"\n}";
        assert_eq!(field(acf, "BytesStaged").and_then(|v| v.parse::<u64>().ok()), Some(638971150));
    }

    #[test]
    fn paused_update_is_dropped() {
        let mut u = feed_until(WILDLANDS, 5);
        u.feed("[2026-12-09 03:18:20] AppID 460930 state changed : Update Required,Fully Installed,Update Paused,");
        assert!(u.active.is_empty());
    }

    // A new install: Steam starts the game and queues its redistributables behind it.
    const SKYRIM: &str = "[2026-12-12 05:09:01] AppID 489830 App update changed : Running Update,
[2026-12-12 05:09:01] AppID 228980 update started : download 0/23045200, store 0/0, reuse 0/238, delta 0/0, stage 0/29759921
[2026-12-12 05:09:01] AppID 228980 state changed : Update Required,Fully Installed,Update Queued,Update Running,Update Started,
[2026-12-12 05:09:01] AppID 489830 update started : download 0/12740520016, store 0/0, reuse 0/0, delta 0/0, stage 0/16092533099
[2026-12-12 05:09:01] AppID 489830 state changed : Update Required,Update Queued,Update Running,Update Started,
[2026-12-12 05:09:01] AppID 489830 App update changed : Running Update,Downloading,Staging,
[2026-12-12 05:09:28] AppID 489830 update canceled : Disabled (Suspended)
[2026-12-12 05:09:28] AppID 489830 App update changed : Running Update,Downloading,Staging,Stopping,
[2026-12-12 05:09:29] AppID 489830 App update changed : Running Update,Stopping,
[2026-12-12 05:09:29] AppID 489830 App update changed : None
[2026-12-12 05:09:29] AppID 228980 state changed : Update Required,Fully Installed,Update Queued,Update Started, (Suspended)
[2026-12-12 05:09:29] AppID 489830 state changed : Update Required,Update Queued,Update Started, (Suspended)
";

    #[test]
    fn a_queued_update_waits_until_steam_downloads_it() {
        let u = feed_until(SKYRIM, 6);
        assert_eq!(u.active.keys().copied().collect::<Vec<_>>(), vec![489830]);
        assert_eq!(u.active[&489830].stage, 16092533099);
    }

    #[test]
    fn a_queued_update_starts_with_its_sizes() {
        let mut u = feed_until(SKYRIM, 6);
        u.feed("[2026-12-12 05:30:00] AppID 228980 App update changed : Running Update,Downloading,Staging,");
        assert_eq!(u.active.get(&228980).map(|a| (a.phase, a.stage)), Some((Phase::Downloading, 29759921)));
    }

    #[test]
    fn pausing_every_download_clears_them_all() {
        let u = feed_until(SKYRIM, 12);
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
