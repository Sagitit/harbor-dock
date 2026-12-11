//! Everything about apps and their windows: finding open windows the way the taskbar does,
//! working out which app each belongs to, launching, switching, minimizing and closing.

use std::collections::HashMap;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub const APPS_FOLDER: &str = "shell:AppsFolder\\";

/// PKEY_AppUserModel_ID: the ID Windows uses to group a window under an app on the taskbar.
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};

/// What a pinned entry points at, used to match it with open windows.
#[derive(Clone, Debug, Default)]
pub struct Target {
    pub exe: Option<String>,   // lowercase full path
    pub aumid: Option<String>, // lowercase app ID
    /// Program file name, e.g. "discord.exe". Catches apps started through an updater
    /// (Discord, Slack, Teams...) whose shortcut points at Update.exe.
    pub exe_name: Option<String>,
}

pub fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_lowercase()
}

#[derive(Clone, Debug)]
pub struct WinInfo {
    pub hwnd: HWND,
    pub exe: String,           // lowercase
    pub aumid: Option<String>, // lowercase
    pub packaged: bool,        // a Store/packaged app: launch it through shell:AppsFolder
    pub aumid_raw: Option<String>,
    pub exe_raw: String,
}

#[derive(Clone, Default)]
struct ProcInfo {
    exe: String,
    packaged_aumid: Option<String>,
}

#[derive(Default)]
pub struct WindowScanner {
    procs: HashMap<u32, ProcInfo>,
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn pwstr_take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

/// Works out the program / app ID behind a pinned path (.exe, .lnk or shell:AppsFolder\ID).
pub fn resolve_target(path: &str) -> Target {
    let p = path.trim();
    // (Checked slicing: a path with non-English letters may not split at that byte.)
    if p.len() > APPS_FOLDER.len() && p.get(..APPS_FOLDER.len()).is_some_and(|h| h.eq_ignore_ascii_case(APPS_FOLDER)) {
        return Target { exe: None, aumid: Some(p[APPS_FOLDER.len()..].to_lowercase()), exe_name: None };
    }
    if p.to_lowercase().ends_with(".lnk") {
        // Each dock asks on every refresh: read a shortcut again only when the file changed.
        thread_local! {
            static SHORTCUTS: std::cell::RefCell<HashMap<String, (Option<std::time::SystemTime>, Target)>> = std::cell::RefCell::new(HashMap::new());
        }
        let stamp = std::fs::metadata(p).and_then(|m| m.modified()).ok();
        if let Some(t) = SHORTCUTS.with(|s| s.borrow().get(p).filter(|(when, _)| stamp.is_some() && *when == stamp).map(|(_, t)| t.clone())) {
            return t;
        }
        let t = resolve_shortcut(p).unwrap_or_default();
        SHORTCUTS.with(|s| {
            let mut s = s.borrow_mut();
            if s.len() > 256 {
                s.clear();
            }
            s.insert(p.to_string(), (stamp, t.clone()));
        });
        return t;
    }
    let exe = expand_env(p).to_lowercase();
    Target { exe_name: Some(file_name(&exe)), exe: Some(exe), aumid: None }
}

fn expand_env(p: &str) -> String {
    if !p.contains('%') {
        return p.to_string();
    }
    let src = wide(p);
    let mut buf = vec![0u16; 1024];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf)) };
    if n == 0 || n as usize > buf.len() {
        return p.to_string();
    }
    String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)])
}

