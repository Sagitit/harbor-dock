//! The notification area ("system tray"): the little icons apps keep next to the clock.
//!
//! Apps add, change and remove their icons by sending messages to the taskbar's window
//! ("Shell_TrayWnd"). Not Another Dock opens a hidden window of its own with that name, placed in
//! front of Windows' one so apps find it first. It keeps a copy of every icon for the dock
//! to draw, and passes each message on to Windows' taskbar, so nothing changes for it.
//! Clicking an icon in the dock sends the app the same messages the taskbar would.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Host-window timer: make sure apps still find our window first.
const TIMER_FRONT: usize = 1;
/// Host-window timer: ask apps to add their icons again (now they reach us).
const TIMER_ANNOUNCE: usize = 2;

const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 0x1;
const NIF_ICON: u32 = 0x2;
const NIF_TIP: u32 = 0x4;
const NIF_STATE: u32 = 0x8;
const NIF_GUID: u32 = 0x20;
const NIS_HIDDEN: u32 = 0x1;
const NIN_SELECT: u32 = WM_USER;

/// One tray icon.
pub struct TrayIcon {
    /// Identifies the icon: its GUID, or its window + number.
    pub key: String,
    owner: HWND,
    uid: u32,
    callback: u32,
    version: u32,
    pub tip: String,
    hidden: bool,
    /// Premultiplied BGRA picture of the icon, and its size.
    pub image: Option<Rc<(Vec<u8>, u32, u32)>>,
    /// The icon's GUID as Windows writes it, e.g. "{699E423D-...}".
    guid: Option<String>,
    /// The program that owns the icon.
    exe: String,
    /// Shown next to the clock (Windows' "show in taskbar"); otherwise it's in the overflow.
    pub promoted: bool,
}

/// An icon for the dock to draw.
pub struct Shown {
    pub key: String,
    pub tip: String,
    pub image: Option<Rc<(Vec<u8>, u32, u32)>>,
    pub promoted: bool,
}

thread_local! {
    static ICONS: RefCell<Vec<TrayIcon>> = const { RefCell::new(Vec::new()) };
    static HOST: Cell<isize> = const { Cell::new(0) };
    /// Who to tell when icons change: (window, message).
    static NOTIFY: Cell<(isize, u32)> = const { Cell::new((0, 0)) };
    /// Where each icon is on screen (published by the dock), for apps that ask.
    static SPOTS: RefCell<HashMap<String, RECT>> = RefCell::new(HashMap::new());
    /// Where you dragged icons Windows has no entry for yet (true = next to the clock).
    static CHOSEN: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
    /// The order you dragged the icons into (stable ids, see `stable_id`).
    static ORDER: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    /// Icons whose apps were asked to add them again (see `ask_again`): how often, and when last.
    static ASKED: RefCell<HashMap<String, (u32, std::time::Instant)>> = RefCell::new(HashMap::new());
    /// TIMER_FRONT runs fast until then (just after icons changed), slow otherwise.
    static FAST_UNTIL: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    /// When icons whose apps have gone were last looked for.
    static LAST_SWEEP: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

/// How often our window checks it is still ahead of Windows' taskbar window: often for a few
/// seconds after icons change (when Windows' taskbar tends to step in front), rarely otherwise.
const FRONT_FAST_MS: u32 = 100;
const FRONT_SLOW_MS: u32 = 2000;
const FRONT_FAST_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// Icons are changing: check often for a little while.
fn hurry(hwnd: HWND) {
    FAST_UNTIL.with(|f| f.set(Some(std::time::Instant::now() + FRONT_FAST_FOR)));
    unsafe {
        SetTimer(hwnd, TIMER_FRONT, FRONT_FAST_MS, None);
    }
}

/// Asks an icon's app to add it again, as Windows does after Explorer restarts. For an icon the
/// dock only knows from a change: its add went to Windows' taskbar (or came before the dock was
/// there), so the dock lacks the message clicks are passed on with, and clicks would do nothing.
/// A few times per icon at most, some seconds apart, for apps that don't answer.
fn ask_again(key: &str, owner: HWND) {
    let now = std::time::Instant::now();
    let due = ASKED.with(|a| {
        let mut a = a.borrow_mut();
        let (times, last) = a.get(key).copied().map_or((0, None), |(t, l)| (t, Some(l)));
        let due = times < 3 && last.is_none_or(|l| now.duration_since(l).as_secs() >= 10);
        if due {
            a.insert(key.to_string(), (times + 1, now));
        }
        due
    });
    if due {
        unsafe {
            let created = RegisterWindowMessageW(w!("TaskbarCreated"));
            let _ = PostMessageW(owner, created, WPARAM(0), LPARAM(0));
        }
    }
}

/// Opens the tray window. `notify`/`msg` are posted whenever the icons change.
pub fn start(notify: HWND, msg: u32) {
    NOTIFY.with(|n| n.set((notify.0 as isize, msg)));
    load_order();
    if HOST.with(|h| h.get()) != 0 {
        return;
    }
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(host_wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("Shell_TrayWnd"),
            ..Default::default()
        });
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("Shell_TrayWnd"),
            w!("Not Another Dock notification area"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            HINSTANCE(instance.0),
            None,
        ) else {
            return;
        };
        HOST.with(|h| h.set(hwnd.0 as isize));
        bring_to_front(hwnd);
        // Often: apps look for the taskbar window by name and use the first one found, and
        // Windows' own taskbar steps in front of ours now and then (right after the dock asks apps
        // to add their icons, for one). Whatever an app sends meanwhile goes to Windows, not us.
        hurry(hwnd);
        SetTimer(hwnd, TIMER_ANNOUNCE, 300, None);
    }
}

