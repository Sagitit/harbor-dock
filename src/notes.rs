//! Windows' notifications, for the list above the calendar: reading them, dismissing one or
//! all, and opening the app one came from.
//!
//! Windows lets any app you run read the notifications in its notification centre (the
//! "UserNotificationListener"); it can turn that off in Settings > Privacy > Notifications.

use std::sync::Mutex;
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
    if let Ok(l) = UserNotificationListener::Current() {
        let _ = l.RemoveNotification(id);
    }
}

/// Empties the notification centre.
pub fn clear_all() {
    if let Ok(l) = UserNotificationListener::Current() {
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
