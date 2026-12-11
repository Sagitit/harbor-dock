//! How Not Another Dock starts with Windows. Three ways:
//!
//! - "normal": the usual list of startup apps. Windows starts it along with the others, often
//!   a few seconds after you sign in.
//! - "early": a Task Scheduler task at sign-in. It skips the startup apps' wait and starts at
//!   normal priority (tasks start at low priority unless told otherwise).
//! - "service": a small Windows service, always running, that starts the dock in your session
//!   the moment you sign in, before anything else.
//!
//! The last two may need an administrator's OK (the Windows prompt) to set up and to take away.
//! That's done by a second copy of the program, started with `--startup-admin`.
//!
//! However it was started, a dock started at sign-in (`--autostart`) waits, already loaded,
//! for Explorer's taskbar to be there before it shows: Not Another Dock has a tray window of its
//! own, and Explorer mustn't mistake it for its own taskbar.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Posted to the controller window when the way of starting changed (or failed to): Settings and
/// setup show it again.
pub const WM_APP_STARTUP_CHANGED: u32 = WM_APP + 28;

/// The ways to start: setting, name in Settings, short name (setup), what it does.
pub const MODES: [(&str, &str, &str, &str); 3] = [
    ("normal", "Normal", "Normal", "Starts with your other startup apps"),
    ("early", "Early (before other apps)", "Early", "Starts before your other startup apps, without their wait"),
    ("service", "Service (first of all)", "Service", "A small Windows service starts it the moment you sign in, before anything else"),
];

/// The argument a dock started at sign-in gets.
pub const AUTOSTART_ARG: &str = "--autostart";

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("HarborDock");
/// Ours (per user): `StartMode` (the chosen way) and `StartOn` (1: the early or service way is set up).
const OWN_KEY: PCWSTR = w!("Software\\HarborDock");
/// The service's list (for all users): value name = the user's SID, data = their Not Another Dock.
const SERVICE_USERS_KEY: PCWSTR = w!("SOFTWARE\\HarborDock\\StartFor");
const SERVICE_NAME: PCWSTR = w!("HarborDock");

/// A change being made in the background (on, way), shown meanwhile as if done.
static PENDING: Mutex<Option<(bool, String)>> = Mutex::new(None);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn get_sz(root: HKEY, key: PCWSTR, name: PCWSTR) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        if RegGetValueW(root, key, name, RRF_RT_REG_SZ, None, None, Some(&mut size)) != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u16; (size as usize / 2).max(1)];
        if RegGetValueW(root, key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn set_sz(root: HKEY, key: PCWSTR, name: PCWSTR, value: &str) -> bool {
    let data = wide(value);
    unsafe { RegSetKeyValueW(root, key, name, REG_SZ.0, Some(data.as_ptr() as *const _), (data.len() * 2) as u32) == ERROR_SUCCESS }
}

fn get_dword(root: HKEY, key: PCWSTR, name: PCWSTR) -> u32 {
    let mut v = 0u32;
    let mut size = 4u32;
    unsafe {
        let _ = RegGetValueW(root, key, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as *mut _), Some(&mut size));
    }
    v
}

fn set_dword(root: HKEY, key: PCWSTR, name: PCWSTR, v: u32) {
    unsafe {
        let _ = RegSetKeyValueW(root, key, name, REG_DWORD.0, Some(&v as *const _ as *const _), 4);
    }
}

// ---------------------------------------------------------------------- what's chosen

/// Whether Not Another Dock starts with Windows (in any way).
pub fn enabled() -> bool {
    if cfg!(feature = "store") {
        return false;
    }
    if let Some((on, _)) = PENDING.lock().ok().and_then(|p| p.clone()) {
        return on;
    }
    run_entry() || get_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn")) == 1
}

/// The chosen way of starting ("normal", "early" or "service"), also while it's off.
pub fn mode() -> String {
    if let Some((_, m)) = PENDING.lock().ok().and_then(|p| p.clone()) {
        return m;
    }
    stored_mode()
}

