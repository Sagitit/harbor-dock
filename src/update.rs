//! Online updates. The installed copy asks GitHub for the latest release when it starts and every
//! few hours, downloads a newer HarborDock.exe in the background, checks it against the SHA-256
//! GitHub lists for it, and switches to it when nobody is using the PC (a few minutes without
//! mouse or keyboard, and nothing full-screen), or else the next time Harbor Dock starts.
//!
//! The switch is the installer's own update: the downloaded program is started with `--update`,
//! asks the running dock to quit, puts itself in its place and starts it (see `install`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Posted to the controller when what's known about updates changed (Settings shows it).
pub const WM_APP_UPDATE: u32 = WM_APP + 27;

const FEED: &str = "https://api.github.com/repos/Sagitit/harbor-dock/releases/latest";
const ASSET: &str = "HarborDock.exe";
/// How often to ask, and how long nobody must have used the PC before switching.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(60);
const IDLE_BEFORE_SWITCH_MS: u32 = 3 * 60 * 1000;
const MAX_DOWNLOAD: usize = 64 * 1024 * 1024;

#[derive(Clone, PartialEq, Debug)]
enum Status {
    NotChecked,
    Checking,
    UpToDate,
    /// Newer version out, but this copy isn't installed (it can't update itself).
    Available(String),
    Downloading(String),
    /// Downloaded and checked: switches over when the PC is idle.
    Ready(String),
    Failed(String),
}

struct State {
    status: Status,
    busy: bool,
    last_check: Option<Instant>,
    started: Instant,
    last_switch_try: Option<Instant>,
    ctl: isize,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.lock().ok()?.as_mut().map(f)
}

/// Where downloads wait: %LOCALAPPDATA%\HarborDock\update.
fn update_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("HarborDock").join("update"))
}

/// The downloaded program waiting to be switched to, and its version.
fn ready_file() -> Option<PathBuf> {
    update_dir().map(|d| d.join("ready.txt"))
}

/// The last version an update switched to (so a release whose program reports an older version
/// than its tag can't make it update over and over).
fn applied_file() -> Option<PathBuf> {
    update_dir().map(|d| d.join("applied.txt"))
}

pub fn version() -> (u32, u32, u32) {
    parse_version(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0))
}

/// "v1.2.3" or "1.2.3" (anything after a '-' or '+' is ignored).
fn parse_version(tag: &str) -> Option<(u32, u32, u32)> {
    let core = tag.trim().trim_start_matches(['v', 'V']).split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|p| p.parse::<u32>().ok());
    let v = (parts.next()??, parts.next().flatten().unwrap_or(0), parts.next().flatten().unwrap_or(0));
    Some(v)
}

fn show(v: (u32, u32, u32)) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
}

/// Starts keeping track (the controller window gets WM_APP_UPDATE when something changes).
pub fn init(ctl: HWND) {
    if let Ok(mut s) = STATE.lock() {
        *s = Some(State { status: Status::NotChecked, busy: false, last_check: None, started: Instant::now(), last_switch_try: None, ctl: ctl.0 as isize });
    }
    // A download that was made but not switched to yet (the dock restarted meanwhile).
    if let Some(v) = pending() {
        with(|s| s.status = Status::Ready(show(v)));
    }
}

fn auto_on() -> bool {
    crate::config::Config::load().0.auto_update
}

/// What Settings says about updates.
pub fn status_text() -> String {
    let status = with(|s| s.status.clone()).unwrap_or(Status::NotChecked);
    let me = show(version());
    match status {
        Status::NotChecked if !crate::install::is_installed_copy() => format!("Version {me}. Updates come by themselves once Harbor Dock is installed"),
        Status::NotChecked => format!("Version {me}"),
        Status::Checking => "Checking\u{2026}".into(),
        Status::UpToDate => format!("Version {me} is the latest"),
        Status::Available(v) => format!("Version {v} is out. Download it from GitHub and install it to get it"),
        Status::Downloading(v) => format!("Downloading version {v}\u{2026}"),
        Status::Ready(v) => format!("Version {v} is ready. It goes in when you're away from the PC, or the next time Harbor Dock starts"),
        Status::Failed(why) => format!("Couldn't update: {why}. It tries again later"),
    }
}

