//! Windows' notifications, for the list above the calendar: reading them, dismissing one or
//! all, and opening the app one came from.
//!
//! Windows lets any app you run read the notifications in its notification centre (the
//! "UserNotificationListener"); it can turn that off in Settings > Privacy > Notifications.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows::UI::Notifications::Management::{UserNotificationListener, UserNotificationListenerAccessStatus};
use windows::UI::Notifications::{KnownNotificationBindings, NotificationKinds, UserNotification};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, SYSTEMTIME, WPARAM};
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS, ENUM_DATE_FORMATS_FLAGS};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::*;

/// One notification, as plain text.
#[derive(Clone, Debug, Default)]
pub struct Note {
    pub id: u32,
    pub app: String,
    /// The app's id, to open it when the notification is clicked.
    pub aumid: String,
    pub title: String,
    pub body: String,
    /// When it came: the time today, or the date before that.
    pub when: String,
}

/// What a background read left for the calendar to pick up: None until it's done, Some(None)
/// when Windows doesn't allow reading them.
static RESULT: Mutex<Option<Option<Vec<Note>>>> = Mutex::new(None);

/// How many notifications are in the notification centre, as last read (for the dot on the
/// dock's clock).
static COUNT: AtomicUsize = AtomicUsize::new(0);
static COUNTING: AtomicBool = AtomicBool::new(false);

/// How many notifications there are, as last read.
pub fn count() -> usize {
    COUNT.load(Ordering::Relaxed)
}

/// Counts the notifications again in the background (each dock asks every few seconds; one
/// count serves them all). One worker thread does every count, keeping Windows' listener.
pub fn recount() {
    static ASK: Mutex<Option<std::sync::mpsc::Sender<()>>> = Mutex::new(None);
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    if let Ok(mut last) = LAST.lock() {
        if last.is_some_and(|t| t.elapsed().as_millis() < 4000) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    if COUNTING.swap(true, Ordering::AcqRel) {
        return;
    }
    let Ok(mut ask) = ASK.lock() else { return };
    if ask.as_ref().is_none_or(|tx| tx.send(()).is_err()) {
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let _ = tx.send(());
        *ask = Some(tx);
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let mut listener: Option<UserNotificationListener> = None;
            while rx.recv().is_ok() {
                let n = (|| -> Result<usize> {
                    if listener.is_none() {
                        listener = Some(UserNotificationListener::Current()?);
                    }
                    let l = listener.as_ref().expect("just set");
                    if l.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed {
                        return Ok(0);
                    }
                    Ok(l.GetNotificationsAsync(NotificationKinds::Toast)?.get()?.Size()? as usize)
                })();
                if let Ok(n) = n {
                    COUNT.store(n, Ordering::Relaxed);
                }
                COUNTING.store(false, Ordering::Release);
            }
        });
    }
}

/// Reads the notifications in the background, then posts `msg` to `hwnd`; the result is in
/// [`take`].
pub fn fetch(hwnd: HWND, msg: u32) {
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let notes = read().ok().flatten();
        if let Ok(mut r) = RESULT.lock() {
            *r = Some(notes);
        }
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), msg, WPARAM(0), LPARAM(0));
        }
    });
}

/// The finished read, if there is one.
pub fn take() -> Option<Option<Vec<Note>>> {
    RESULT.lock().ok().and_then(|mut r| r.take())
}

fn read() -> Result<Option<Vec<Note>>> {
    let listener = UserNotificationListener::Current()?;
    if listener.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed {
        return Ok(None);
    }
    let list = listener.GetNotificationsAsync(NotificationKinds::Toast)?.get()?;
    let mut notes: Vec<(i64, Note)> = Vec::new();
    for n in list {
        if let Some(note) = to_note(&n) {
            notes.push(note);
        }
    }
    // Newest first.
    notes.sort_by(|a, b| b.0.cmp(&a.0));
    COUNT.store(notes.len(), Ordering::Relaxed);
    Ok(Some(notes.into_iter().map(|(_, n)| n).collect()))
}

fn to_note(n: &UserNotification) -> Option<(i64, Note)> {
    let id = n.Id().ok()?;
    let (app, aumid) = match n.AppInfo() {
        Ok(info) => (
            info.DisplayInfo().and_then(|d| d.DisplayName()).map(|s| s.to_string()).unwrap_or_default(),
            info.AppUserModelId().map(|s| s.to_string()).unwrap_or_default(),
        ),
        Err(_) => (String::new(), String::new()),
    };
    let binding = n.Notification().ok()?.Visual().ok()?.GetBinding(&KnownNotificationBindings::ToastGeneric().ok()?).ok()?;
    let lines: Vec<String> = binding.GetTextElements().ok()?.into_iter().filter_map(|t| t.Text().ok().map(|s| s.to_string())).filter(|s| !s.trim().is_empty()).collect();
    let title = lines.first().cloned().unwrap_or_else(|| app.clone());
    let body = lines.iter().skip(1).map(|s| s.replace(['\r', '\n'], " ")).collect::<Vec<_>>().join(" ");
    let time = n.CreationTime().map(|t| t.UniversalTime).unwrap_or(0);
    Some((time, Note { id, app, aumid, title, body, when: when(time) }))
}