fn stored_mode() -> String {
    let m = get_sz(HKEY_CURRENT_USER, OWN_KEY, w!("StartMode")).unwrap_or_default();
    if MODES.iter().any(|x| x.0 == m) { m } else { "normal".into() }
}

fn run_entry() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS }
}

fn set_run_entry(on: bool) {
    unsafe {
        if on {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            set_sz(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, &format!("\"{exe}\" {AUTOSTART_ARG}"));
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE);
        }
    }
}

/// Keeps the start entry pointing at this copy of the program (it may have moved).
pub fn refresh() {
    if run_entry() {
        set_run_entry(true);
    }
    if get_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn")) == 1 && stored_mode() == "early" {
        // The early task too (in the background: it runs Task Scheduler's tool), as a change of
        // its own, so a change from Settings meanwhile waits for it instead of being undone.
        std::thread::spawn(|| {
            {
                let mut p = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                if p.is_some() || get_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn")) != 1 || stored_mode() != "early" {
                    return;
                }
                *p = Some((true, "early".into()));
            }
            if let (Some(sid), Ok(exe)) = (current_sid(), std::env::current_exe()) {
                task_install(&sid, &exe.display().to_string());
            }
            if let Ok(mut p) = PENDING.lock() {
                *p = None;
            }
            notify();
        });
    }
}

/// Turns starting with Windows on or off, the chosen way.
pub fn set(on: bool) {
    if cfg!(feature = "store") {
        return;
    }
    change(on, mode());
}

/// Picks the way of starting (it applies at once if starting with Windows is on).
pub fn set_mode(m: &str) {
    if !cfg!(feature = "store") && MODES.iter().any(|x| x.0 == m) {
        change(enabled(), m.to_string());
    }
}

fn change(on: bool, want: String) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if pending.is_some() {
        // Still busy with the last change (a Windows prompt is open, say).
        return;
    }
    let (was_on, was) = (run_entry() || get_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn")) == 1, stored_mode());
    if on == was_on && want == was {
        // Already so (picked again): nothing to do, and no Windows prompt for nothing.
        drop(pending);
        notify();
        return;
    }
    if on && want == "service" && !crate::install::is_installed_copy() {
        // The service runs with Windows' own rights and is copied from this program: only from
        // the installed copy, in the user's own folder that nobody else can change, never from
        // wherever a copy happens to be run.
        drop(pending);
        notify();
        std::thread::spawn(|| unsafe {
            MessageBoxW(
                None,
                w!("To start as a service, install Not Another Dock first, then choose Service in Settings."),
                w!("Not Another Dock"),
                MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
            );
        });
        return;
    }
    set_sz(HKEY_CURRENT_USER, OWN_KEY, w!("StartMode"), &want);
    let admin_before = was_on && was != "normal";
    let admin_after = on && want != "normal";
    if !admin_before && !admin_after {
        set_run_entry(on);
        drop(pending);
        notify();
        return;
    }
    *pending = Some((on, want.clone()));
    drop(pending);
    notify();
    std::thread::spawn(move || {
        let target = if admin_after { want.as_str() } else { "off" };
        let ok = apply_admin(target, was.as_str(), admin_before);
        // Whatever happened, show how it really is now (a half-done change may have taken the
        // old way away).
        let actual = admin_actual();
        let mut fell_back = false;
        match actual {
            Some(m) => {
                set_sz(HKEY_CURRENT_USER, OWN_KEY, w!("StartMode"), m);
                set_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn"), 1);
                set_run_entry(false);
            }
            None => {
                set_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn"), 0);
                if ok {
                    set_run_entry(on && want == "normal");
                } else if on {
                    // It should start with Windows: the normal way, then, for now.
                    set_run_entry(true);
                    set_sz(HKEY_CURRENT_USER, OWN_KEY, w!("StartMode"), "normal");
                    fell_back = true;
                } else {
                    set_run_entry(false);
                    set_sz(HKEY_CURRENT_USER, OWN_KEY, w!("StartMode"), &was);
                }
            }
        }
        crate::health::log(&format!(
            "startup: {} {want} (was {}{was}): {}, now {}",
            if on { "on," } else { "off," },
            if was_on { "on, " } else { "off, " },
            if ok { "done" } else { "not done" },
            actual.unwrap_or(if run_entry() { "normal" } else { "off" })
        ));
        if let Ok(mut p) = PENDING.lock() {
            *p = None;
        }
        notify();
        if !ok {
            let text = if fell_back {
                w!("Not Another Dock couldn't be set to start that way, so it will start the normal way for now.\n\nStarting as a service needs your OK in the Windows prompt (an administrator's, on some PCs).")
            } else {
                w!("Not Another Dock's way of starting wasn't changed.\n\nStarting as a service, or stopping it, needs your OK in the Windows prompt (an administrator's, on some PCs).")
            };
            unsafe {
                MessageBoxW(None, text, w!("Not Another Dock"), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND);
            }
        }
    });
}