/// Closes the tray window (apps keep talking to Windows' taskbar, which has every icon).
pub fn stop() {
    let h = HOST.with(|h| h.replace(0));
    if h != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(h as *mut _));
        }
    }
}

/// Icons to show: in the order you dragged them into, then the rest in the order apps added them.
pub fn visible() -> Vec<Shown> {
    let order = ORDER.with(|o| o.borrow().clone());
    ICONS.with(|i| {
        let i = i.borrow();
        let mut shown: Vec<&TrayIcon> = i.iter().filter(|t| !t.hidden).collect();
        // Stable: icons you never moved keep their places relative to each other.
        shown.sort_by_key(|t| order.iter().position(|o| *o == stable_id(t)).unwrap_or(usize::MAX));
        shown.into_iter().map(|t| Shown { key: t.key.clone(), tip: t.tip.clone(), image: t.image.clone(), promoted: t.promoted }).collect()
    })
}

/// Names an icon the same way across restarts (its key holds a window handle that changes).
fn stable_id(t: &TrayIcon) -> String {
    match &t.guid {
        Some(g) => g.to_ascii_lowercase(),
        None => format!("{}|{}", t.exe.to_ascii_lowercase(), t.uid),
    }
}

fn order_path() -> std::path::PathBuf {
    crate::config::config_dir().join("tray-order.txt")
}

/// Reads the order you arranged the icons in (one icon per line).
fn load_order() {
    let text = std::fs::read_to_string(order_path()).unwrap_or_default();
    ORDER.with(|o| *o.borrow_mut() = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect());
}

/// Moves an icon to where it was dropped: before the first icon next to the clock whose middle
/// is right of `screen_x` (the icons' spots are the ones the dock last drew).
pub fn move_to(key: &str, screen_x: i32) {
    let shown = visible();
    let Some(moving) = ICONS.with(|i| i.borrow().iter().find(|t| t.key == key).map(stable_id)) else { return };
    let spots = SPOTS.with(|s| s.borrow().clone());
    let ids: HashMap<String, String> = ICONS.with(|i| i.borrow().iter().map(|t| (t.key.clone(), stable_id(t))).collect());
    let mut order: Vec<String> = shown.iter().filter_map(|t| ids.get(&t.key).cloned()).filter(|id| *id != moving).collect();
    // Where among the others it lands: counted over the icons beside the clock only.
    let before = shown
        .iter()
        .filter(|t| t.promoted && t.key != key)
        .find(|t| spots.get(&t.key).is_some_and(|r| screen_x < (r.left + r.right) / 2))
        .and_then(|t| ids.get(&t.key));
    let at = match before {
        Some(id) => order.iter().position(|o| o == id).unwrap_or(order.len()),
        // Right of them all: after the last icon beside the clock.
        None => shown
            .iter()
            .filter(|t| t.promoted && t.key != key)
            .filter_map(|t| ids.get(&t.key))
            .filter_map(|id| order.iter().position(|o| o == id))
            .max()
            .map_or(order.len(), |p| p + 1),
    };
    order.insert(at, moving);
    // Keep icons that aren't running now where they were, at the end.
    let old = ORDER.with(|o| o.borrow().clone());
    for id in old {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    if ORDER.with(|o| *o.borrow() != order) {
        crate::config::write_if_changed(&order_path(), &order.join("\n"));
        ORDER.with(|o| *o.borrow_mut() = order);
    }
    notify();
}

/// One entry of Windows' own list of tray icons (Settings > Personalization > Taskbar >
/// "Other system tray icons"), which says whether each is shown next to the clock.
struct Setting {
    /// Its key's name under NotifyIconSettings.
    sub: String,
    exe: String,
    uid: Option<u32>,
    guid: Option<String>,
    promoted: bool,
}

/// Asks the dock to redraw its tray (e.g. the overflow opened or closed).
pub fn changed() {
    notify();
}

/// Reads Windows' list. Paths there start with a folder ID instead of e.g. "C:\Program Files".
fn read_settings() -> Vec<Setting> {
    use windows::Win32::System::Registry::*;
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let root = env("SystemRoot");
    let program_files = Some(env("ProgramW6432")).filter(|p| !p.is_empty()).unwrap_or_else(|| env("ProgramFiles"));
    let folders = [
        ("{6D809377-6AF0-444B-8957-A3773F02200E}", program_files),
        ("{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}", env("ProgramFiles(x86)")),
        ("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}", format!("{root}\\System32")),
        ("{D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27}", format!("{root}\\SysWOW64")),
        ("{F38BF404-1D43-42F2-9305-67DE0B28FC23}", root.clone()),
    ];
    let mut out = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Control Panel\\NotifyIconSettings"), 0, KEY_READ, &mut key).is_err() {
            return out;
        }
        let text = |sub: &HSTRING, name: PCWSTR| -> Option<String> {
            let mut buf = [0u16; 1024];
            let mut len = (buf.len() * 2) as u32;
            RegGetValueW(key, sub, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len)).ok().ok()?;
            let n = (len as usize / 2).saturating_sub(1);
            Some(String::from_utf16_lossy(&buf[..n]))
        };
        let dword = |sub: &HSTRING, name: PCWSTR| -> Option<u32> {
            let mut v = 0u32;
            let mut len = 4u32;
            RegGetValueW(key, sub, name, RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as *mut _), Some(&mut len)).ok().ok()?;
            Some(v)
        };
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, i, PWSTR(name.as_mut_ptr()), &mut len, None, PWSTR::null(), None, None).is_err() {
                break;
            }
            let sub = HSTRING::from_wide(&name[..len as usize]).unwrap_or_default();
            let Some(mut exe) = text(&sub, w!("ExecutablePath")) else { continue };
            for (id, path) in &folders {
                // (Checked slicing: a path with non-English letters may not split at that byte.)
                if exe.get(..id.len()).is_some_and(|h| h.eq_ignore_ascii_case(id)) && !path.is_empty() {
                    exe = format!("{path}{}", &exe[id.len()..]);
                }
            }
            out.push(Setting {
                sub: sub.to_string(),
                exe,
                uid: dword(&sub, w!("UID")),
                guid: text(&sub, w!("IconGuid")),
                promoted: dword(&sub, w!("IsPromoted")) == Some(1),
            });
        }
        let _ = RegCloseKey(key);
    }
    out
}