fn resolve_shortcut(path: &str) -> Option<Target> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        let mut exe = None;
        if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_ok() {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
            if len > 0 {
                exe = Some(String::from_utf16_lossy(&buf[..len]).to_lowercase());
            }
        }
        let mut aumid = None;
        if let Ok(store) = link.cast::<IPropertyStore>() {
            if let Ok(v) = store.GetValue(&PKEY_APP_USER_MODEL_ID) {
                if let Ok(s) = PropVariantToStringAlloc(&v) {
                    let s = pwstr_take(s);
                    if !s.is_empty() {
                        aumid = Some(s.to_lowercase());
                    }
                }
            }
        }
        let mut exe_name = exe.as_deref().map(file_name);
        let mut args = [0u16; 1024];
        if link.GetArguments(&mut args).is_ok() {
            let len = args.iter().position(|&c| c == 0).unwrap_or(0);
            let args = String::from_utf16_lossy(&args[..len]);
            let mut parts = args.split_whitespace();
            while let Some(a) = parts.next() {
                if a.eq_ignore_ascii_case("--processStart") {
                    if let Some(n) = parts.next() {
                        exe_name = Some(n.trim_matches('"').to_lowercase());
                    }
                }
            }
        }
        Some(Target { exe, aumid, exe_name })
    }
}

/// A friendly name for a program: its "File description", or else its file name.
pub fn friendly_name(exe_path: &str) -> String {
    let fallback = || {
        let stem = std::path::Path::new(exe_path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let mut c = stem.chars();
        match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => stem,
        }
    };
    unsafe {
        let path = HSTRING::from(exe_path);
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return fallback();
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoW(&path, 0, size, data.as_mut_ptr() as *mut _).is_err() {
            return fallback();
        }
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(data.as_ptr() as *const _, w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len).as_bool() || len < 4 {
            return fallback();
        }
        let lang = *(ptr as *const u16);
        let cp = *(ptr as *const u16).add(1);
        let key = HSTRING::from(format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", lang, cp));
        if VerQueryValueW(data.as_ptr() as *const _, &key, &mut ptr, &mut len).as_bool() && len > 1 {
            let slice = std::slice::from_raw_parts(ptr as *const u16, len as usize);
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..end]).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
        fallback()
    }
}

/// Display name for a Store app, e.g. "Calculator".
pub fn shell_display_name(parse_name: &str) -> Option<String> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(parse_name), None).ok()?;
        let s = pwstr_take(item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?);
        (!s.is_empty()).then_some(s)
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn is_explorer(exe: &str) -> bool {
    exe.rsplit(['\\', '/']).next().is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"))
}

const FILE_OPERATION_CLASS: &str = "OperationStatusWindow";

fn app_window_class(exe: &str, class: &str) -> bool {
    if is_explorer(exe) {
        // Keep regular folder windows and real transfers in Explorer's previews.
        return matches!(class, "CabinetWClass" | "ExploreWClass" | FILE_OPERATION_CLASS);
    }
    !matches!(class, "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow")
}

pub fn is_explorer_transfer(hwnd: HWND) -> bool {
    class_name(hwnd) == FILE_OPERATION_CLASS && is_explorer(&window_exe(hwnd))
}

pub fn can_restore_from_tray(path: &str) -> bool {
    // The shell runs even with no folder windows open. In that case, launch Explorer normally.
    path.to_ascii_lowercase().ends_with(".exe") && !is_explorer(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_groups_folders_and_transfers_but_ignores_shell_helpers() {
        let explorer = r"C:\WINDOWS\Explorer.EXE";
        assert!(app_window_class(explorer, "CabinetWClass"));
        assert!(app_window_class(explorer, "ExploreWClass"));
        assert!(!app_window_class(explorer, "MS_WebcheckMonitor"));
        assert!(app_window_class(explorer, "OperationStatusWindow"));
        assert!(app_window_class(r"C:\Apps\Chat.exe", "ChatWindow"));
    }

    #[test]
    fn explorer_does_not_restore_hidden_shell_windows() {
        assert!(!can_restore_from_tray(r"C:\Windows\Explorer.EXE"));
        assert!(can_restore_from_tray(r"C:\Apps\Chat.EXE"));
        assert!(!can_restore_from_tray(r"C:\Apps\Chat.lnk"));
    }
}

fn window_aumid(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let v = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let s = pwstr_take(PropVariantToStringAlloc(&v).ok()?);
        (!s.is_empty()).then_some(s)
    }
}