/// The early or service way, if one is really set up for this user now.
fn admin_actual() -> Option<&'static str> {
    let sid = current_sid()?;
    if service::registered(&sid) {
        Some("service")
    } else if task_exists(&sid) {
        Some("early")
    } else {
        None
    }
}

/// Sets up `target` ("early", "service" or "off") and takes away `was` if it was set up. Only
/// the service needs an administrator (the Windows prompt); the early task is made by this
/// copy itself, never by the administrator one (which mustn't read files others can change).
fn apply_admin(target: &str, was: &str, was_set_up: bool) -> bool {
    let Some(sid) = current_sid() else { return false };
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    if target == "service" {
        // (It takes the early task away too.)
        return run_admin("service", &sid, &exe);
    }
    let service_set_up = (was_set_up && was == "service") || service::registered(&sid) || service::user_listed(&sid);
    if service_set_up && !run_admin("off", &sid, &exe) {
        return false;
    }
    if target == "early" { task_install(&sid, &exe) } else { task_remove(&sid) }
}

/// Takes away every way of starting (uninstalling). Waits for it. False if the service (or the
/// task) is still there: the Windows prompt was turned down, say.
pub fn remove_all() -> bool {
    let mut ok = true;
    let listed = current_sid().is_some_and(|sid| service::user_listed(&sid));
    if let Some(was) = admin_actual().or(listed.then_some("service")) {
        ok = apply_admin("off", was, true);
    }
    // Both: the administrator copy's own word (a service it couldn't take away is no longer
    // listed for this user, so looking alone wouldn't see it), and a look.
    let gone = ok && admin_actual().is_none();
    if gone {
        // (Only now: if the service stays, so does everything else.)
        set_run_entry(false);
        set_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn"), 0);
    }
    gone
}

fn notify() {
    unsafe {
        if let Ok(ctl) = FindWindowW(w!("HarborDockController"), None) {
            let _ = PostMessageW(ctl, WM_APP_STARTUP_CHANGED, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------------------------------------------------------------------- users

/// The user a token belongs to, as text ("S-1-5-21-…").
fn token_sid(token: HANDLE) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        GetTokenInformation(token, TokenUser, Some(buf.as_mut_ptr() as *mut _), size, &mut size).ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        windows::Win32::Security::Authorization::ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let s = text.to_string().ok();
        let _ = LocalFree(HLOCAL(text.0 as *mut _));
        s
    }
}

fn current_sid() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let sid = token_sid(token);
        let _ = CloseHandle(token);
        sid
    }
}

fn valid_sid(s: &str) -> bool {
    s.starts_with("S-1-") && s.len() < 200 && s.chars().all(|c| c.is_ascii_digit() || c == '-' || c == 'S')
}

// ---------------------------------------------------------------------- the early task

fn task_name(sid: &str) -> String {
    format!("\\Harbor Dock\\Start Harbor Dock ({sid})")
}