/// Windows' entry for this icon, if it has one.
fn find_setting<'a>(settings: &'a [Setting], t: &TrayIcon) -> Option<&'a Setting> {
    let same_exe = |s: &&Setting| s.exe.eq_ignore_ascii_case(&t.exe);
    let exact = settings.iter().filter(same_exe).find(|s| match (&t.guid, &s.guid) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, _) => s.uid == Some(t.uid),
        _ => false,
    });
    exact.or_else(|| settings.iter().find(same_exe))
}

/// Is this icon one Windows shows next to the clock? Icons Windows doesn't know yet aren't,
/// unless you dragged them there.
fn is_promoted(settings: &[Setting], t: &TrayIcon) -> bool {
    match find_setting(settings, t) {
        Some(s) => s.promoted,
        None => CHOSEN.with(|c| c.borrow().get(&t.key).copied()).unwrap_or(false),
    }
}

/// You dragged an icon next to the clock (`shown`) or into the hidden icons. Saved where
/// Windows keeps the same choice (Settings > Personalization > Taskbar), so both agree.
pub fn set_promoted(key: &str, shown: bool) {
    use windows::Win32::System::Registry::*;
    let settings = read_settings();
    let sub = ICONS.with(|i| {
        let mut i = i.borrow_mut();
        let t = i.iter_mut().find(|t| t.key == key)?;
        t.promoted = shown;
        Some(find_setting(&settings, t).map(|s| s.sub.clone()))
    });
    let Some(sub) = sub else { return };
    match sub {
        Some(sub) => unsafe {
            let path = HSTRING::from(format!("Control Panel\\NotifyIconSettings\\{sub}"));
            let v = shown as u32;
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &path, w!("IsPromoted"), REG_DWORD.0, Some(&v as *const _ as *const _), 4);
        },
        None => CHOSEN.with(|c| {
            c.borrow_mut().insert(key.to_string(), shown);
        }),
    }
    notify();
}

/// An icon's picture, e.g. to drag it around.
pub fn image(key: &str) -> Option<Rc<(Vec<u8>, u32, u32)>> {
    ICONS.with(|i| i.borrow().iter().find(|t| t.key == key).and_then(|t| t.image.clone()))
}

/// Checks Windows' list again (you may have changed it in Settings). True if anything moved.
pub fn refresh_promotions_if_changed() -> bool {
    promotions_changed() && refresh_promotions()
}

thread_local! {
    /// Windows' tray-icon settings key and an event it sets when anything under it changes.
    static PROMO_WATCH: RefCell<Option<(isize, isize)>> = const { RefCell::new(None) };
}

/// Has anything changed in Windows' tray-icon settings since last asked? (True the first time,
/// and whenever the change watch can't be set up.)
fn promotions_changed() -> bool {
    use windows::Win32::System::Registry::*;
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
    let arm = |key: HKEY, ev: HANDLE| unsafe { RegNotifyChangeKeyValue(key, true, REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, ev, true).is_ok() };
    PROMO_WATCH.with(|w| {
        let mut w = w.borrow_mut();
        match *w {
            None => unsafe {
                let mut key = HKEY::default();
                if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Control Panel\\NotifyIconSettings"), 0, KEY_NOTIFY | KEY_READ, &mut key).is_err() {
                    return true;
                }
                let Ok(ev) = CreateEventW(None, true, false, None) else {
                    let _ = RegCloseKey(key);
                    return true;
                };
                if arm(key, ev) {
                    *w = Some((key.0 as isize, ev.0 as isize));
                } else {
                    let _ = RegCloseKey(key);
                    let _ = CloseHandle(ev);
                }
                true
            },
            Some((key, ev)) => unsafe {
                let (key, ev) = (HKEY(key as *mut _), HANDLE(ev as *mut _));
                if WaitForSingleObject(ev, 0) != WAIT_OBJECT_0 {
                    return false;
                }
                let _ = ResetEvent(ev);
                if !arm(key, ev) {
                    // Can't watch any more: read every time, as before.
                    let _ = RegCloseKey(key);
                    let _ = CloseHandle(ev);
                    *w = None;
                }
                true
            },
        }
    })
}

