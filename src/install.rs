//! HarborDock.exe installs itself: run from anywhere else (Downloads, say), it offers to put
//! itself in the user's own apps folder (no admin needed), list itself in Settings > Apps so it
//! can be uninstalled there, and start from there. A newer download updates it the same way.
//! "HarborDock.exe --uninstall" (what Settings > Apps runs) takes it all away again.

use crate::install_ui::{self, Choice, Job, Kind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Posted to a running copy's controller window: quit (to be updated or uninstalled).
pub const WM_APP_QUIT: u32 = WM_APP + 26;

const UNINSTALL_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\HarborDock");

/// Where it's installed: %LOCALAPPDATA%\Programs\Not Another Dock.
fn install_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("Harbor Dock"))
}

fn installed_exe() -> Option<PathBuf> {
    install_dir().map(|d| d.join("HarborDock.exe"))
}

/// The new copy, while it's being put in place (one name per installer).
fn staged_exe(target: &Path) -> PathBuf {
    target.with_extension(format!("exe.{}.new", std::process::id()))
}

fn is_staged(name: &str) -> bool {
    // Exactly "HarborDock.exe.<number>.new", as `staged_exe` names them.
    let n = name.to_lowercase();
    n.strip_prefix("harbordock.exe.")
        .and_then(|r| r.strip_suffix(".new"))
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
}

/// One install, update or uninstall at a time: waits for any other to finish. Held until this
/// program ends.
fn one_at_a_time() {
    unsafe {
        if let Ok(m) = CreateMutexW(None, false, w!("HarborDock.Installer")) {
            // Abandoned (the other one ended mid-way) is fine too.
            let _ = WaitForSingleObject(m, 120_000);
        }
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).display().to_string().to_lowercase();
    norm(a) == norm(b)
}

/// Copies the user chose to just run, without installing (one path per line).
fn declined_list() -> PathBuf {
    crate::config::config_dir().join("run-without-installing.txt")
}

fn declined(exe: &Path) -> bool {
    std::fs::read_to_string(declined_list()).is_ok_and(|s| s.lines().any(|l| same_path(Path::new(l.trim()), exe)))
}

fn remember_declined(exe: &Path) {
    let _ = std::fs::create_dir_all(crate::config::config_dir());
    crate::tray::append_capped(&declined_list(), &exe.display().to_string(), true);
}

fn ask(text: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(HWND::default(), &HSTRING::from(text), w!("Not Another Dock"), flags | MB_SETFOREGROUND) }
}

/// Runs first, before anything else starts. Installs, updates or uninstalls when that's what's
/// wanted. True if this copy should go on to run the dock.
pub fn handle_start() -> bool {
    if std::env::args().any(|a| a.eq_ignore_ascii_case("--uninstall")) {
        uninstall();
        return false;
    }
    let (Ok(me), Some(target)) = (std::env::current_exe(), installed_exe()) else { return true };
    if std::env::args().any(|a| a.eq_ignore_ascii_case("--update")) {
        // A downloaded update putting itself in place (see `update`).
        crate::update::run_update(&me, &target);
        return false;
    }
    if same_path(&me, &target) {
        // The installed copy: keep its entry in Settings > Apps current (its version, say).
        write_uninstall_entry(&target);
        // An update downloaded last time and not put in yet: now, before the dock starts (only
        // when no copy runs: "--settings" to a running dock isn't a restart).
        let skip = std::env::args().any(|a| a.eq_ignore_ascii_case("--skip-update"));
        if !skip && !dock_running() && crate::update::switch_at_start() {
            return false;
        }
        return true;
    }
    if cfg!(debug_assertions) || declined(&me) {
        return true;
    }
    let kind = if target.exists() { Kind::Update } else { Kind::Install };
    let (from, to) = (me.clone(), target.clone());
    let job: Job = Box::new(move |_| {
        one_at_a_time();
        install(&from, &to).map_err(|e| e.to_string())
    });
    let choice = install_ui::run(kind, job).unwrap_or_else(|| offer_plainly(&me, &target, kind));
    match choice {
        Choice::Done => {
            let args: Vec<String> = std::env::args().skip(1).collect();
            if std::process::Command::new(&target).args(args).spawn().is_err() {
                ask("Not Another Dock was installed, but couldn't be started. Start it from the Start menu.", MB_OK | MB_ICONWARNING);
            }
            false
        }
        Choice::JustRun => {
            remember_declined(&me);
            true
        }
        Choice::Cancel | Choice::Failed => false,
    }
}