fn schtasks(args: &[&str]) -> bool {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    std::process::Command::new(sys.join(r"System32\schtasks.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// A task that starts Not Another Dock (`exe`) when the user `sid` signs in.
fn task_install(sid: &str, exe: &str) -> bool {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Author>Not Another Dock</Author><Description>Starts Not Another Dock as soon as you sign in, before your other startup apps.</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{sid}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{sid}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>false</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><Arguments>{AUTOSTART_ARG}</Arguments></Exec></Actions>
</Task>
"#,
        xml_escape(exe)
    );
    let path = std::env::temp_dir().join(format!("harbor-dock-task-{}.xml", std::process::id()));
    // UTF-16 with its byte-order mark, as the task file says.
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(|c| c.to_le_bytes()));
    if std::fs::write(&path, bytes).is_err() {
        return false;
    }
    let name = task_name(sid);
    let ok = schtasks(&["/Create", "/TN", &name, "/XML", &path.display().to_string(), "/F"]);
    let _ = std::fs::remove_file(&path);
    ok
}

fn task_exists(sid: &str) -> bool {
    schtasks(&["/Query", "/TN", &task_name(sid)])
}

/// Takes the task away. True if it's gone (or wasn't there).
fn task_remove(sid: &str) -> bool {
    if !task_exists(sid) {
        return true;
    }
    schtasks(&["/Delete", "/TN", &task_name(sid), "/F"])
}

// ---------------------------------------------------------------------- running as administrator

/// Does `target` ("service" or "off") for the user `sid` as administrator (Windows asks first),
/// and waits. True if it did its job.
///
/// Never by running this program from where it is: that folder is the user's own, so anything
/// put next to it (a DLL Windows would load) would run as administrator too. Instead Windows'
/// own Command Prompt (from System32, without the user's AutoRun) copies it into Program Files,
/// where only administrators can change things, runs that copy, and deletes it after.
fn run_admin(target: &str, sid: &str, exe: &str) -> bool {
    let (Some(dir), Ok(me), Some(sys)) = (service::service_dir(), std::env::current_exe(), system_dir()) else { return false };
    if target == "service" && !crate::install::is_installed_copy() {
        return false;
    }
    let me = me.display().to_string();
    let d = dir.display().to_string();
    // A name of its own per try (two at once mustn't share one).
    let setup = dir.join(format!("HarborDockSetup-{}.exe", std::process::id())).display().to_string();
    // (Nothing cmd would read as more than a path.)
    if [&me, &d, exe, sid].iter().any(|s| s.contains(['"', '%', '^', '\r', '\n'])) {
        return false;
    }
    let chain = format!(
        "(if not exist \"{d}\\\" mkdir \"{d}\") & copy /y /b \"{me}\" \"{setup}\" >nul && \"{setup}\" --startup-admin {target} {sid} \"{exe}\" && (del /f \"{setup}\" & rmdir \"{d}\" 2>nul & exit 0) || (del /f \"{setup}\" 2>nul & rmdir \"{d}\" 2>nul & exit 1)"
    );
    run_elevated(&sys.join("cmd.exe"), &format!("/d /v:off /s /c \"{chain}\""))
}

/// Windows' System32 folder, as Windows reports it (not from the environment).
fn system_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) } as usize;
    (n > 0 && n < buf.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

/// Runs `file` with `params` as administrator (Windows asks first), and waits. True if it
/// ended well.
fn run_elevated(file: &Path, params: &str) -> bool {
    use windows::Win32::UI::Shell::*;
    let file = wide(&file.display().to_string());
    let params = wide(params);
    unsafe {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if ShellExecuteExW(&mut info).is_err() || info.hProcess.is_invalid() {
            return false;
        }
        let _ = WaitForSingleObject(info.hProcess, 180_000);
        let mut code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut code);
        let _ = CloseHandle(info.hProcess);
        code == 0
    }
}