/// The program file a window belongs to.
pub fn window_exe(hwnd: HWND) -> String {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 { String::new() } else { process_info(pid).exe }
}

fn process_info(pid: u32) -> ProcInfo {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return ProcInfo::default();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let exe = if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        let mut alen = buf.len() as u32;
        let packaged_aumid = if GetApplicationUserModelId(h, &mut alen, PWSTR(buf.as_mut_ptr())) == ERROR_SUCCESS && alen > 1 {
            Some(String::from_utf16_lossy(&buf[..(alen - 1) as usize]))
        } else {
            None
        };
        let _ = CloseHandle(h);
        ProcInfo { exe, packaged_aumid }
    }
}

/// Is this a window the taskbar would show a button for?
fn is_app_window(hwnd: HWND, own_pid: u32) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let app_window = ex & WS_EX_APPWINDOW.0 != 0;
        if !app_window {
            if ex & WS_EX_TOOLWINDOW.0 != 0 || ex & WS_EX_NOACTIVATE.0 != 0 {
                return false;
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return false;
            }
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok() && cloaked != 0 {
            return false;
        }
        if GetWindowTextLengthW(hwnd) == 0 {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        // Not Another Dock's own windows are part of the dock, except Settings: it's a window like
        // any app's, so it shows on the dock while open (the Windows taskbar may be hidden).
        if pid == own_pid && class_name(hwnd) != "HarborDockSettings" {
            return false;
        }
        true
    }
}

/// The desktop or the taskbar (clicking these means "no app in front").
pub fn is_desktop(hwnd: HWND) -> bool {
    matches!(class_name(hwnd).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Where a window really is on screen (without the invisible resize border), or None if
/// it is minimized, hidden or cloaked (e.g. on another virtual desktop).
pub fn visible_bounds(hwnd: HWND) -> Option<RECT> {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok() && cloaked != 0 {
            return None;
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            GetWindowRect(hwnd, &mut r).ok()?;
        }
        Some(r)
    }
}

/// For a Store app window hosted by ApplicationFrameHost, find the real app's process.
fn hosted_core_window_pid(frame: HWND, frame_pid: u32) -> Option<u32> {
    struct Ctx {
        frame_pid: u32,
        found: Option<u32>,
    }
    unsafe extern "system" fn cb(child: HWND, lp: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(child, Some(&mut pid)) };
        if pid != ctx.frame_pid && class_name(child) == "Windows.UI.Core.CoreWindow" {
            ctx.found = Some(pid);
            return FALSE;
        }
        TRUE
    }
    let mut ctx = Ctx { frame_pid, found: None };
    unsafe {
        let _ = EnumChildWindows(frame, Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.found
}

impl WindowScanner {
    /// Lists app windows, topmost first.
    pub fn scan(&mut self) -> Vec<WinInfo> {
        // One scan serves every dock refreshing for the same change.
        thread_local! {
            static LAST: std::cell::RefCell<Option<(std::time::Instant, Vec<WinInfo>)>> = const { std::cell::RefCell::new(None) };
        }
        if let Some(wins) = LAST.with(|l| l.borrow().as_ref().filter(|(t, _)| t.elapsed().as_millis() < 60).map(|(_, w)| w.clone())) {
            return wins;
        }
        let wins = self.scan_now();
        LAST.with(|l| *l.borrow_mut() = Some((std::time::Instant::now(), wins.clone())));
        wins
    }

    fn scan_now(&mut self) -> Vec<WinInfo> {
        let mut hwnds: Vec<HWND> = Vec::new();
        unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
            unsafe { (*(lp.0 as *mut Vec<HWND>)).push(hwnd) };
            TRUE
        }
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&mut hwnds as *mut _ as isize));
        }
        let own_pid = std::process::id();
        let mut seen_pids = Vec::new();
        let mut out = Vec::new();
        for hwnd in hwnds {
            if !is_app_window(hwnd, own_pid) {
                continue;
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            let mut info = self.proc_cached(pid);
            seen_pids.push(pid);
            if info.exe.to_lowercase().ends_with("\\applicationframehost.exe") {
                if let Some(app_pid) = hosted_core_window_pid(hwnd, pid) {
                    info = self.proc_cached(app_pid);
                    seen_pids.push(app_pid);
                }
            }
            if !app_window_class(&info.exe, &class_name(hwnd)) {
                continue;
            }
            let prop_aumid = window_aumid(hwnd);
            let packaged = info.packaged_aumid.is_some();
            let aumid_raw = info.packaged_aumid.clone().or(prop_aumid);
            out.push(WinInfo {
                hwnd,
                exe: info.exe.to_lowercase(),
                aumid: aumid_raw.as_ref().map(|s| s.to_lowercase()),
                packaged,
                aumid_raw,
                exe_raw: info.exe.clone(),
            });
        }
        self.procs.retain(|pid, _| seen_pids.contains(pid));
        out
    }

    fn proc_cached(&mut self, pid: u32) -> ProcInfo {
        self.procs.entry(pid).or_insert_with(|| process_info(pid)).clone()
    }
}

