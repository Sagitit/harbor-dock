//! Keeps an eye on the dock's drawing, and puts it right when Windows breaks it.
//!
//! Windows can pull the graphics out from under an app: a display driver that resets, the
//! desktop's compositor (DWM) restarting, or the shell hiding ("cloaking") a window and never
//! showing it again. The dock then runs on with nothing on screen. A fresh start brings it back,
//! so when one of these is seen the dock restarts itself (at most once every few minutes).
//!
//! Each of these, and each start, is noted in `harbor-dock.log` in the dock's temp folder
//! (%TEMP%\HarborDock), so a dock that went wrong can be looked into afterwards.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::*;
use windows::core::{Error, HRESULT};

/// How long after one self-restart another may happen.
const REPAIR_GAP_S: u64 = 10 * 60;

/// Drawing failures noted so far (only the first few are written down).
static DRAW_FAILS: AtomicU32 = AtomicU32::new(0);
/// Why a restart was asked for, until it happens.
static WANTED: Mutex<Option<String>> = Mutex::new(None);
/// The desktop compositor's processes when last looked.
static DWM: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// The dock's own temp folder (not the settings folder: the dock reloads its settings on
/// every change there).
fn dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("HarborDock");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn log_path() -> std::path::PathBuf {
    dir().join("harbor-dock.log")
}

/// Adds a line, with the date and time, to the dock's log.
pub fn log(line: &str) {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    let at = format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    crate::tray::append_capped(&log_path(), &format!("{at}  {line}"), true);
}

/// The graphics device is gone (a driver reset, or the graphics card removed): everything
/// drawn with it is lost, and nothing more can be drawn with it.
pub fn device_lost(e: &Error) -> bool {
    const D2DERR_RECREATE_TARGET: HRESULT = HRESULT(0x8899000Cu32 as i32);
    const DXGI_ERROR_DEVICE_HUNG: HRESULT = HRESULT(0x887A0006u32 as i32);
    const DXGI_ERROR_DEVICE_REMOVED: HRESULT = HRESULT(0x887A0005u32 as i32);
    const DXGI_ERROR_DEVICE_RESET: HRESULT = HRESULT(0x887A0007u32 as i32);
    const DXGI_ERROR_DRIVER_INTERNAL_ERROR: HRESULT = HRESULT(0x887A0020u32 as i32);
    [D2DERR_RECREATE_TARGET, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR].contains(&e.code())
}

/// Drawing onto a surface couldn't start. Notes it, and asks for a restart when the graphics
/// device is gone.
pub fn draw_failed(e: &Error) {
    crate::diagnostics::record_operation(crate::diagnostics::Operation::Graphics, crate::diagnostics::Outcome::WindowsError(e.code().0 as u32));
    let n = DRAW_FAILS.fetch_add(1, Ordering::Relaxed);
    if n < 10 || n % 1000 == 0 {
        log(&format!("drawing failed ({}): {}", n + 1, e.message()));
    }
    if device_lost(e) {
        want_repair(&format!("graphics device lost while drawing ({:#010x})", e.code().0 as u32));
    }
}

/// Asks for the dock to restart itself (the controller does it: see `take_wanted`).
pub fn want_repair(reason: &str) {
    if let Ok(mut w) = WANTED.lock() {
        if w.is_none() {
            crate::diagnostics::record_operation(crate::diagnostics::Operation::Graphics, crate::diagnostics::Outcome::RecoveryNeeded);
            log(&format!("trouble: {reason}"));
            *w = Some(reason.to_string());
        }
    }
}

/// The reason a restart was asked for, if one was (and it's taken: asked once).
pub fn take_wanted() -> Option<String> {
    WANTED.lock().ok().and_then(|mut w| w.take())
}

/// Whether the dock may restart itself now: not within a few minutes of the last time (also
/// across starts), so something that keeps breaking can't make it restart over and over.
/// Allowing it counts as the restart.
pub fn may_repair() -> bool {
    let stamp = dir().join("last-repair");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let last = std::fs::read_to_string(&stamp).ok().and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0);
    if now >= last && now - last < REPAIR_GAP_S {
        log("not restarting: already restarted a few minutes ago");
        return false;
    }
    // Only once the time is saved: otherwise nothing would hold the next restart back.
    let saved = std::fs::write(&stamp, now.to_string()).is_ok()
        && std::fs::read_to_string(&stamp).ok().and_then(|s| s.trim().parse::<u64>().ok()) == Some(now);
    if !saved {
        log("not restarting: couldn't save the time of this restart");
    }
    saved
}

/// The desktop compositor's processes (dwm.exe) for this sign-in session, sorted (another
/// user's session has its own, which comes and goes as they sign in and out).
fn dwm_processes() -> Vec<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    let mut found = Vec::new();
    unsafe {
        let mut mine = 0u32;
        if ProcessIdToSessionId(GetCurrentProcessId(), &mut mine).is_err() {
            return found;
        }
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            let mut session = u32::MAX;
            if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case("dwm.exe")
                && ProcessIdToSessionId(e.th32ProcessID, &mut session).is_ok()
                && session == mine
            {
                found.push(e.th32ProcessID);
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    found.sort_unstable();
    found
}

/// True if a desktop compositor seen before has gone (it restarted) since the last look.
/// The first look only remembers what's there.
pub fn dwm_restarted() -> bool {
    let now = dwm_processes();
    if now.is_empty() {
        // Couldn't look: keep what was seen before.
        return false;
    }
    let Ok(mut seen) = DWM.lock() else { return false };
    let gone = !seen.is_empty() && seen.iter().any(|p| !now.contains(p));
    *seen = now;
    gone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_lost_graphics_device_asks_for_a_restart() {
        let removed = Error::from(HRESULT(0x887A0005u32 as i32));
        let recreate = Error::from(HRESULT(0x8899000Cu32 as i32));
        let bad_size = Error::from(windows::Win32::Foundation::E_INVALIDARG);
        assert!(device_lost(&removed));
        assert!(device_lost(&recreate));
        assert!(!device_lost(&bad_size));
    }
}