/// The offer with plain message boxes, for when the installer's window can't be shown.
fn offer_plainly(me: &Path, target: &Path, kind: Kind) -> Choice {
    let version = env!("CARGO_PKG_VERSION");
    let text = if kind == Kind::Update {
        format!(
            "Update the installed Not Another Dock to version {version}?\n\n\
             Yes: update it and start it\nNo: just run this copy, without installing\nCancel: do nothing"
        )
    } else {
        format!(
            "Install Not Another Dock {version}?\n\n\
             It goes in your own apps folder (no admin needed), shows up in Start, and can be \
             uninstalled from Settings > Apps.\n\n\
             Yes: install it and start it\nNo: just run this copy, without installing\nCancel: do nothing"
        )
    };
    match ask(&text, MB_YESNOCANCEL | MB_ICONQUESTION) {
        IDYES => match {
            one_at_a_time();
            install(me, target)
        } {
            Ok(()) => Choice::Done,
            Err(e) => {
                ask(&format!("Not Another Dock couldn't be installed:\n{e}"), MB_OK | MB_ICONWARNING);
                Choice::Failed
            }
        },
        IDNO => Choice::JustRun,
        _ => Choice::Cancel,
    }
}

/// Is this program the installed copy?
pub(crate) fn is_installed_copy() -> bool {
    match (std::env::current_exe(), installed_exe()) {
        (Ok(me), Some(target)) => same_path(&me, &target),
        _ => false,
    }
}

fn dock_running() -> bool {
    unsafe { FindWindowW(w!("HarborDockController"), None).is_ok_and(|h| !h.is_invalid()) }
}

/// Installs or updates without asking (an update downloaded by `update`).
pub(crate) fn install_quietly(me: &Path, target: &Path) -> std::io::Result<()> {
    one_at_a_time();
    install(me, target)
}

fn install(me: &Path, target: &Path) -> std::io::Result<()> {
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Copied beside the old one first, while it still runs, then swapped in whole: a copy that
    // fails or is cut short leaves the old one working.
    let staged = staged_exe(target);
    if let Err(e) = std::fs::copy(me, &staged) {
        let _ = std::fs::remove_file(&staged);
        return Err(e);
    }
    let Ok(was_running) = stop_running() else {
        let _ = std::fs::remove_file(&staged);
        return Err(std::io::Error::other(STILL_RUNNING));
    };
    // The old copy may take a moment to let go of its file.
    let mut tries = 0;
    loop {
        match std::fs::rename(&staged, target) {
            Ok(()) => break,
            Err(e) if tries >= 20 => {
                let _ = std::fs::remove_file(&staged);
                // Not left without a dock: the copy that was running starts again.
                if let Some(was) = was_running.filter(|p| p.is_file()) {
                    let _ = std::process::Command::new(was).spawn();
                }
                return Err(e);
            }
            Err(_) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }
    write_uninstall_entry(target);
    // Starting with Windows and the Start menu entry move to the installed copy when it starts
    // (see `dock::register_app`).
    Ok(())
}

const STILL_RUNNING: &str = "Not Another Dock is still running and couldn't be closed. Quit it (right-click the dock > Quit), then try again.";

/// Asks a running Not Another Dock to quit, and waits for it (ending it if it doesn't). Ok once no
/// other copy is running, with the program of the one it stopped, if any.
fn stop_running() -> std::result::Result<Option<PathBuf>, ()> {
    unsafe {
        let Ok(ctl) = FindWindowW(w!("HarborDockController"), None) else { return Ok(None) };
        if ctl.is_invalid() {
            return Ok(None);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(ctl, Some(&mut pid));
        if pid == 0 || pid == GetCurrentProcessId() {
            return Ok(None);
        }
        let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            crate::health::log("installer: can't reach the running copy");
            return Err(());
        };
        let program = process_path(process);
        // Any copy from now on knows this message, whatever its file is called.
        let _ = PostMessageW(ctl, WM_APP_QUIT, WPARAM(0), LPARAM(0));
        let mut stopped = WaitForSingleObject(process, 6000) == WAIT_OBJECT_0;
        if stopped {
            crate::health::log("installer: the running copy quit");
        } else if program.as_deref().is_some_and(is_dock_executable) {
            // An older copy, from before the message: end it. Only ever Not Another Dock's own
            // program, never some other one with a window of that name.
            crate::health::log("installer: the running copy didn't quit: ending it");
            let _ = TerminateProcess(process, 0);
            stopped = WaitForSingleObject(process, 3000) == WAIT_OBJECT_0;
            // It had no chance to bring the taskbar back: do it now, in case the new copy
            // doesn't start.
            crate::taskbar::ensure_visible();
        } else {
            crate::health::log("installer: the running program didn't quit and isn't named Not Another Dock: leaving it");
        }
        let _ = CloseHandle(process);
        if stopped { Ok(program) } else { Err(()) }
    }
}

/// The program file a process runs.
fn process_path(process: HANDLE) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()? };
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