/// A program that comes with Windows, by its full path in the system folder (System32): never
/// looked up by name, which could find a same-named program in the current folder first.
pub fn system_program(name: &str) -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let dir = if n > 0 && n < buf.len() { String::from_utf16_lossy(&buf[..n]) } else { r"C:\Windows\System32".to_string() };
    format!(r"{dir}\{name}")
}

/// Opens a program, file or link. On a thread of its own: Windows can take a while to start
/// some apps (Steam…) and handles messages meanwhile, which the dock, busy waiting, would miss
/// (it then thought the mouse was still on it).
pub fn launch(path: &str, args: &str) {
    use crate::diagnostics::{self, Operation, Outcome};
    let explorer = std::path::Path::new(path).file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("explorer.exe"));
    let activity = diagnostics::begin_activity(if explorer { Operation::ExplorerLaunch } else { Operation::AppLaunch });
    let (path, args) = (path.to_string(), args.to_string());
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let file = HSTRING::from(path.as_str());
        let params = HSTRING::from(args.as_str());
        let params_ptr = if args.is_empty() { PCWSTR::null() } else { PCWSTR(params.as_ptr()) };
        let result = ShellExecuteW(HWND::default(), w!("open"), &file, params_ptr, PCWSTR::null(), SW_SHOWNORMAL).0 as usize;
        diagnostics::finish_activity(activity, if result > 32 { Outcome::Succeeded } else { Outcome::WindowsError(result as u32) });
        if com {
            CoUninitialize();
        }
    });
}

/// Brings to the front a window of the app `id`: a program's file name ("Spotify.exe") or a
/// Store app's ID, as Windows' media controls name apps. False if it has none open.
pub fn focus_app(id: &str) -> bool {
    let id = id.to_lowercase();
    let found = WindowScanner::default().scan().into_iter().find(|w| {
        w.aumid.as_deref() == Some(id.as_str()) || std::path::Path::new(&w.exe).file_name().is_some_and(|f| f.to_string_lossy() == id)
    });
    match found {
        Some(w) => {
            activate(w.hwnd);
            true
        }
        None => false,
    }
}

pub fn activate(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    focus(hwnd);
}

/// Brings a window to the front (without restoring it).
fn focus(hwnd: HWND) {
    unsafe {
        if !SetForegroundWindow(hwnd).as_bool() {
            // Windows sometimes refuses focus changes; a no-op Alt press lifts that lock.
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let inputs = [
                INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_MENU, ..Default::default() } } },
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_MENU, dwFlags: KEYEVENTF_KEYUP, ..Default::default() } },
                },
            ];
            SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