/// Handles this start if it's one of the special ones (the administrator helper, the service).
/// Some(exit code) if so: the program should end then.
pub fn handle_start() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a.eq_ignore_ascii_case("--service")) {
        service::run();
        return Some(0);
    }
    let i = args.iter().position(|a| a.eq_ignore_ascii_case("--startup-admin"))?;
    let (Some(target), Some(sid), Some(exe)) = (args.get(i + 1), args.get(i + 2), args.get(i + 3)) else { return Some(2) };
    if !valid_sid(sid) || !Path::new(exe).is_file() {
        return Some(2);
    }
    // Only ever the copy in Program Files (see `run_admin`).
    let lower = |p: Option<&Path>| p.map(|p| p.display().to_string().to_lowercase());
    let me = std::env::current_exe().ok();
    let dir = service::service_dir();
    if lower(me.as_deref().and_then(Path::parent)).is_none() || lower(me.as_deref().and_then(Path::parent)) != lower(dir.as_deref()) {
        return Some(2);
    }
    // One change at a time, whoever's it is (another user may be changing theirs). Not at all
    // if it can't wait its turn.
    let Ok(lock) = (unsafe { CreateMutexW(None, false, w!("Global\\HarborDockStartupAdmin")) }) else { return Some(1) };
    let got = unsafe { WaitForSingleObject(lock, 120_000) };
    if got != WAIT_OBJECT_0 && got != WAIT_ABANDONED {
        unsafe {
            let _ = CloseHandle(lock);
        }
        return Some(1);
    }
    // The early task goes (it's only ever made by the user's own copy, not here). Then the
    // service: set up, or this user taken off it. (Not taken away and made again when it's
    // wanted: Windows can refuse to make a service right after taking it away.)
    let mut ok = task_remove(sid);
    ok &= match target.as_str() {
        "service" => service::add_user(sid, exe),
        "off" => service::remove_user(sid),
        _ => false,
    };
    unsafe {
        let _ = ReleaseMutex(lock);
        let _ = CloseHandle(lock);
    }
    Some(if ok { 0 } else { 1 })
}

// ---------------------------------------------------------------------- at sign-in

