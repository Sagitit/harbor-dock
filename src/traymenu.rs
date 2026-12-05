//! Tray apps' right-click menus, shown in the dock's own glass style.
//!
//! An app draws its tray menu itself, in its own process, so the dock can't restyle it. What it
//! can do, for apps that use Windows' standard menus: when the app's menu appears, hide it,
//! read its items, close it, and show the same items in a glass menu. When you pick one, the
//! dock opens the app's menu again out of sight and chooses that item in it, so the app gets
//! the same command as if you had clicked it there.
//!
//! Apps that draw their menus some other way (their own windows, owner-drawn items) are left
//! alone: their menu shows as it always has.

use crate::gfx::Engine;
use crate::menu::Entry;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN, VK_RIGHT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Asks a menu window for its menu.
const MN_GETHMENU: u32 = 0x01E1;
/// Highlights an item of a menu window (by position).
const MN_SELECTITEM: u32 = 0x01E5;
/// How long after the click the app's menu may take to appear.
const WAIT: Duration = Duration::from_millis(2500);

/// What the dock is waiting for.
enum Stage {
    /// The app's menu, to read it.
    Read,
    /// The app's menu again, to choose `path` in it (a position at each level; `texts` are the
    /// items' text, to be sure the menu is still the same). `level` is how deep it has got.
    Choose { path: Vec<usize>, texts: Vec<String>, level: usize },
}

struct Pending {
    key: String,
    pid: u32,
    at: POINT,
    centre_x: i32,
    dock_top: i32,
    owner: HWND,
    engine: Rc<Engine>,
    since: Instant,
    stage: Stage,
}

/// One item of the app's menu, as read.
struct Item {
    text: String,
    enabled: bool,
    checked: bool,
    separator: bool,
    sub: Option<Vec<Item>>,
}

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static HOOK: RefCell<Option<HWINEVENTHOOK>> = const { RefCell::new(None) };
    /// The menu just read, waiting to be shown: its entries, and for each id the path and texts.
    static SWEEP_PID: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static READY: RefCell<Option<(Vec<Entry>, Vec<(Vec<usize>, Vec<String>)>)>> = const { RefCell::new(None) };
}

/// Notes what happened, when %TEMP%\harbor-tray.log exists (for testing).
fn log(s: &str) {
    use std::io::Write;
    let path = std::env::temp_dir().join("harbor-tray.log");
    if path.exists() {
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) {
            let _ = writeln!(f, "{s}");
        }
    }
}

/// A tray icon was right-clicked: ask its app for its menu, ready to show it as glass.
/// `at` is the icon's centre on screen; the glass menu goes above `dock_top`, centred on
/// `centre_x`. `owner` is the window it was clicked in (for its DPI).
pub fn right_click(engine: &Rc<Engine>, owner: HWND, key: &str, at: POINT, centre_x: i32, dock_top: i32) {
    ensure_hook();
    let pid = crate::tray::owner_pid(key);
    PENDING.with(|p| {
        *p.borrow_mut() = Some(Pending {
            key: key.to_string(),
            pid,
            at,
            centre_x,
            dock_top,
            owner,
            engine: engine.clone(),
            since: Instant::now(),
            stage: Stage::Read,
        })
    });
    log(&format!("right click {key} pid {pid}"));
    crate::tray::click(key, crate::tray::Click::Right, at);
}

fn ensure_hook() {
    HOOK.with(|h| {
        if h.borrow().is_none() {
            let hook = unsafe { SetWinEventHook(EVENT_SYSTEM_MENUPOPUPSTART, EVENT_SYSTEM_MENUPOPUPSTART, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT) };
            if !hook.is_invalid() {
                *h.borrow_mut() = Some(hook);
            }
        }
    });
}