pub fn minimize(engine: &std::rc::Rc<crate::gfx::Engine>, hwnd: HWND) {
    // The minimize effect's cover goes up first, so there's no frame without the window.
    // (None: the effect minimizes it itself, once its cover is on the screen.)
    let cover = crate::minanim::before_minimize(engine, hwnd);
    if cover != Some(false) {
        crate::minanim::quiet_windows_animation();
    }
    let Some(shown) = cover else { return };
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    crate::minanim::after_minimize(hwnd, shown);
}

pub fn close(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// True if the window in front covers the whole monitor (a game, video, presentation...).
/// A short-lived helper window rather than an app's own: a menu, a hidden or see-through
/// window apps bring to the front to open their tray menus, a tool popup. `strict` also counts
/// any always-on-top popup without a title bar (menus drawn by apps such as Discord and Steam).
pub fn is_transient(h: HWND, strict: bool) -> bool {
    unsafe {
        if h.is_invalid() || !IsWindowVisible(h).as_bool() {
            return true;
        }
        if class_name(h) == "#32768" {
            return true;
        }
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) != 0 {
            return true;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok() && cloaked != 0 {
            return true;
        }
        if ex & WS_EX_LAYERED.0 != 0 {
            let mut alpha = 255u8;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut flags)).is_ok() && flags.0 & LWA_ALPHA.0 != 0 && alpha < 16 {
                return true;
            }
        }
        strict && style & WS_POPUP.0 != 0 && style & WS_CAPTION.0 != WS_CAPTION.0 && ex & WS_EX_TOPMOST.0 != 0
    }
}

pub fn foreground_is_fullscreen(monitor: RECT) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let cls = class_name(fg);
        if cls == "Progman" || cls == "WorkerW" || cls == "Shell_TrayWnd" {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
        // Tray apps (Discord, Steam...) bring a hidden or see-through helper window to the front
        // to open their menus: that's not a full-screen game or video.
        let _ = ex;
        if is_transient(fg, false) {
            return false;
        }
        let borderless = style & WS_CAPTION.0 != WS_CAPTION.0;
        borderless && r.left <= monitor.left && r.top <= monitor.top && r.right >= monitor.right && r.bottom >= monitor.bottom
    }
}

// Icons, as top-down, premultiplied BGRA pixels.
thread_local! {
    /// Icons already read, by (path, size): asking the shell again is slow, and the dock
    /// rebuilds itself after each settings change.
    static ICONS: std::cell::RefCell<HashMap<(String, i32), Option<(Vec<u8>, u32, u32)>>> = std::cell::RefCell::new(HashMap::new());
}

pub fn load_icon(path: &str, size: i32) -> Option<(Vec<u8>, u32, u32)> {
    let key = (path.to_lowercase(), size);
    if let Some(hit) = ICONS.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let icon = load_icon_now(path, size);
    ICONS.with(|c| {
        let mut c = c.borrow_mut();
        // At most 96 icons and 24 MiB of pixels.
        let bytes: usize = c.values().flatten().map(|(p, _, _)| p.len()).sum();
        if c.len() > 96 || bytes > 24 << 20 {
            c.clear();
        }
        c.insert(key, icon.clone());
    });
    icon
}

pub(crate) fn load_icon_now(path: &str, size: i32) -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let hbmp = factory
            .GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)
            .or_else(|_| factory.GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY))
            .ok()?;
        let result = bitmap_pixels(hbmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        result
    }
}