/// Started at sign-in: waits (up to a minute) for Explorer's taskbar, so the dock comes up with
/// it and Explorer isn't confused by Not Another Dock's own tray window.
pub fn wait_for_shell() {
    if !std::env::args().any(|a| a.eq_ignore_ascii_case(AUTOSTART_ARG)) {
        return;
    }
    let start = std::time::Instant::now();
    unsafe {
        while start.elapsed().as_secs() < 60 {
            if FindWindowW(w!("Shell_TrayWnd"), None).is_ok_and(|h| !h.is_invalid()) && !GetShellWindow().is_invalid() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

// ---------------------------------------------------------------------- the service

mod service {
    use super::*;
    use windows::Win32::System::RemoteDesktop::*;
    use windows::Win32::System::Services::*;

    static STATUS: AtomicIsize = AtomicIsize::new(0);
    static STOP: AtomicIsize = AtomicIsize::new(0);

    /// The service's own copy of the program, in Program Files, where only administrators can
    /// change it. Asked of Windows itself, not taken from the environment (a user can set that).
    fn service_exe() -> Option<PathBuf> {
        Some(service_dir()?.join("HarborDockService.exe"))
    }

    /// Program Files\Not Another Dock.
    pub fn service_dir() -> Option<PathBuf> {
        Some(known_folder(&windows::Win32::UI::Shell::FOLDERID_ProgramFiles, HANDLE::default())?.join("Harbor Dock"))
    }

    /// A folder as Windows has it (for the user of `token`, or this program's).
    fn known_folder(id: &GUID, token: HANDLE) -> Option<PathBuf> {
        use windows::Win32::UI::Shell::*;
        unsafe {
            let p = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), token).ok()?;
            let s = p.to_string().ok();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            s.map(PathBuf::from)
        }
    }

    /// Whether the service's list has `sid` (whether or not the service itself is there).
    pub fn user_listed(sid: &str) -> bool {
        get_sz(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(wide(sid).as_ptr())).is_some()
    }

    /// Whether the service is there and starts the dock for `sid`. (Anyone may ask.)
    pub fn registered(sid: &str) -> bool {
        unsafe {
            if get_sz(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(wide(sid).as_ptr())).is_none() {
                return false;
            }
            let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else { return false };
            let found = OpenServiceW(scm, SERVICE_NAME, SERVICE_QUERY_STATUS).map(|s| {
                let _ = CloseServiceHandle(s);
            });
            let _ = CloseServiceHandle(scm);
            found.is_ok()
        }
    }

    pub fn run() {
        let mut name = wide("HarborDock");
        let table = [
            SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) },
            SERVICE_TABLE_ENTRYW::default(),
        ];
        unsafe {
            let _ = StartServiceCtrlDispatcherW(table.as_ptr());
        }
    }

    fn report(state: SERVICE_STATUS_CURRENT_STATE) {
        let accept = if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE } else { 0 };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: accept,
            dwWin32ExitCode: 0,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: if state == SERVICE_RUNNING || state == SERVICE_STOPPED { 0 } else { 3000 },
        };
        unsafe {
            let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(STATUS.load(Ordering::Relaxed) as *mut _), &status);
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        unsafe {
            let Ok(h) = RegisterServiceCtrlHandlerExW(SERVICE_NAME, Some(handler), None) else { return };
            STATUS.store(h.0 as isize, Ordering::Relaxed);
            let Ok(stop) = CreateEventW(None, true, false, None) else {
                report(SERVICE_STOPPED);
                return;
            };
            STOP.store(stop.0 as isize, Ordering::Relaxed);
            report(SERVICE_RUNNING);
            // Signed in already (the sign-in may have come before the service was running):
            // start it for them too. Where it's running already, the new copy just ends.
            let mut list: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
            let mut count = 0u32;
            if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut list, &mut count).is_ok() {
                for s in std::slice::from_raw_parts(list, count as usize) {
                    if s.State == WTSActive {
                        let id = s.SessionId;
                        std::thread::spawn(move || launch(id));
                    }
                }
                WTSFreeMemory(list as *mut _);
            }
            let _ = WaitForSingleObject(stop, INFINITE);
            report(SERVICE_STOPPED);
        }
    }

    unsafe extern "system" fn handler(control: u32, event: u32, data: *mut core::ffi::c_void, _ctx: *mut core::ffi::c_void) -> u32 {
        /// A user signed in (`WTS_SESSION_LOGON`).
        const SESSION_LOGON: u32 = 5;
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                report(SERVICE_STOP_PENDING);
                unsafe {
                    let _ = SetEvent(HANDLE(STOP.load(Ordering::Relaxed) as *mut _));
                }
                NO_ERROR.0
            }
            SERVICE_CONTROL_SESSIONCHANGE => {
                if event == SESSION_LOGON && !data.is_null() {
                    let session = unsafe { (*(data as *const WTSSESSION_NOTIFICATION)).dwSessionId };
                    std::thread::spawn(move || launch(session));
                }
                NO_ERROR.0
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
            _ => ERROR_CALL_NOT_IMPLEMENTED.0,
        }
    }

    /// Starts Not Another Dock for whoever signed in to `session`, as them, if they chose this way.
    /// Tries for a little while: right at sign-in, Windows may not be ready to start things yet.
    fn launch(session: u32) {
        for _ in 0..10 {
            match launch_once(session) {
                Some(true) => return,
                Some(false) => std::thread::sleep(std::time::Duration::from_secs(2)),
                // Not for this user.
                None => return,
            }
        }
    }

    /// Where `token`'s user has Not Another Dock, if they chose this way: installed (in their Local
    /// AppData, as the installer puts it), else where it was when they chose it (run without
    /// installing). Err to try again (not ready yet), Ok(None) if they didn't choose it.
    fn user_exe(token: HANDLE, sid: &str) -> Result<Option<String>> {
        let Some(recorded) = get_sz(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(wide(sid).as_ptr())) else { return Ok(None) };
        let installed = known_folder(&windows::Win32::UI::Shell::FOLDERID_LocalAppData, token).map(|l| l.join(r"Programs\Harbor Dock\HarborDock.exe"));
        if let Some(installed) = installed.filter(|p| p.is_file()) {
            return Ok(Some(installed.display().to_string()));
        }
        if Path::new(&recorded).is_file() {
            return Ok(Some(recorded));
        }
        // Neither there (yet: a profile on another drive may come a moment later).
        Err(Error::from(E_FAIL))
    }

    /// Some(true) if started, Some(false) to try again, None if it's not for this user.
    fn launch_once(session: u32) -> Option<bool> {
        unsafe {
            let mut token = HANDLE::default();
            if WTSQueryUserToken(session, &mut token).is_err() {
                return Some(false);
            }
            let result = (|| {
                let Some(sid) = token_sid(token) else { return Some(false) };
                let exe = match user_exe(token, &sid) {
                    Ok(Some(e)) => e,
                    Ok(None) => return None,
                    Err(_) => return Some(false),
                };
                // Always with the user's own environment (never the service's: the dock finds
                // its settings through it).
                let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
                if windows::Win32::System::Environment::CreateEnvironmentBlock(&mut env, token, false).is_err() {
                    return Some(false);
                }
                let mut desktop = wide("winsta0\\default");
                let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
                let mut pi = PROCESS_INFORMATION::default();
                let app = wide(&exe);
                let mut cmd = wide(&format!("\"{exe}\" {AUTOSTART_ARG}"));
                let dir = Path::new(&exe).parent().map(|d| wide(&d.display().to_string()));
                let ok = CreateProcessAsUserW(
                    token,
                    PCWSTR(app.as_ptr()),
                    PWSTR(cmd.as_mut_ptr()),
                    None,
                    None,
                    false,
                    CREATE_UNICODE_ENVIRONMENT,
                    Some(env as *const _),
                    dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                    &si,
                    &mut pi,
                );
                if ok.is_ok() {
                    let _ = CloseHandle(pi.hThread);
                    let _ = CloseHandle(pi.hProcess);
                }
                let _ = windows::Win32::System::Environment::DestroyEnvironmentBlock(env);
                Some(ok.is_ok())
            })();
            let _ = CloseHandle(token);
            result
        }
    }

    // -------------------------------------------------------------- setting up (as administrator)

    fn users_left() -> u32 {
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, 0, KEY_READ, &mut key) != ERROR_SUCCESS {
                return 0;
            }
            let mut values = 0u32;
            let _ = RegQueryInfoKeyW(key, PWSTR::null(), None, None, None, None, None, Some(&mut values), None, None, None, None);
            let _ = RegCloseKey(key);
            values
        }
    }

    fn stop_and_wait(svc: SC_HANDLE) {
        unsafe {
            let mut st = SERVICE_STATUS::default();
            let _ = ControlService(svc, SERVICE_CONTROL_STOP, &mut st);
            for _ in 0..50 {
                if QueryServiceStatus(svc, &mut st).is_err() || st.dwCurrentState == SERVICE_STOPPED {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }

    /// Starts Not Another Dock (`exe`) when the user `sid` signs in, setting up the service if needed.
    /// If that doesn't work out, it's as it was: this user not on it (unless they were), and the
    /// service running again for anyone else on it.
    pub fn add_user(sid: &str, exe: &str) -> bool {
        let was_listed = user_listed(sid);
        if !set_sz(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(wide(sid).as_ptr()), exe) {
            return false;
        }
        let ok = set_up(exe);
        if !ok {
            if !was_listed {
                let _ = remove_user(sid);
            }
            if users_left() > 0 {
                start_again();
            }
        }
        ok
    }

    /// Starts the service if it's there and stopped (best effort).
    fn start_again() {
        unsafe {
            let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_CONNECT) else { return };
            if let Ok(s) = OpenServiceW(scm, SERVICE_NAME, SERVICE_START) {
                let _ = StartServiceW(s, None);
                let _ = CloseServiceHandle(s);
            }
            let _ = CloseServiceHandle(scm);
        }
    }

    /// Puts the service's copy in place and sets up and starts the service. True if it runs.
    fn set_up(_exe: &str) -> bool {
        unsafe {
            let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS) else { return false };
            let existing = OpenServiceW(scm, SERVICE_NAME, SERVICE_ALL_ACCESS).ok();
            if let Some(s) = existing {
                stop_and_wait(s);
            }
            // The service's own copy of this program (a fresh one each time). Never through a
            // link or junction: the folder and the file must really be in Program Files.
            let fail = |scm: SC_HANDLE, s: Option<SC_HANDLE>| {
                if let Some(s) = s {
                    let _ = CloseServiceHandle(s);
                }
                let _ = CloseServiceHandle(scm);
                false
            };
            let (Some(target), Ok(me)) = (service_exe(), std::env::current_exe()) else { return fail(scm, existing) };
            let dir = target.parent().unwrap_or(Path::new(".")).to_path_buf();
            let _ = std::fs::create_dir_all(&dir);
            let linked = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
            if linked(&dir) || linked(&target) || !dir.is_dir() {
                return fail(scm, existing);
            }
            let mut copied = false;
            for _ in 0..20 {
                if std::fs::copy(&me, &target).is_ok() {
                    copied = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            if !copied {
                return fail(scm, existing);
            }
            let bin = wide(&format!("\"{}\" --service", target.display()));
            let svc = match existing {
                Some(s) => {
                    let _ = ChangeServiceConfigW(
                        s,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR(bin.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        w!("Not Another Dock Starter"),
                    );
                    s
                }
                None => match CreateServiceW(
                    scm,
                    SERVICE_NAME,
                    w!("Not Another Dock Starter"),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(bin.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                ) {
                    Ok(s) => s,
                    Err(_) => {
                        let _ = CloseServiceHandle(scm);
                        return false;
                    }
                },
            };
            let mut text = wide("Starts Not Another Dock the moment you sign in, before your other apps. Turn it off in Not Another Dock's Settings.");
            let desc = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(text.as_mut_ptr()) };
            let _ = ChangeServiceConfig2W(svc, SERVICE_CONFIG_DESCRIPTION, Some(&desc as *const _ as *const _));
            let started = match StartServiceW(svc, None) {
                Ok(()) => true,
                Err(e) => e.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult(),
            };
            let _ = CloseServiceHandle(svc);
            let _ = CloseServiceHandle(scm);
            // (A service that won't run mustn't count as set up: the dock would then not start
            // at all. `add_user` puts it back as it was.)
            started
        }
    }

    /// Stops starting Not Another Dock for `sid`; the service goes once nobody uses it. The user
    /// comes off the list last, so if the service can't be taken away, they're still on it and
    /// a second try (uninstalling again, say) still sees it.
    pub fn remove_user(sid: &str) -> bool {
        unsafe {
            let name = wide(sid);
            let listed = user_listed(sid);
            let take_off = || !listed || RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(name.as_ptr())) == ERROR_SUCCESS;
            if users_left() > listed as u32 {
                // Others still use it.
                return take_off();
            }
            let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS) else { return false };
            let mut deleted = true;
            if let Ok(s) = OpenServiceW(scm, SERVICE_NAME, SERVICE_ALL_ACCESS) {
                stop_and_wait(s);
                if let Err(e) = DeleteService(s) {
                    // Already going (it goes once nothing has it open) is fine.
                    deleted = e.code() == ERROR_SERVICE_MARKED_FOR_DELETE.to_hresult();
                }
                let _ = CloseServiceHandle(s);
            }
            let _ = CloseServiceHandle(scm);
            if !deleted {
                return false;
            }
            if let Some(target) = service_exe() {
                let mut removed = !target.exists();
                for _ in 0..20 {
                    if removed || std::fs::remove_file(&target).is_ok() {
                        removed = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
                if !removed {
                    // Still in use: out of the way under a name of its own, gone at the next
                    // restart (the service already is). Not under its own name: a service set up
                    // again before the restart would lose its new copy.
                    use windows::Win32::Storage::FileSystem::*;
                    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
                    let old = target.with_extension(format!("exe.{stamp}.old"));
                    if std::fs::rename(&target, &old).is_ok() {
                        let _ = MoveFileExW(PCWSTR(wide(&old.display().to_string()).as_ptr()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
                    } else {
                        return false;
                    }
                }
                if let Some(dir) = target.parent() {
                    let _ = std::fs::remove_dir(dir);
                }
            }
            // Nobody's left on it: the list goes too.
            let off = take_off();
            let _ = RegDeleteKeyW(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY);
            off
        }
    }
}