pub fn refresh_promotions() -> bool {
    let settings = read_settings();
    let changed = ICONS.with(|i| {
        let mut changed = false;
        for t in i.borrow_mut().iter_mut() {
            let p = is_promoted(&settings, t);
            changed |= p != t.promoted;
            t.promoted = p;
        }
        changed
    });
    if changed {
        notify();
    }
    changed
}

/// Formats a GUID's 16 bytes the way Windows writes it.
fn guid_text(g: &[u8]) -> String {
    let u32le = |i: usize| u32::from_le_bytes([g[i], g[i + 1], g[i + 2], g[i + 3]]);
    let u16le = |i: usize| u16::from_le_bytes([g[i], g[i + 1]]);
    let tail: String = g[10..16].iter().map(|b| format!("{b:02X}")).collect();
    format!("{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{tail}}}", u32le(0), u16le(4), u16le(6), g[8], g[9])
}

/// The dock tells us where it drew each icon (screen pixels).
pub fn set_spots(spots: Vec<(String, RECT)>) {
    SPOTS.with(|s| {
        let mut s = s.borrow_mut();
        s.clear();
        s.extend(spots);
    });
}

#[derive(Clone, Copy, PartialEq)]
pub enum Click {
    Left,
    /// Open the app (as a double-click on its icon does), sent once.
    Open,
    Right,
    Hover,
}

/// The process that owns an icon, or 0.
pub fn owner_pid(key: &str) -> u32 {
    let Some(owner) = ICONS.with(|i| i.borrow().iter().find(|t| t.key == key).map(|t| t.owner)) else {
        return 0;
    };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(owner, Some(&mut pid)) };
    pid
}

/// For an app that's running with only its tray icon (its window closed to the tray): opens
/// its window the way the icon does when double-clicked. False if it has no tray icon.
pub fn open_from_tray(exe: &str, at: POINT) -> bool {
    // The same program by full path (a portable copy elsewhere with the same name isn't it).
    let norm = |p: &str| p.replace('/', "\\").to_lowercase();
    let want = norm(exe);
    let Some(key) = ICONS.with(|i| {
        i.borrow()
            .iter()
            .find(|t| t.callback != 0 && norm(&t.exe) == want)
            .map(|t| t.key.clone())
    }) else {
        return false;
    };
    click(&key, Click::Open, at);
    true
}

/// Sends an icon's app the messages the taskbar sends when its icon is clicked.
/// `at` is the icon's centre on screen (where the app opens its menu or window).
pub fn click(key: &str, kind: Click, at: POINT) {
    let Some((owner, uid, callback, version)) = ICONS.with(|i| i.borrow().iter().find(|t| t.key == key).map(|t| (t.owner, t.uid, t.callback, t.version))) else {
        return;
    };
    if kind != Click::Hover {
        trace(|| format!("click {key} owner={:x} uid={uid} callback={callback:#x} version={version} at={},{} window={}", owner.0 as isize, at.x, at.y, unsafe { IsWindow(owner) }.as_bool()));
    }
    if callback == 0 || !unsafe { IsWindow(owner) }.as_bool() {
        return;
    }
    unsafe {
        if kind != Click::Hover {
            // Let the app bring its window or menu to the front.
            // Windows only lets the app in front hand that on, and the dock never takes the
            // front by itself: like the taskbar, step in front first (allowed, since you
            // just clicked us), then pass it on.
            let mut fg_pid = 0u32;
            GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut fg_pid));
            if fg_pid != std::process::id() {
                let host = HWND(HOST.with(|h| h.get()) as *mut _);
                if !host.is_invalid() {
                    let _ = SetForegroundWindow(host);
                }
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(owner, Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid);
        }
        let send = |msg: u32| {
            let (w, l) = if version >= 4 {
                let xy = (at.x as u16 as u32) | ((at.y as u16 as u32) << 16);
                (WPARAM(xy as usize), LPARAM(((msg & 0xFFFF) | ((uid & 0xFFFF) << 16)) as isize))
            } else {
                (WPARAM(uid as usize), LPARAM(msg as isize))
            };
            let _ = SendNotifyMessageW(owner, callback, w, l);
        };
        match kind {
            Click::Left => {
                // A second click soon after the first, on the same icon, is a double-click, as
                // the taskbar sends it (some apps, e.g. Java ones, only open on a double-click).
                thread_local! {
                    static LAST: std::cell::RefCell<Option<(String, std::time::Instant)>> = const { std::cell::RefCell::new(None) };
                }
                let limit = windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() as u128;
                let double = LAST.with(|l| {
                    let mut l = l.borrow_mut();
                    let double = l.as_ref().is_some_and(|(k, t)| k == key && t.elapsed().as_millis() <= limit);
                    *l = if double { None } else { Some((key.to_string(), std::time::Instant::now())) };
                    double
                });
                if double {
                    // The second click of a double-click: Windows sends a double-click
                    // message in place of its button-down.
                    send(WM_LBUTTONDBLCLK);
                    send(WM_LBUTTONUP);
                } else {
                    // Some apps ignore clicks on their icon (BitChord opens only from its
                    // menu): if nothing showed before and nothing shows soon after, show the
                    // window it hid. (An app that was showing a window may be hiding it on
                    // purpose: OBS's icon click does.)
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(owner, Some(&mut pid));
                    let was_showing = pid != 0 && crate::apps::shows_anything(pid);
                    send(WM_LBUTTONDOWN);
                    send(WM_LBUTTONUP);
                    if version >= 4 {
                        send(NIN_SELECT);
                    }
                    let exe = crate::apps::window_exe(owner);
                    if pid != 0 && !was_showing && !exe.is_empty() {
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(700));
                            if !crate::apps::shows_anything(pid) {
                                crate::apps::show_hidden(&exe);
                            }
                        });
                    }
                }
            }
            Click::Open => {
                // Exactly what a real double-click on the icon sends (some apps, e.g. Java
                // ones, count the clicks themselves).
                send(WM_LBUTTONDOWN);
                send(WM_LBUTTONUP);
                if version >= 4 {
                    send(NIN_SELECT);
                }
                send(WM_LBUTTONDBLCLK);
                send(WM_LBUTTONUP);
            }
            Click::Right => {
                send(WM_RBUTTONDOWN);
                send(WM_RBUTTONUP);
                if version >= 4 {
                    send(WM_CONTEXTMENU);
                }
            }
            Click::Hover => send(WM_MOUSEMOVE),
        }
    }
}