unsafe fn bitmap_pixels(hbmp: HBITMAP) -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(hbmp.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth as u32, bm.bmHeight.unsigned_abs());
        if w == 0 || h == 0 {
            return None;
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // negative = top-down rows
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let hdc = GetDC(HWND::default());
        let lines = GetDIBits(hdc, hbmp, 0, h, Some(px.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(HWND::default(), hdc);
        if lines == 0 {
            return None;
        }
        // Icons without any alpha are fully opaque.
        if px.chunks_exact(4).all(|p| p[3] == 0) {
            px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        }
        // Shell bitmaps are normally premultiplied; if any colour exceeds its alpha, they aren't.
        let straight = px.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
        if straight {
            for p in px.chunks_exact_mut(4) {
                let a = p[3] as u32;
                for c in &mut p[..3] {
                    *c = ((*c as u32 * a + 127) / 255) as u8;
                }
            }
        }
        Some((px, w, h))
    }
}

/// True when a window belongs to a program running as administrator while the dock isn't:
/// Windows then blocks the dock from restoring, minimizing or closing it.
pub fn is_admin_window(hwnd: HWND) -> bool {
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe fn elevated(process: windows::Win32::Foundation::HANDLE) -> Option<bool> {
        unsafe {
            let mut token = windows::Win32::Foundation::HANDLE::default();
            OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
            let mut e = TOKEN_ELEVATION::default();
            let mut len = 0u32;
            let ok = GetTokenInformation(token, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut len).is_ok();
            let _ = windows::Win32::Foundation::CloseHandle(token);
            ok.then_some(e.TokenIsElevated != 0)
        }
    }
    unsafe {
        if elevated(GetCurrentProcess()).unwrap_or(false) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        // Not allowed to look at its token: it runs above the dock.
        let admin = elevated(p).unwrap_or(true);
        let _ = windows::Win32::Foundation::CloseHandle(p);
        admin
    }
}

/// The main windows of a program, by its path: top-level, not owned by another window, with a
/// title bar and a title, not a tool window, and at least 300 × 200. `visible`: only shown
/// ones, else only hidden ones (an app closed to the tray keeps its window, hidden).
pub fn main_windows(exe: &str, visible: bool) -> Vec<HWND> {
    struct Find {
        exe: String,
        visible: bool,
        found: Vec<(i64, HWND)>,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            let f = &mut *(l.0 as *mut Find);
            if IsWindowVisible(h).as_bool() != f.visible || GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return TRUE;
            }
            let style = GetWindowLongW(h, GWL_STYLE) as u32;
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            if style & WS_CAPTION.0 != WS_CAPTION.0 || ex & WS_EX_TOOLWINDOW.0 != 0 || GetWindowTextLengthW(h) == 0 {
                return TRUE;
            }
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let (w, hh) = ((r.right - r.left) as i64, (r.bottom - r.top) as i64);
            if w < 300 || hh < 200 {
                return TRUE;
            }
            if window_exe(h).eq_ignore_ascii_case(&f.exe) {
                f.found.push((w * hh, h));
            }
            TRUE
        }
    }
    let mut f = Find { exe: exe.to_string(), visible, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut Find as isize));
    }
    // Biggest first.
    f.found.sort_by(|a, b| b.0.cmp(&a.0));
    f.found.into_iter().map(|(_, h)| h).collect()
}

/// Shows an app that's running with its window hidden (closed to the tray). True if it had one.
pub fn show_hidden(exe: &str) -> bool {
    let Some(&h) = main_windows(exe, false).first() else { return false };
    unsafe {
        // Asynchronously (a hung app mustn't hang the dock), restored if it was minimized,
        // and brought forward.
        let _ = ShowWindowAsync(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
    }
    focus(h);
    true
}

/// Whether a program (by path) is running at all.
pub fn is_running(exe: &str) -> bool {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(name) {
                    found = true;
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Whether a process has any window showing at all (a window, a menu, a pop-up).
pub fn shows_anything(pid: u32) -> bool {
    struct Find {
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        unsafe {
            let f = &mut *(l.0 as *mut Find);
            let mut p = 0u32;
            GetWindowThreadProcessId(h, Some(&mut p));
            if p == f.pid && IsWindowVisible(h).as_bool() {
                let mut r = RECT::default();
                let _ = GetWindowRect(h, &mut r);
                if r.right - r.left > 4 && r.bottom - r.top > 4 {
                    f.found = true;
                    return FALSE;
                }
            }
            TRUE
        }
    }
    let mut f = Find { pid, found: false };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut f as *mut Find as isize));
    }
    f.found
}