/// Asks GitHub now ("Check now" in Settings).
pub fn check_now() {
    start_check();
}

/// Every minute or so (from the controller): ask GitHub when it's time, and switch to a
/// downloaded update when nobody is using the PC.
pub fn tick() {
    let installed = crate::install::is_installed_copy();
    if !installed || !auto_on() {
        return;
    }
    let due = with(|s| {
        !s.busy
            && match s.last_check {
                None => s.started.elapsed() >= if testing() { Duration::from_secs(2) } else { FIRST_CHECK_AFTER },
                Some(t) => t.elapsed() >= CHECK_EVERY,
            }
    })
    .unwrap_or(false);
    if due {
        start_check();
    }
    if matches!(with(|s| s.status.clone()), Some(Status::Ready(_))) && idle_ms() >= if testing() { 0 } else { IDLE_BEFORE_SWITCH_MS } && !fullscreen() {
        let tried_lately = with(|s| s.last_switch_try.is_some_and(|t| t.elapsed() < Duration::from_secs(10 * 60))).unwrap_or(true);
        if !tried_lately {
            with(|s| s.last_switch_try = Some(Instant::now()));
            switch_now();
        }
    }
}

fn idle_ms() -> u32 {
    let mut lii = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        if !GetLastInputInfo(&mut lii).as_bool() {
            return 0;
        }
        GetTickCount().wrapping_sub(lii.dwTime)
    }
}

/// Something full-screen in front (a film, a game, a presentation): don't switch now.
fn fullscreen() -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        // A maximized window (an app with its own title bar, say) isn't a film or a game.
        if IsZoomed(fg).as_bool() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(mon, &mut mi).as_bool() && crate::apps::foreground_is_fullscreen(mi.rcMonitor)
    }
}

fn set_status(status: Status) {
    let ctl = with(|s| {
        s.status = status;
        s.ctl
    });
    if let Some(ctl) = ctl {
        unsafe {
            let _ = PostMessageW(HWND(ctl as *mut _), WM_APP_UPDATE, WPARAM(0), LPARAM(0));
        }
    }
}

fn start_check() {
    let go = with(|s| {
        if s.busy {
            return false;
        }
        s.busy = true;
        s.last_check = Some(Instant::now());
        true
    })
    .unwrap_or(false);
    if !go {
        return;
    }
    let before = with(|s| s.status.clone()).unwrap_or(Status::NotChecked);
    if !matches!(before, Status::Ready(_)) {
        set_status(Status::Checking);
    }
    std::thread::spawn(move || {
        let result = check_and_download();
        match result {
            Ok(s) => {
                if s == Status::UpToDate {
                    crate::health::log("update: checked, up to date");
                }
                set_status(s)
            }
            Err(e) => {
                crate::health::log(&format!("update: {e}"));
                // A download that's ready stays ready.
                if matches!(before, Status::Ready(_)) {
                    set_status(before);
                } else {
                    set_status(Status::Failed(e));
                }
            }
        }
        with(|s| s.busy = false);
    });
}

/// Test builds only (feature "update-test", HARBOR_UPDATE_TEST=1): ask soon, switch without waiting.
fn testing() -> bool {
    cfg!(feature = "update-test") && std::env::var("HARBOR_UPDATE_TEST").is_ok_and(|v| v == "1")
}

/// How often the controller calls `tick`.
pub fn tick_every_ms() -> u32 {
    if testing() { 3000 } else { 60_000 }
}

/// The feed to ask (HARBOR_UPDATE_FEED, in test builds only: a pretend release).
fn feed() -> String {
    if cfg!(feature = "update-test") {
        if let Some(f) = std::env::var("HARBOR_UPDATE_FEED").ok().filter(|f| !f.is_empty()) {
            return f;
        }
    }
    FEED.to_string()
}