/// Takes a menu window out of sight (it keeps working, so it can be read and driven).
fn hide(menu: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(menu, GWL_EXSTYLE);
        SetWindowLongPtrW(menu, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
        let _ = SetLayeredWindowAttributes(menu, COLORREF(0), 0, LWA_ALPHA);
        let _ = SetWindowPos(menu, None, -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Brings a hidden menu window back where it was.
fn unhide(menu: HWND, rect: RECT) {
    unsafe {
        let _ = SetLayeredWindowAttributes(menu, COLORREF(0), 255, LWA_ALPHA);
        let _ = SetWindowPos(menu, None, rect.left, rect.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn key(menu: HWND, vk: u16) {
    unsafe {
        let _ = PostMessageW(menu, WM_KEYDOWN, WPARAM(vk as usize), LPARAM(0));
    }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, _event: u32, hwnd: HWND, _obj: i32, _child: i32, _thread: u32, _time: u32) {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let wanted = PENDING.with(|p| p.borrow().as_ref().map(|p| (p.pid, p.since.elapsed() < WAIT)));
        let Some((want_pid, in_time)) = wanted else { return };
        if !in_time {
            PENDING.with(|p| p.borrow_mut().take());
            return;
        }
        if pid != want_pid {
            return;
        }
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        hide(hwnd);
        let hmenu = HMENU(SendMessageW(hwnd, MN_GETHMENU, WPARAM(0), LPARAM(0)).0 as *mut _);
        let items = if hmenu.is_invalid() { None } else { read(hmenu, 0) };
        let Some(items) = items else {
            // Not a menu the dock can show: let the app's own menu be seen.
            log("menu can't be read: showing the app's own");
            unhide(hwnd, rect);
            PENDING.with(|p| p.borrow_mut().take());
            return;
        };
        let stage_choose = PENDING.with(|p| match p.borrow().as_ref().map(|p| &p.stage) {
            Some(Stage::Choose { path, texts, level }) => Some((path.clone(), texts.clone(), *level)),
            _ => None,
        });
        match stage_choose {
            None => {
                // Read it, close it, and show it as glass once this event is done.
                key(hwnd, VK_ESCAPE.0);
                let mut ids = Vec::new();
                let entries = to_entries(&items, &mut Vec::new(), &mut Vec::new(), &mut ids);
                log(&format!("read {} items", items.len()));
                READY.with(|r| *r.borrow_mut() = Some((entries, ids)));
                SetTimer(None, 0, 1, Some(show_glass));
            }
            Some((path, texts, level)) => {
                let idx = path[level];
                let ok = items.get(idx).is_some_and(|it| it.text == texts[level] && it.enabled);
                if !ok {
                    log("menu changed: showing the app's own");
                    unhide(hwnd, rect);
                    PENDING.with(|p| p.borrow_mut().take());
                    return;
                }
                SendMessageW(hwnd, MN_SELECTITEM, WPARAM(idx), LPARAM(0));
                if level + 1 == path.len() {
                    log(&format!("choosing {:?}", texts));
                    key(hwnd, VK_RETURN.0);
                    sweep_later(pid, 800);
                    PENDING.with(|p| p.borrow_mut().take());
                } else {
                    // Open the submenu; its window comes as another event.
                    PENDING.with(|p| {
                        if let Some(Pending { stage: Stage::Choose { level, .. }, since, .. }) = p.borrow_mut().as_mut() {
                            *level += 1;
                            *since = Instant::now();
                        }
                    });
                    key(hwnd, VK_RIGHT.0);
                }
            }
        }
    }
}

/// In `ms`, closes any of this app's menus the dock hid and left open (if choosing in it went
/// wrong, it must not linger out of sight, holding the app up).
fn sweep_later(pid: u32, ms: u32) {
    SWEEP_PID.with(|s| s.set(pid));
    unsafe {
        SetTimer(None, 0, ms, Some(sweep));
    }
}

unsafe extern "system" fn sweep(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
        let pid = SWEEP_PID.with(|s| s.get());
        if pid != 0 {
            let _ = EnumWindows(Some(close_hidden), LPARAM(pid as isize));
        }
    }
}

unsafe extern "system" fn close_hidden(hwnd: HWND, pid: LPARAM) -> BOOL {
    unsafe {
        let mut class = [0u16; 16];
        let n = GetClassNameW(hwnd, &mut class);
        let mut owner = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut owner));
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        if String::from_utf16_lossy(&class[..n.max(0) as usize]) == "#32768" && owner == pid.0 as u32 && IsWindowVisible(hwnd).as_bool() && r.left <= -30000 {
            log("closing a menu left open");
            key(hwnd, VK_ESCAPE.0);
        }
        BOOL(1)
    }
}

/// Shows the menu just read as glass; if something is picked, has the app's menu choose it.
unsafe extern "system" fn show_glass(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
        let Some((entries, ids)) = READY.with(|r| r.borrow_mut().take()) else { return };
        let Some((engine, owner, centre_x, dock_top)) = PENDING.with(|p| p.borrow().as_ref().map(|p| (p.engine.clone(), p.owner, p.centre_x, p.dock_top))) else {
            return;
        };
        let picked = crate::menu::run(&engine, owner, entries, centre_x, dock_top);
        let Some((path, texts)) = picked.and_then(|i| ids.get(i).cloned()) else {
            PENDING.with(|p| p.borrow_mut().take());
            return;
        };
        let again = PENDING.with(|p| {
            let mut b = p.borrow_mut();
            let p = b.as_mut()?;
            p.stage = Stage::Choose { path, texts, level: 0 };
            p.since = Instant::now();
            Some((p.key.clone(), p.at))
        });
        if let Some((key, at)) = again {
            sweep_later(crate::tray::owner_pid(&key), 3000);
            crate::tray::click(&key, crate::tray::Click::Right, at);
        }
    }
}

/// Reads a menu's items. None if any can't be shown (drawn by the app itself, or pictures).
fn read(hmenu: HMENU, depth: usize) -> Option<Vec<Item>> {
    let n = unsafe { GetMenuItemCount(hmenu) };
    if n <= 0 || depth > 3 {
        return None;
    }
    let mut items = Vec::new();
    for pos in 0..n as u32 {
        let mut info = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_FTYPE | MIIM_STATE | MIIM_SUBMENU | MIIM_STRING, ..Default::default() };
        unsafe { GetMenuItemInfoW(hmenu, pos, true, &mut info) }.ok()?;
        if info.fType.contains(MFT_SEPARATOR) {
            items.push(Item { text: String::new(), enabled: false, checked: false, separator: true, sub: None });
            continue;
        }
        if info.fType.contains(MFT_OWNERDRAW) || info.fType.contains(MFT_BITMAP) {
            return None;
        }
        // What the first read said (the second, for the text, may not keep it).
        let (state, submenu) = (info.fState, info.hSubMenu);
        let mut buf = vec![0u16; info.cch as usize + 1];
        info.dwTypeData = PWSTR(buf.as_mut_ptr());
        info.cch += 1;
        info.fMask = MIIM_STRING;
        unsafe { GetMenuItemInfoW(hmenu, pos, true, &mut info) }.ok()?;
        let raw = String::from_utf16_lossy(&buf[..info.cch as usize]);
        if raw.trim().is_empty() {
            return None;
        }
        let sub = if submenu.is_invalid() { None } else { Some(read(submenu, depth + 1)?) };
        items.push(Item {
            text: raw,
            enabled: !(state.contains(MFS_DISABLED) || state.contains(MFS_GRAYED)),
            checked: state.contains(MFS_CHECKED),
            separator: false,
            sub,
        });
    }
    Some(items)
}

