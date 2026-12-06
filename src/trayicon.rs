//! Harbor Dock's own icon in the notification area ("system tray"): click it to open Settings;
//! right-click it for a short menu (Settings, the set-up guide, Quit).

use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// The icon's number among Harbor Dock's tray icons (it has only this one).
pub const UID: u32 = 1;

const MENU_SETTINGS: usize = 1;
const MENU_SETUP: usize = 2;
const MENU_QUIT: usize = 3;

/// What a click on the icon asks for.
pub enum Action {
    Settings,
    Setup,
    Quit,
}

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
    let tip: Vec<u16> = "Harbor Dock: click for settings".encode_utf16().collect();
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

/// A click on the icon (its message's `wp` and `lp`): what to do, if anything.
pub fn on_message(owner: HWND, wp: WPARAM, lp: LPARAM) -> Option<Action> {
    let event = (lp.0 as u32) & 0xFFFF;
    match event {
        // A click, or Enter / Space on it.
        e if e == NIN_SELECT || e == NIN_SELECT | NINF_KEY => Some(Action::Settings),
        WM_CONTEXTMENU => {
            let (x, y) = ((wp.0 & 0xFFFF) as i16 as i32, ((wp.0 >> 16) & 0xFFFF) as i16 as i32);
            menu(owner, x, y)
        }
        _ => None,
    }
}

fn menu(owner: HWND, x: i32, y: i32) -> Option<Action> {
    unsafe {
        let m = CreatePopupMenu().ok()?;
        let _ = AppendMenuW(m, MF_STRING, MENU_SETTINGS, w!("Settings"));
        let _ = AppendMenuW(m, MF_STRING, MENU_SETUP, w!("Set-up guide"));
        let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(m, MF_STRING, MENU_QUIT, w!("Quit Harbor Dock"));
        let _ = SetMenuDefaultItem(m, MENU_SETTINGS as u32, 0);
        // So the menu closes when you click elsewhere.
        let _ = SetForegroundWindow(owner);
        let picked = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN, x, y, 0, owner, None);
        let _ = PostMessageW(owner, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(m);
        match picked.0 as usize {
            MENU_SETTINGS => Some(Action::Settings),
            MENU_SETUP => Some(Action::Setup),
            MENU_QUIT => Some(Action::Quit),
            _ => None,
        }
    }
}