/// "4:44 PM" for today, the short date before that.
fn when(universal: i64) -> String {
    unsafe {
        let ft = FILETIME { dwLowDateTime: universal as u32, dwHighDateTime: (universal >> 32) as u32 };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        let now = windows::Win32::System::SystemInformation::GetLocalTime();
        let mut buf = [0u16; 64];
        let n = if (now.wYear, now.wMonth, now.wDay) == (local.wYear, local.wMonth, local.wDay) {
            GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut buf))
        } else {
            GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), Some(&local), w!("d MMM"), Some(&mut buf), PCWSTR::null())
        };
        String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
    }
}

/// Takes one notification out of the notification centre.
pub fn dismiss(id: u32) {
    let _ = COUNT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_sub(1)));
    if let Ok(l) = UserNotificationListener::Current() {
        let _ = l.RemoveNotification(id);
    }
}

/// Empties the notification centre: takes each of these out (Windows' own "clear all" call
/// can leave them behind), then asks it to clear anything else.
pub fn clear_all(ids: &[u32]) {
    COUNT.store(0, Ordering::Relaxed);
    if let Ok(l) = UserNotificationListener::Current() {
        for &id in ids {
            let _ = l.RemoveNotification(id);
        }
        let _ = l.ClearNotifications();
    }
}

/// Opens the app a notification came from (and takes the notification away, as Windows does).
pub fn open(note: &Note) {
    dismiss(note.id);
    if !note.aumid.is_empty() {
        crate::status::open(&format!("shell:AppsFolder\\{}", note.aumid));
    }
}

/// What the Notifications widget shows: whether reading is allowed, how many there are, and
/// the newest (with its app's logo, if it has one).
pub struct Newest {
    pub allowed: bool,
    pub count: usize,
    pub note: Option<Note>,
    pub logo: Option<(Vec<u8>, u32, u32)>,
}

/// Reads the newest notification (call off the dock's thread: it waits for Windows).
pub fn newest() -> Result<Newest> {
    let listener = UserNotificationListener::Current()?;
    if listener.GetAccessStatus()? != UserNotificationListenerAccessStatus::Allowed {
        return Ok(Newest { allowed: false, count: 0, note: None, logo: None });
    }
    let list = listener.GetNotificationsAsync(NotificationKinds::Toast)?.get()?;
    let count = list.Size()? as usize;
    let mut best: Option<(i64, UserNotification)> = None;
    for n in list {
        let t = n.CreationTime().map(|t| t.UniversalTime).unwrap_or(0);
        if best.as_ref().is_none_or(|b| t > b.0) {
            best = Some((t, n));
        }
    }
    COUNT.store(count, Ordering::Relaxed);
    let Some((_, n)) = best else { return Ok(Newest { allowed: true, count, note: None, logo: None }) };
    let note = to_note(&n).map(|(_, note)| note);
    // The app's logo: kept per app (looked up once). Windows' own logo for it if it gives one,
    // else the app's icon from the Start menu's app list.
    static LOGOS: std::sync::Mutex<Vec<(String, Option<(Vec<u8>, u32, u32)>)>> = std::sync::Mutex::new(Vec::new());
    let aumid = note.as_ref().map(|x| x.aumid.clone()).unwrap_or_default();
    let cached = LOGOS.lock().ok().and_then(|l| l.iter().find(|(a, _)| *a == aumid).map(|(_, p)| p.clone()));
    let logo = match cached {
        Some(hit) => hit,
        None => {
            let from_windows = n
                .AppInfo()
                .and_then(|i| i.DisplayInfo())
                .and_then(|d| d.GetLogo(windows::Foundation::Size { Width: 48.0, Height: 48.0 }))
                .and_then(|r| r.cast::<windows::Storage::Streams::IRandomAccessStreamReference>())
                .and_then(|r| crate::media::decode(&r))
                .ok();
            let logo = from_windows.or_else(|| (!aumid.is_empty()).then(|| crate::apps::load_icon(&format!("shell:AppsFolder\\{aumid}"), 48)).flatten());
            if let Ok(mut l) = LOGOS.lock() {
                if l.len() > 32 {
                    l.clear();
                }
                // A failed look isn't kept, so it's tried again next time.
                if logo.is_some() {
                    l.push((aumid, logo.clone()));
                }
            }
            logo
        }
    };
    Ok(Newest { allowed: true, count, note, logo })
}
