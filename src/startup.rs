//! How Harbor Dock starts with Windows. Three ways:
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
//! for Explorer's taskbar to be there before it shows: Harbor Dock has a tray window of its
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
/// The service's list (for all users): value name = the user's SID, data = their Harbor Dock.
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

/// Whether Harbor Dock starts with Windows (in any way).
pub fn enabled() -> bool {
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
}

/// Turns starting with Windows on or off, the chosen way.
pub fn set(on: bool) {
    change(on, mode());
}

/// Picks the way of starting (it applies at once if starting with Windows is on).
pub fn set_mode(m: &str) {
    if MODES.iter().any(|x| x.0 == m) {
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
        crate::health::log(&format!("startup: {} {want} (was {}{was}): {}", if on { "on," } else { "off," }, if was_on { "on, " } else { "off, " }, if ok { "done" } else { "not done" }));
        if ok {
            set_run_entry(on && want == "normal");
            set_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn"), admin_after as u32);
        } else {
            // As it was.
            set_sz(HKEY_CURRENT_USER, OWN_KEY, w!("StartMode"), &was);
        }
        if let Ok(mut p) = PENDING.lock() {
            *p = None;
        }
        notify();
        if !ok {
            unsafe {
                MessageBoxW(
                    None,
                    w!("Harbor Dock's way of starting wasn't changed.\n\nStarting early or as a service needs your OK in the Windows prompt (an administrator's, on some PCs)."),
                    w!("Harbor Dock"),
                    MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
                );
            }
        }
    });
}

/// Sets up `target` ("early", "service" or "off") and takes away `was` if it was set up. Without
/// a prompt where Windows allows it.
fn apply_admin(target: &str, was: &str, was_set_up: bool) -> bool {
    let Some(sid) = current_sid() else { return false };
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
    let service_involved = target == "service" || (was_set_up && was == "service");
    if !service_involved {
        // Only the early task: Windows may let us do that ourselves.
        let ok = if target == "early" { task_install(&sid, &exe) } else { task_remove(&sid) };
        if ok {
            return true;
        }
    }
    run_elevated(&format!("--startup-admin {target} {sid} \"{exe}\""))
}

/// Takes away every way of starting (uninstalling). Waits for it.
pub fn remove_all() {
    set_run_entry(false);
    if get_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn")) == 1 {
        let was = stored_mode();
        if apply_admin("off", &was, true) {
            set_dword(HKEY_CURRENT_USER, OWN_KEY, w!("StartOn"), 0);
        }
    }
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

