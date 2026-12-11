//! Not Another Dock's own icon in the notification area ("system tray"): click or right-click it
//! for the dock's own menu, the one a right-click on the dock shows.

use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// The icon's number among Not Another Dock's tray icons (it has only this one).
pub const UID: u32 = 1;

fn data(owner: HWND, msg: u32) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: owner,
        uID: UID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
        uCallbackMessage: msg,
        ..Default::default()
    };
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        // The app's own icon (resource 1, see build.rs), at the tray's size.
        let (cx, cy) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        if let Ok(h) = LoadImageW(HINSTANCE(instance.0), PCWSTR(1 as _), IMAGE_ICON, cx, cy, LR_DEFAULTCOLOR) {
            nid.hIcon = HICON(h.0);
        }
    }
    let tip: Vec<u16> = "Not Another Dock".encode_utf16().collect();
    nid.szTip[..tip.len()].copy_from_slice(&tip);
    nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    nid
}

/// Puts the icon in the tray (again, after Explorer restarts). `msg` comes back to `owner`
/// on clicks: see `on_message`.
pub fn add(owner: HWND, msg: u32) {
    let nid = data(owner, msg);
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

pub fn remove(owner: HWND) {
    let nid = NOTIFYICONDATAW { cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32, hWnd: owner, uID: UID, ..Default::default() };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// Whether the icon's message (its `lp`) is a click, a right-click, or Enter / Space on it.
pub fn clicked(lp: LPARAM) -> bool {
    let event = (lp.0 as u32) & 0xFFFF;
    event == NIN_SELECT || event == NIN_SELECT | NINF_KEY || event == WM_CONTEXTMENU
}