/// "&Open\tCtrl+O" → "Open": no access-key marks, no shortcut.
fn label(raw: &str) -> String {
    let text = raw.split('\t').next().unwrap_or("");
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// The glass menu's entries for `items`; each item's id indexes `ids` (its path and texts).
fn to_entries(items: &[Item], path: &mut Vec<usize>, texts: &mut Vec<String>, ids: &mut Vec<(Vec<usize>, Vec<String>)>) -> Vec<Entry> {
    let mut out = Vec::new();
    for (pos, it) in items.iter().enumerate() {
        if it.separator {
            // No separator first, last or twice in a row.
            if !out.is_empty() && !matches!(out.last(), Some(Entry::Separator)) {
                out.push(Entry::Separator);
            }
            continue;
        }
        path.push(pos);
        texts.push(it.text.clone());
        let text = label(&it.text);
        match &it.sub {
            Some(sub) if path.len() == 1 => {
                let inner = to_entries(sub, path, texts, ids);
                out.push(Entry::group(&text, None, inner));
            }
            Some(sub) => {
                // Deeper levels unfold as indented items under their parent's name.
                out.push(Entry::Label(text.clone()));
                for e in to_entries(sub, path, texts, ids) {
                    out.push(match e {
                        Entry::Item { .. } => e.indented(),
                        other => other,
                    });
                }
            }
            None => {
                ids.push((path.clone(), texts.clone()));
                let mut e = if it.checked { Entry::tick(ids.len() - 1, &text, true) } else { Entry::item(ids.len() - 1, &text, None) };
                if !it.enabled {
                    e = e.enabled(false);
                }
                out.push(e);
            }
        }
        path.pop();
        texts.pop();
    }
    while matches!(out.last(), Some(Entry::Separator)) {
        out.pop();
    }
    out
}