fn notify() {
    let (h, msg) = NOTIFY.with(|n| n.get());
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Asks every app to add its tray icons again ("TaskbarCreated", as Windows does after Explorer
/// restarts), so the dock hears about them. Not Windows' own taskbar: told this, it steps in
/// front of ours for a moment, just as the apps answer, and their answers would go to it.
fn announce() {
    unsafe extern "system" fn each(hwnd: HWND, msg: LPARAM) -> BOOL {
        let mut class = [0u16; 32];
        let n = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if class != "Shell_TrayWnd" && class != "Shell_SecondaryTrayWnd" {
            unsafe {
                let _ = PostMessageW(hwnd, msg.0 as u32, WPARAM(0), LPARAM(0));
            }
        }
        TRUE
    }
    unsafe {
        let created = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = EnumWindows(Some(each), LPARAM(created as isize));
    }
}

/// Keeps our window ahead of Windows' taskbar window, so apps find ours first.
fn bring_to_front(hwnd: HWND) {
    unsafe {
        if FindWindowW(w!("Shell_TrayWnd"), None).ok() != Some(hwnd) {
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// Windows' own taskbar window: one of that name that belongs to the shell (Explorer), not any
/// window that merely calls itself that.
pub fn windows_taskbar() -> Option<HWND> {
    let host = HOST.with(|h| h.get());
    let mut after = HWND::default();
    unsafe {
        let shell = GetShellWindow();
        let mut shell_pid = 0u32;
        if shell.is_invalid() || GetWindowThreadProcessId(shell, Some(&mut shell_pid)) == 0 || shell_pid == 0 {
            return None;
        }
        while let Ok(h) = FindWindowExW(HWND::default(), after, w!("Shell_TrayWnd"), None) {
            if h.is_invalid() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if h.0 as isize != host && pid == shell_pid {
                return Some(h);
            }
            after = h;
        }
    }
    None
}

/// Passes a message on to Windows' taskbar and returns its answer: tray messages (`copy`) wait
/// up to a second for it, anything else a moment (the dock's own window waits meanwhile).
fn forward(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let tb = windows_taskbar()?;
    let mut result = 0usize;
    let t0 = std::time::Instant::now();
    let wait = if msg == WM_COPYDATA { 1000 } else { 250 };
    let ok = unsafe { SendMessageTimeoutW(tb, msg, wp, lp, SMTO_ABORTIFHUNG | SMTO_BLOCK, wait, Some(&mut result)) };
    let ms = t0.elapsed().as_millis();
    if ms > 50 {
        trace(|| format!("forward {msg:#x} took {ms} ms (ok={})", ok.0 != 0));
    }
    (ok.0 != 0).then_some(LRESULT(result as isize))
}

extern "system" fn host_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            let cds = lp.0 as *const COPYDATASTRUCT;
            if cds.is_null() {
                return LRESULT(0);
            }
            let (kind, data, len) = unsafe { ((*cds).dwData, (*cds).lpData as *const u8, (*cds).cbData as usize) };
            let (added, refuse) = if kind == 1 && !data.is_null() { unsafe { on_icon_message(std::slice::from_raw_parts(data, len)) } } else { (false, false) };
            if kind == 3 && !data.is_null() {
                if let Some(r) = unsafe { icon_rect_answer(std::slice::from_raw_parts(data, len)) } {
                    return r;
                }
            }
            let answer = forward(msg, wp, lp);
            // Windows' taskbar steps in front of ours as it takes an icon change: step back in
            // front before the app sends its next one (an add right after a delete, say).
            bring_to_front(hwnd);
            hurry(hwnd);
            if kind == 1 {
                trace(|| format!("  -> ours={added} refuse={refuse} windows={:?}", answer.map(|a| a.0)));
            }
            if refuse {
                return LRESULT(0);
            }
            // An icon we now show counts as added even if Windows already had it.
            if added {
                return LRESULT(1);
            }
            answer.unwrap_or(LRESULT(if kind == 1 { 1 } else { 0 }))
        }
        WM_TIMER => {
            if wp.0 == TIMER_ANNOUNCE {
                unsafe {
                    let _ = KillTimer(hwnd, TIMER_ANNOUNCE);
                }
                bring_to_front(hwnd);
                announce();
                hurry(hwnd);
                return LRESULT(0);
            }
            if wp.0 == TIMER_FRONT {
                bring_to_front(hwnd);
                let now = std::time::Instant::now();
                if FAST_UNTIL.with(|f| f.get().is_some_and(|t| now >= t)) {
                    FAST_UNTIL.with(|f| f.set(None));
                    unsafe {
                        SetTimer(hwnd, TIMER_FRONT, FRONT_SLOW_MS, None);
                    }
                }
                // At most once a second: drop icons whose apps have gone.
                if LAST_SWEEP.with(|l| l.get().is_some_and(|t| now.duration_since(t).as_millis() < 1000)) {
                    return LRESULT(0);
                }
                LAST_SWEEP.with(|l| l.set(Some(now)));
                let before = ICONS.with(|i| i.borrow().len());
                ICONS.with(|i| i.borrow_mut().retain(|t| unsafe { IsWindow(t.owner) }.as_bool()));
                if ICONS.with(|i| i.borrow().len()) != before {
                    notify();
                }
            }
            LRESULT(0)
        }
        _ => {
            // Anything else meant for the taskbar goes on to it.
            if msg >= WM_USER {
                if let Some(r) = forward(msg, wp, lp) {
                    return r;
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
    }
}

fn read_u32(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_text(b: &[u8], at: usize, chars: usize) -> String {
    let Some(s) = b.get(at..at + chars * 2) else { return String::new() };
    let w: Vec<u16> = s.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    String::from_utf16_lossy(&w)
}

/// A 32-bit handle value as sent in the message (handles are shared between 32/64-bit apps).
fn handle(v: u32) -> isize {
    v as i32 as isize
}

/// Shell_NotifyIcon's message: a signature, the command, then NOTIFYICONDATA with 32-bit handles.
/// Returns whether an icon was added or kept, and whether to tell the app its change failed.
unsafe fn on_icon_message(b: &[u8]) -> (bool, bool) {
    let (Some(0x3475_3423), Some(cmd)) = (read_u32(b, 0), read_u32(b, 4)) else { return (false, false) };
    let nid = &b[8.min(b.len())..];
    let size = read_u32(nid, 0).unwrap_or(0) as usize;
    let nid = &nid[..size.min(nid.len())];
    let field = |at: usize| read_u32(nid, at);
    let (Some(hwnd), Some(uid), Some(flags)) = (field(4), field(8), field(12)) else { return (false, false) };
    let owner = HWND(handle(hwnd) as *mut _);
    // An icon belongs to a real window (Windows itself refuses the rest).
    if cmd != NIM_DELETE && !unsafe { IsWindow(owner) }.as_bool() {
        return (false, false);
    }
    let owner_exe = crate::apps::window_exe(owner);
    // Icons can be identified by a GUID instead of window + number.
    let guid = (flags & NIF_GUID != 0).then(|| nid.get(936..952)).flatten().filter(|g| g.iter().any(|&x| x != 0));
    let key = match guid {
        Some(g) => format!("guid:{}", g.iter().map(|x| format!("{x:02x}")).collect::<String>()),
        None => format!("{hwnd:x}:{uid}"),
    };
    trace(|| format!("cmd={cmd} key={key} flags={flags:#x} state={:?} mask={:?} exe={owner_exe} owner={hwnd:x} callback={:?}", field(280), field(284), field(16)));
    let mut changed = false;
    let mut kept = false;
    let mut added = false;
    let mut no_message = false;
    ICONS.with(|icons| {
        let mut icons = icons.borrow_mut();
        let pos = icons.iter().position(|t| t.key == key);
        // An icon named by GUID stays with the program that made it: another one can't take it
        // over (or remove it) by sending the same GUID. Once the program that made it has gone,
        // its new copy (an update, run from a new folder) may take it back.
        if let Some(t) = pos.map(|i| &icons[i]) {
            let alive = unsafe { IsWindow(t.owner) }.as_bool();
            if alive && t.guid.is_some() && !t.exe.is_empty() && !owner_exe.is_empty() && !t.exe.eq_ignore_ascii_case(&owner_exe) {
                trace(|| format!("  ignored: {key} belongs to {}", t.exe));
                return;
            }
        }
        match cmd {
            NIM_ADD | NIM_MODIFY => {
                let i = match pos {
                    Some(i) => i,
                    // A change to an icon we missed (added before the dock started): take it in.
                    None => {
                        icons.push(TrayIcon {
                            key: key.clone(),
                            owner,
                            uid,
                            callback: 0,
                            version: 0,
                            tip: String::new(),
                            hidden: false,
                            image: None,
                            guid: guid.map(guid_text),
                            exe: owner_exe.clone(),
                            promoted: false,
                        });
                        added = true;
                        icons.len() - 1
                    }
                };
                let t = &mut icons[i];
                // Taken back by a new copy of its app (the old one has gone): it starts afresh,
                // with no callback or message layout carried over from the old copy.
                if t.owner != owner && !unsafe { IsWindow(t.owner) }.as_bool() {
                    t.callback = 0;
                    t.version = 0;
                }
                t.owner = owner;
                t.uid = uid;
                if !owner_exe.is_empty() {
                    t.exe = owner_exe.clone();
                }
                if flags & NIF_MESSAGE != 0 {
                    t.callback = field(16).unwrap_or(0);
                }
                if flags & NIF_ICON != 0 {
                    if let Some(h) = field(20) {
                        t.image = unsafe { icon_pixels(HICON(handle(h) as *mut _), &t.exe) }.map(Rc::new);
                    }
                }
                if flags & NIF_TIP != 0 {
                    // Older apps send a 64-character tip.
                    t.tip = read_text(nid, 24, if size >= 280 { 128 } else { 64 });
                }
                if flags & NIF_STATE != 0 {
                    if let (Some(state), Some(mask)) = (field(280), field(284)) {
                        if mask & NIS_HIDDEN != 0 {
                            t.hidden = state & NIS_HIDDEN != 0;
                        }
                    }
                }
                no_message = t.callback == 0;
                changed = true;
                kept = true;
            }
            NIM_DELETE => {
                if let Some(i) = pos {
                    icons.remove(i);
                    changed = true;
                }
            }
            NIM_SETVERSION => {
                if let Some(i) = pos {
                    icons[i].version = field(800).unwrap_or(0);
                    kept = true;
                }
            }
            _ => {}
        }
    });
    // A change to an icon the dock lacks the message for: say it failed, so the app adds it
    // afresh, message and all (Windows Security, for one, answers TaskbarCreated with a change
    // and adds its icon only when that fails). Apps that don't are asked to add it again.
    let refuse = no_message && cmd == NIM_MODIFY;
    if no_message {
        ask_again(&key, owner);
    }
    // A new icon: is it one Windows shows next to the clock? (refresh_promotions notifies.)
    if added && refresh_promotions() {
        return (kept, refuse);
    }
    if changed {
        notify();
    }
    (kept, refuse)
}

/// Shell_NotifyIconGetRect: an app asks where its icon is (to place a popup next to it).
unsafe fn icon_rect_answer(b: &[u8]) -> Option<LRESULT> {
    let (Some(0x3475_3423), Some(part), Some(hwnd), Some(uid)) = (read_u32(b, 0), read_u32(b, 4), read_u32(b, 16), read_u32(b, 20)) else { return None };
    let guid = b.get(24..40).filter(|g| g.iter().any(|&x| x != 0));
    let key = match guid {
        Some(g) => format!("guid:{}", g.iter().map(|x| format!("{x:02x}")).collect::<String>()),
        None => format!("{hwnd:x}:{uid}"),
    };
    let found = SPOTS.with(|s| s.borrow().get(&key).copied());
    trace(|| format!("where is {key} (part {part}): {found:?}"));
    let r = found?;
    let pack = |x: i32, y: i32| LRESULT(((x as u16 as u32) | ((y as u16 as u32) << 16)) as i32 as isize);
    // Asked in two parts: the corner, then the size (Windows adds the two up for the app).
    Some(if part == 1 { pack(r.left, r.top) } else { pack(r.right - r.left, r.bottom - r.top) })
}

/// The icon's picture as premultiplied BGRA. An icon smaller than the dock shows it is reloaded
/// from the app's own file at the right size when it can be (so it stays sharp).
unsafe fn icon_pixels(icon: HICON, exe: &str) -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        let got = icon_raw(icon)?;
        let want = (18.0 * windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as f32 / 96.0).round() as i32;
        if (got.1 as f32) >= want as f32 * 0.8 {
            return Some(got);
        }
        // The same picture in the app's own file, at full size (most apps' icons are there).
        if let Some(sharp) = from_exe(exe, &got, want) {
            return Some(sharp);
        }
        let Ok(big) = CopyImage(HANDLE(icon.0), IMAGE_ICON, want, want, LR_COPYFROMRESOURCE) else { return Some(got) };
        let big = HICON(big.0);
        let better = icon_raw(big);
        let _ = DestroyIcon(big);
        better.or(Some(got))
    }
}

thread_local! {
    /// Sharp copies found in apps' files: (file, small picture's fingerprint) → the copy.
    static SHARP: RefCell<HashMap<(String, u64), Option<(Vec<u8>, u32, u32)>>> = RefCell::new(HashMap::new());
}

/// Looks for `small` among the icons in the app's file `exe`; if one matches, returns that
/// icon at `want` pixels. A status icon the app drew itself (a badge, a level) won't match, so
/// it's left as the app sent it.
unsafe fn from_exe(exe: &str, small: &(Vec<u8>, u32, u32), want: i32) -> Option<(Vec<u8>, u32, u32)> {
    if exe.is_empty() || small.1 != small.2 {
        return None;
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    small.0.hash(&mut h);
    let key = (exe.to_ascii_lowercase(), h.finish());
    if let Some(found) = SHARP.with(|s| s.borrow().get(&key).cloned()) {
        return found;
    }
    let found = unsafe { search_exe(exe, small, want) };
    SHARP.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() > 256 {
            s.clear();
        }
        s.insert(key, found.clone());
    });
    found
}

unsafe fn search_exe(exe: &str, small: &(Vec<u8>, u32, u32), want: i32) -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        let mut path_buf = [0u16; 260];
        for (d, s) in path_buf.iter_mut().zip(exe.encode_utf16()) {
            *d = s;
        }
        let total = PrivateExtractIconsW(&path_buf, 0, 0, 0, None, None, 0) as usize;
        let n = total.min(24);
        if n == 0 {
            return None;
        }
        let side = small.1 as i32;
        let mut icons = vec![HICON::default(); n];
        let got = PrivateExtractIconsW(&path_buf, 0, side, side, Some(&mut icons), None, 0) as usize;
        let mut index = None;
        for (i, ic) in icons.iter().take(got.min(n)).enumerate() {
            if index.is_none() && !ic.is_invalid() {
                if let Some(cand) = icon_raw(*ic) {
                    if cand.1 == small.1 && cand.2 == small.2 && close(&cand.0, &small.0) {
                        index = Some(i);
                    }
                }
            }
            if !ic.is_invalid() {
                let _ = DestroyIcon(*ic);
            }
        }
        let i = index?;
        let mut one = [HICON::default()];
        if PrivateExtractIconsW(&path_buf, i as i32, want, want, Some(&mut one), None, 0) == 0 || one[0].is_invalid() {
            return None;
        }
        let big = icon_raw(one[0]);
        let _ = DestroyIcon(one[0]);
        big.filter(|b| b.1 as i32 == want)
    }
}

/// Two pictures look the same (small differences from how they were drawn are allowed).
fn close(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let diff: u64 = a.iter().zip(b).map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64).sum();
    diff / (a.len() as u64) < 6
}