/// A task that starts Harbor Dock (`exe`) when the user `sid` signs in.
fn task_install(sid: &str, exe: &str) -> bool {
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Author>Harbor Dock</Author><Description>Starts Harbor Dock as soon as you sign in, before your other startup apps.</Description></RegistrationInfo>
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

/// Takes the task away. True if it's gone (or wasn't there).
fn task_remove(sid: &str) -> bool {
    let name = task_name(sid);
    if !schtasks(&["/Query", "/TN", &name]) {
        return true;
    }
    schtasks(&["/Delete", "/TN", &name, "/F"])
}

// ---------------------------------------------------------------------- running as administrator

/// Runs this program again as administrator with `params` (Windows asks first), and waits.
/// True if it did its job.
fn run_elevated(params: &str) -> bool {
    use windows::Win32::UI::Shell::*;
    let Ok(exe) = std::env::current_exe() else { return false };
    let file = wide(&exe.display().to_string());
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
        let _ = WaitForSingleObject(info.hProcess, 120_000);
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
    // Whatever was set up for this user goes first; then the new way, if any.
    // (Not the service when it's wanted again: Windows can refuse to make a service again right
    // after taking it away.)
    let mut ok = task_remove(sid);
    if target != "service" {
        ok &= service::remove_user(sid);
    }
    match target.as_str() {
        "early" => ok &= task_install(sid, exe),
        "service" => ok &= service::add_user(sid, exe),
        _ => {}
    }
    Some(if ok { 0 } else { 1 })
}

// ---------------------------------------------------------------------- at sign-in

/// Started at sign-in: waits (up to a minute) for Explorer's taskbar, so the dock comes up with
/// it and Explorer isn't confused by Harbor Dock's own tray window.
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

    /// The service's own copy of the program, where only administrators can change it.
    fn service_exe() -> PathBuf {
        let pf = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        pf.join("Harbor Dock").join("HarborDockService.exe")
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
            // Signed in already, right after Windows started (signing in by itself, say): the
            // sign-in may have come before the service was running.
            if windows::Win32::System::SystemInformation::GetTickCount64() < 180_000 {
                let mut list: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
                let mut count = 0u32;
                if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut list, &mut count).is_ok() {
                    for s in std::slice::from_raw_parts(list, count as usize) {
                        if s.State == WTSActive {
                            launch(s.SessionId);
                        }
                    }
                    WTSFreeMemory(list as *mut _);
                }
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

    /// Starts Harbor Dock for whoever signed in to `session`, as them, if they chose this way.
    fn launch(session: u32) {
        unsafe {
            let mut token = HANDLE::default();
            if WTSQueryUserToken(session, &mut token).is_err() {
                return;
            }
            let exe = token_sid(token).and_then(|sid| get_sz(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(wide(&sid).as_ptr())));
            if let Some(exe) = exe.filter(|e| Path::new(e).is_file()) {
                let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
                let have_env = windows::Win32::System::Environment::CreateEnvironmentBlock(&mut env, token, false).is_ok();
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
                    if have_env { Some(env as *const _) } else { None },
                    dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
                    &si,
                    &mut pi,
                );
                if ok.is_ok() {
                    let _ = CloseHandle(pi.hThread);
                    let _ = CloseHandle(pi.hProcess);
                }
                if have_env {
                    let _ = windows::Win32::System::Environment::DestroyEnvironmentBlock(env);
                }
            }
            let _ = CloseHandle(token);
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

    /// Starts Harbor Dock (`exe`) when the user `sid` signs in, setting up the service if needed.
    pub fn add_user(sid: &str, exe: &str) -> bool {
        unsafe {
            if !set_sz(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(wide(sid).as_ptr()), exe) {
                return false;
            }
            let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS) else { return false };
            let existing = OpenServiceW(scm, SERVICE_NAME, SERVICE_ALL_ACCESS).ok();
            if let Some(s) = existing {
                stop_and_wait(s);
            }
            // The service's own copy of this program (a fresh one each time).
            let target = service_exe();
            let _ = std::fs::create_dir_all(target.parent().unwrap_or(Path::new(".")));
            let Ok(me) = std::env::current_exe() else { return false };
            let mut copied = false;
            for _ in 0..20 {
                if std::fs::copy(&me, &target).is_ok() {
                    copied = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            if !copied && !target.is_file() {
                return false;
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
                        w!("Harbor Dock Starter"),
                    );
                    s
                }
                None => match CreateServiceW(
                    scm,
                    SERVICE_NAME,
                    w!("Harbor Dock Starter"),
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
            let mut text = wide("Starts Harbor Dock the moment you sign in, before your other apps. Turn it off in Harbor Dock's Settings.");
            let desc = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(text.as_mut_ptr()) };
            let _ = ChangeServiceConfig2W(svc, SERVICE_CONFIG_DESCRIPTION, Some(&desc as *const _ as *const _));
            let started = StartServiceW(svc, None).is_ok();
            let _ = CloseServiceHandle(svc);
            let _ = CloseServiceHandle(scm);
            started
        }
    }

    /// Stops starting Harbor Dock for `sid`; the service goes once nobody uses it.
    pub fn remove_user(sid: &str) -> bool {
        unsafe {
            let name = wide(sid);
            if get_sz(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(name.as_ptr())).is_some()
                && RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY, PCWSTR(name.as_ptr())) != ERROR_SUCCESS
            {
                return false;
            }
            if users_left() > 0 {
                return true;
            }
            let Ok(scm) = OpenSCManagerW(None, None, SC_MANAGER_ALL_ACCESS) else { return !service_exe().exists() };
            if let Ok(s) = OpenServiceW(scm, SERVICE_NAME, SERVICE_ALL_ACCESS) {
                stop_and_wait(s);
                let _ = DeleteService(s);
                let _ = CloseServiceHandle(s);
            }
            let _ = CloseServiceHandle(scm);
            let target = service_exe();
            for _ in 0..20 {
                if !target.exists() || std::fs::remove_file(&target).is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            if let Some(dir) = target.parent() {
                let _ = std::fs::remove_dir(dir);
            }
            let _ = RegDeleteKeyW(HKEY_LOCAL_MACHINE, SERVICE_USERS_KEY);
            true
        }
    }
}