fn check_and_download() -> std::result::Result<Status, String> {
    let body = http_get(&feed(), 1024 * 1024, true)?;
    let release: serde_json::Value = serde_json::from_slice(&body).map_err(|_| "GitHub's answer didn't make sense".to_string())?;
    let tag = release["tag_name"].as_str().ok_or("no version in GitHub's answer")?;
    let latest = parse_version(tag).ok_or("no version in GitHub's answer")?;
    if latest <= version() {
        clear_downloads();
        return Ok(Status::UpToDate);
    }
    let v = show(latest);
    if !crate::install::is_installed_copy() {
        return Ok(Status::Available(v));
    }
    if applied_version() == Some(latest) {
        // Switched to this release before, yet it still says it's older: don't go round again.
        crate::health::log(&format!("update: version {v} was already put in; not again"));
        return Ok(Status::UpToDate);
    }
    if pending() == Some(latest) {
        return Ok(Status::Ready(v));
    }
    let asset = release["assets"]
        .as_array()
        .and_then(|a| a.iter().find(|x| x["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(ASSET))))
        .ok_or("the release has no HarborDock.exe")?;
    let url = asset["browser_download_url"].as_str().ok_or("the release has no download link")?;
    // GitHub lists each file's SHA-256: the download must match it exactly.
    let want = asset["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).ok_or("the release lists no checksum")?.to_ascii_lowercase();
    set_status(Status::Downloading(v.clone()));
    crate::health::log(&format!("update: downloading version {v}"));
    let data = http_get(url, MAX_DOWNLOAD, false)?;
    if sha256_hex(&data).as_deref() != Some(want.as_str()) {
        return Err("the download didn't match its checksum".into());
    }
    let dir = update_dir().ok_or("no place to keep the download")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let file = dir.join(format!("HarborDock-{v}.exe"));
    let part = dir.join(format!("HarborDock-{v}.exe.part"));
    std::fs::write(&part, &data).map_err(|e| e.to_string())?;
    std::fs::rename(&part, &file).map_err(|e| e.to_string())?;
    let ready = ready_file().ok_or("no place to keep the download")?;
    std::fs::write(&ready, format!("{v}\n{want}\n")).map_err(|e| e.to_string())?;
    crate::health::log(&format!("update: version {v} downloaded and checked"));
    Ok(Status::Ready(v))
}

/// A downloaded update newer than this copy, still matching its checksum.
fn pending() -> Option<(u32, u32, u32)> {
    pending_file().map(|(v, _)| v)
}

fn pending_file() -> Option<((u32, u32, u32), PathBuf)> {
    let text = std::fs::read_to_string(ready_file()?).ok()?;
    let mut lines = text.lines();
    let v = parse_version(lines.next()?)?;
    let want = lines.next()?.trim().to_ascii_lowercase();
    if v <= version() {
        return None;
    }
    let file = update_dir()?.join(format!("HarborDock-{}.exe", show(v)));
    let data = std::fs::read(&file).ok()?;
    (sha256_hex(&data)? == want).then_some((v, file))
}

fn applied_version() -> Option<(u32, u32, u32)> {
    parse_version(std::fs::read_to_string(applied_file()?).ok()?.trim())
}

/// Removes everything updates kept (uninstalling).
pub fn forget() {
    if let Some(dir) = update_dir() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Removes downloads (keeps the note of what was put in last).
fn clear_downloads() {
    let Some(dir) = update_dir() else { return };
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        if (name.starts_with("harbordock-") && (name.ends_with(".exe") || name.ends_with(".part"))) || name == "ready.txt" {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Starts the downloaded program to put itself in place (it quits this one). False if there's
/// nothing to switch to.
fn switch_now() -> bool {
    let Some((v, file)) = pending_file() else {
        set_status(Status::NotChecked);
        return false;
    };
    crate::health::log(&format!("update: switching to version {}", show(v)));
    std::process::Command::new(&file).arg("--update").spawn().is_ok()
}

/// At start, for the installed copy: a downloaded update is waiting, so put it in instead of
/// starting this one. True if it was started (this copy should end).
pub fn switch_at_start() -> bool {
    if !auto_on() {
        return false;
    }
    match pending() {
        Some(_) => switch_now(),
        None => {
            clear_downloads();
            false
        }
    }
}

/// "HarborDock.exe --update", run by `switch_now`: this downloaded copy replaces the installed one
/// without asking, and starts it.
pub fn run_update(me: &Path, target: &Path) {
    // The release's version (its tag), which is what the check compares: noted once it's in.
    let release = ready_file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| t.lines().next().map(str::to_string));
    let release = release.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    crate::health::log(&format!("update: putting version {release} in"));
    match crate::install::install_quietly(me, target) {
        Ok(()) => {
            if let Some(f) = applied_file() {
                let _ = std::fs::write(f, &release);
            }
            if let Some(f) = ready_file() {
                let _ = std::fs::remove_file(f);
            }
            let _ = std::process::Command::new(target).spawn();
        }
        Err(e) => {
            crate::health::log(&format!("update: couldn't put it in: {e}"));
            // Not tried again at every start (it downloads again later), and the dock that was
            // there starts as usual, without trying again now.
            if let Some(f) = ready_file() {
                let _ = std::fs::remove_file(f);
            }
            if target.is_file() {
                let _ = std::process::Command::new(target).arg("--skip-update").spawn();
            }
        }
    }
}

// ---------------------------------------------------------------------- web and checksum

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Downloads `url` (HTTPS; plain HTTP only from this PC, in test builds), at most `max` bytes.
fn http_get(url: &str, max: usize, api: bool) -> std::result::Result<Vec<u8>, String> {
    let offline = || "no connection".to_string();
    let wurl: Vec<u16> = url.encode_utf16().collect();
    let mut host = vec![0u16; 256];
    let mut path = vec![0u16; 2048];
    let mut uc = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host.as_mut_ptr()),
        dwHostNameLength: host.len() as u32,
        lpszUrlPath: PWSTR(path.as_mut_ptr()),
        dwUrlPathLength: path.len() as u32,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&wurl, 0, &mut uc).map_err(|_| "bad address".to_string())?;
        let host_s = String::from_utf16_lossy(&host[..uc.dwHostNameLength as usize]);
        let secure = uc.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;
        let local = cfg!(feature = "update-test") && matches!(host_s.as_str(), "localhost" | "127.0.0.1");
        if !secure && !local {
            return Err("not a secure address".into());
        }
        let session = Handle(WinHttpOpen(w!("HarborDock-Updater"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(offline());
        }
        let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
        let host_w = HSTRING::from(host_s.as_str());
        let connect = Handle(WinHttpConnect(session.0, &host_w, uc.nPort, 0));
        if connect.0.is_null() {
            return Err(offline());
        }
        let path_w = HSTRING::from(String::from_utf16_lossy(&path[..uc.dwUrlPathLength as usize]).as_str());
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle(WinHttpOpenRequest(connect.0, w!("GET"), &path_w, PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags));
        if request.0.is_null() {
            return Err(offline());
        }
        let headers: Vec<u16> = if api { "Accept: application/vnd.github+json\r\n" } else { "Accept: application/octet-stream\r\n" }.encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0).map_err(|_| offline())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| offline())?;
        let mut code = 0u32;
        let mut len = 4u32;
        let _ = WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut code as *mut u32 as *mut _), &mut len, std::ptr::null_mut());
        if code != 200 {
            return Err(format!("GitHub answered {code}"));
        }
        let mut out = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut avail).map_err(|_| "the download broke off".to_string())?;
            if avail == 0 {
                break;
            }
            let start = out.len();
            if start + avail as usize > max {
                return Err("the download is too big".into());
            }
            out.resize(start + avail as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(request.0, out[start..].as_mut_ptr() as *mut _, avail, &mut read).map_err(|_| "the download broke off".to_string())?;
            out.truncate(start + read as usize);
        }
        Ok(out)
    }
}

fn sha256_hex(data: &[u8]) -> Option<String> {
    let mut hash = [0u8; 32];
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash) };
    status.is_ok().then(|| hash.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.10"), Some((1, 10, 0)));
        assert_eq!(parse_version("v2.0.0-beta.1"), Some((2, 0, 0)));
        assert_eq!(parse_version("nope"), None);
        assert!(parse_version("v1.0.10") > parse_version("v1.0.9"));
    }

    #[test]
    fn checksum() {
        assert_eq!(sha256_hex(b"abc").as_deref(), Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
    }
}