/// Recognizes the new portable download and the older executable names.
fn is_dock_executable(program: &Path) -> bool {
    program.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.eq_ignore_ascii_case("NotAnotherDock.exe") || name.to_lowercase().contains("harbor")
    })
}

fn set_sz(key: HKEY, name: &str, value: &str) {
    let data = crate::apps::wide(value);
    unsafe {
        let _ = RegSetValueExW(key, &HSTRING::from(name), 0, REG_SZ, Some(std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2)));
    }
}

fn set_dword(key: HKEY, name: &str, value: u32) {
    unsafe {
        let _ = RegSetValueExW(key, &HSTRING::from(name), 0, REG_DWORD, Some(&value.to_le_bytes()));
    }
}

/// The entry in Settings > Apps (for this user only).
fn write_uninstall_entry(exe: &Path) {
    let exe_s = exe.display().to_string();
    let dir = exe.parent().map(|d| d.display().to_string()).unwrap_or_default();
    let size_kb = std::fs::metadata(exe).map(|m| (m.len() / 1024) as u32).unwrap_or(0);
    unsafe {
        let mut key = HKEY::default();
        if RegCreateKeyExW(HKEY_CURRENT_USER, UNINSTALL_KEY, 0, None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None) != ERROR_SUCCESS {
            return;
        }
        set_sz(key, "DisplayName", "Not Another Dock");
        set_sz(key, "DisplayVersion", env!("CARGO_PKG_VERSION"));
        set_sz(key, "Publisher", "Sagitit");
        set_sz(key, "DisplayIcon", &format!("{exe_s},0"));
        set_sz(key, "InstallLocation", &dir);
        set_sz(key, "UninstallString", &format!("\"{exe_s}\" --uninstall"));
        set_sz(key, "URLInfoAbout", "https://github.com/Sagitit/not-another-dock");
        set_dword(key, "NoModify", 1);
        set_dword(key, "NoRepair", 1);
        set_dword(key, "EstimatedSize", size_kb);
        let _ = RegCloseKey(key);
    }
}

fn uninstall() {
    // The installed program, if it's this very copy: deleted once it has ended.
    let later: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let for_job = later.clone();
    let job: Job = Box::new(move |delete_settings| {
        let exe = uninstall_work(delete_settings)?;
        if let Ok(mut l) = for_job.lock() {
            *l = exe;
        }
        Ok(())
    });
    let choice = install_ui::run(Kind::Uninstall, job).unwrap_or_else(|| uninstall_plainly(&later));
    let exe = later.lock().ok().and_then(|mut l| l.take());
    if let (Choice::Done, Some(exe)) = (choice, exe) {
        delete_after_exit(&exe);
    }
}