pub(crate) unsafe fn icon_raw(icon: HICON) -> Option<(Vec<u8>, u32, u32)> {
    unsafe {
        if icon.is_invalid() {
            return None;
        }
        let mut ii = ICONINFO::default();
        GetIconInfo(icon, &mut ii).ok()?;
        let src = if ii.hbmColor.is_invalid() { ii.hbmMask } else { ii.hbmColor };
        let mut bm = BITMAP::default();
        GetObjectW(src, std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
        let w = bm.bmWidth.max(1);
        let h = if ii.hbmColor.is_invalid() { bm.bmHeight / 2 } else { bm.bmHeight }.max(1);
        let _ = DeleteObject(ii.hbmColor);
        let _ = DeleteObject(ii.hbmMask);
        if w > 256 || h > 256 {
            return None;
        }
        let draw = |flags: DI_FLAGS| -> Option<Vec<u8>> {
            let screen = GetDC(HWND::default());
            let dc = CreateCompatibleDC(screen);
            ReleaseDC(HWND::default(), screen);
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let out = match CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, HANDLE::default(), 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(dc, bmp);
                    let _ = DrawIconEx(dc, 0, 0, icon, w, h, 0, None, flags);
                    let _ = GdiFlush();
                    let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
                    SelectObject(dc, old);
                    let _ = DeleteObject(bmp);
                    Some(px)
                }
                _ => None,
            };
            let _ = DeleteDC(dc);
            out
        };
        let mut px = draw(DI_NORMAL)?;
        if px.chunks_exact(4).all(|p| p[3] == 0) {
            // An old-style icon without transparency info: the mask says what's see-through.
            let mask = draw(DI_MASK)?;
            for (p, m) in px.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                if m[0] < 128 {
                    p[3] = 255;
                } else {
                    p.copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        Some((px, w as u32, h as u32))
    }
}

/// Shows Not Another Dock's own icon (number `uid`) next to the clock rather than among the hidden
/// icons, in Windows' list (as if you had dragged it there). False if Windows hasn't listed the
/// icon yet (it does a moment after the icon first appears).
pub fn promote_own(uid: u32) -> bool {
    use windows::Win32::System::Registry::*;
    let Ok(me) = std::env::current_exe() else { return false };
    let me = me.to_string_lossy().to_string();
    let settings = read_settings();
    let Some(s) = settings.iter().find(|s| s.exe.eq_ignore_ascii_case(&me) && s.uid == Some(uid)) else { return false };
    unsafe {
        let path = HSTRING::from(format!("Control Panel\\NotifyIconSettings\\{}", s.sub));
        let v = 1u32;
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &path, w!("IsPromoted"), REG_DWORD.0, Some(&v as *const _ as *const _), 4);
    }
    refresh_promotions();
    true
}

/// Notes what the tray host sees, when HARBOR_TRAY_LOG names a file (for testing). The line is
/// only put together (and the owner's program looked up) when the log is on, and the file
/// stops growing at `LOG_CAP`.
fn trace(line: impl FnOnce() -> String) {
    static PATH: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    if let Some(path) = PATH.get_or_init(|| std::env::var("HARBOR_TRAY_LOG").ok()) {
        append_capped(std::path::Path::new(path), &line(), true);
    }
}

/// Test logs stop growing past this size.
pub const LOG_CAP: u64 = 4 << 20;

/// Adds a line to a test log, unless it has reached `LOG_CAP` (`create`: start it if missing).
pub fn append_capped(path: &std::path::Path, line: &str, create: bool) {
    use std::io::Write;
    if std::fs::metadata(path).is_ok_and(|m| m.len() >= LOG_CAP) {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(create).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}