/// The uninstall with plain message boxes, for when the installer's window can't be shown.
fn uninstall_plainly(later: &Arc<Mutex<Option<PathBuf>>>) -> Choice {
    if ask("Uninstall Not Another Dock?", MB_YESNO | MB_ICONQUESTION) != IDYES {
        return Choice::Cancel;
    }
    let delete_settings = ask("Also delete your Not Another Dock settings?", MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES;
    match uninstall_work(delete_settings) {
        Ok(exe) => {
            if let Ok(mut l) = later.lock() {
                *l = exe;
            }
            ask("Not Another Dock was uninstalled.", MB_OK | MB_ICONINFORMATION);
            Choice::Done
        }
        Err(e) => {
            ask(&format!("Not Another Dock couldn't be uninstalled:\n{e}"), MB_OK | MB_ICONWARNING);
            Choice::Failed
        }
    }
}

/// Takes Not Another Dock away. Some(the program) if it's this very copy, still to be deleted.
fn uninstall_work(delete_settings: bool) -> std::result::Result<Option<PathBuf>, String> {
    one_at_a_time();
    // Starting with Windows first, while the dock still runs: the service (if it was chosen)
    // needs the Windows prompt, and if that's turned down, everything stays as it is (the dock
    // too), to try again.
    if !crate::startup::remove_all() {
        return Err("Not Another Dock starts with Windows as a service, and that couldn't be taken away (the Windows prompt was turned down?). Nothing was uninstalled: try again and choose Yes in the prompt.".into());
    }
    if stop_running().is_err() {
        return Err(STILL_RUNNING.into());
    }
    // Then its files: if they can't go, it stays listed in Settings > Apps to try again.
    let delete_later = remove_files().map_err(|e| e.to_string())?;
    // Whatever the running copy didn't put back on its way out.
    crate::taskbar::ensure_visible();
    crate::update::forget();
    if let Some(programs) = crate::dock::start_menu_directory() {
        for name in [crate::dock::START_MENU_SHORTCUT, crate::dock::LEGACY_START_MENU_SHORTCUT] {
            let _ = std::fs::remove_file(programs.join(name));
        }
    }
    // The Settings > Apps entry goes once the program has (see `delete_after_exit`, if it's
    // this copy).
    if delete_later.is_none() {
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, UNINSTALL_KEY);
        }
    }
    if delete_settings {
        let _ = std::fs::remove_dir_all(crate::config::config_dir());
        let _ = std::fs::remove_dir_all(std::env::temp_dir().join("HarborDock"));
    }
    Ok(delete_later)
}

/// This program is the installed copy, which can't delete itself while running: it goes a
/// moment after it ends (right after this), and then the folder, only if that leaves it empty,
/// and then its Settings > Apps entry, only if the program really went. The paths reach cmd as
/// variables, which it puts in as they are.
fn delete_after_exit(exe: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let started = std::process::Command::new("cmd.exe")
        .raw_arg(concat!(
            r#"/D /C ping 127.0.0.1 -n 4 >nul & del /F /Q /A:-D "%HD_EXE%" & rmdir "%HD_DIR%" & "#,
            r#"if not exist "%HD_EXE%" %SystemRoot%\System32\reg.exe delete "#,
            r#""HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\HarborDock" /f >nul"#
        ))
        .env("HD_EXE", exe)
        .env("HD_DIR", &dir)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    if started.is_err() {
        ask("Not Another Dock's program couldn't be removed. Uninstall it again from Settings > Apps.", MB_OK | MB_ICONWARNING);
    }
}

/// Deletes the installed files: only Not Another Dock's own, and the folder only if that leaves it
/// empty. Some(the program) if it's this very copy, which has to go once it has ended.
fn remove_files() -> std::io::Result<Option<PathBuf>> {
    let Some(exe) = installed_exe() else { return Ok(None) };
    // Copies an update left half-way.
    if let Some(entries) = exe.parent().and_then(|d| std::fs::read_dir(d).ok()) {
        for e in entries.flatten() {
            if is_staged(&e.file_name().to_string_lossy()) && e.file_type().is_ok_and(|t| t.is_file()) {
                std::fs::remove_file(e.path())?;
            }
        }
    }
    if !exe.is_file() {
        return Ok(None);
    }
    if std::env::current_exe().is_ok_and(|me| same_path(&me, &exe)) {
        return Ok(Some(exe));
    }
    std::fs::remove_file(&exe)?;
    if let Some(dir) = exe.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(None)
}
