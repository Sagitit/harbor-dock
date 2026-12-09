//! "Up next" in the calendar: the next event in your Windows calendar.

/// An event coming up.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub title: String,
    /// Minutes from now until it starts (negative: it has started).
    pub mins: i64,
    /// Its start, on your clock.
    pub hour: u32,
    pub minute: u32,
    /// 0: today, 1: tomorrow, ...
    pub days: i64,
    pub all_day: bool,
}

/// When it is, in a few words: "4:05 PM · in 23 min", "Tomorrow 9:00 AM", "All day today".
pub fn when(e: &Event) -> String {
    if e.all_day {
        return match e.days {
            d if d <= 0 => "All day today".into(),
            1 => "All day tomorrow".into(),
            d => format!("All day · in {d} days"),
        };
    }
    let (h12, ampm) = match e.hour {
        0 => (12, "AM"),
        h @ 1..=11 => (h, "AM"),
        12 => (12, "PM"),
        h => (h - 12, "PM"),
    };
    let time = format!("{h12}:{:02} {ampm}", e.minute);
    match e.days {
        d if d <= 0 => match e.mins {
            m if m <= 0 => format!("{time} · now"),
            m if m < 60 => format!("{time} · in {m} min"),
            m => format!("{time} · in {} h", m / 60),
        },
        1 => format!("Tomorrow {time}"),
        d => format!("In {d} days · {time}"),
    }
}

/// An event as Windows gives it (100-nanosecond ticks since 1601, UTC).
#[derive(Clone)]
struct Raw {
    title: String,
    start: i64,
    all_day: bool,
}

/// The last read: when, and what it found (None: no access or nothing coming).
static CACHE: std::sync::Mutex<Option<(std::time::Instant, Option<Raw>)>> = std::sync::Mutex::new(None);
static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The next event (or the one going on now), from the last read. Asks Windows again in the
/// background when the last read is over a minute old; `hwnd` gets `msg` when it's done.
pub fn upcoming(hwnd: windows::Win32::Foundation::HWND, msg: u32) -> Option<Event> {
    let cached = CACHE.lock().ok().and_then(|c| c.clone());
    let stale = cached.as_ref().is_none_or(|(at, _)| at.elapsed().as_secs() >= 60);
    if stale && !BUSY.swap(true, std::sync::atomic::Ordering::SeqCst) {
        let h = hwnd.0 as isize;
        std::thread::spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let found = read().ok().flatten();
            if let Ok(mut c) = CACHE.lock() {
                *c = Some((std::time::Instant::now(), found));
            }
            BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(windows::Win32::Foundation::HWND(h as *mut _), msg, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(0));
            }
        });
    }
    let raw = cached?.1?;
    Some(describe(&raw, now_ticks()))
}

fn now_ticks() -> i64 {
    let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    // 1601 to 1970, in ticks.
    116_444_736_000_000_000 + d.as_nanos() as i64 / 100
}

/// Ticks to a date and time on your clock (or in UTC, for all-day events, which Windows keeps
/// at midnight UTC).
fn clock(ticks: i64, local: bool) -> windows::Win32::Foundation::SYSTEMTIME {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut out = SYSTEMTIME::default();
    unsafe {
        let _ = FileTimeToSystemTime(&ft, &mut utc);
        if !local || SystemTimeToTzSpecificLocalTime(None, &utc, &mut out).is_err() {
            out = utc;
        }
    }
    out
}

/// Days since a fixed day, for counting days between dates.
fn day_number(t: &windows::Win32::Foundation::SYSTEMTIME) -> i64 {
    let (y, m, d) = (t.wYear as i64, t.wMonth as i64, t.wDay as i64);
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy
}

fn describe(r: &Raw, now: i64) -> Event {
    let start = clock(r.start, !r.all_day);
    let today = clock(now, true);
    Event {
        title: r.title.clone(),
        mins: (r.start - now).div_euclid(600_000_000),
        hour: start.wHour as u32,
        minute: start.wMinute as u32,
        days: day_number(&start) - day_number(&today),
        all_day: r.all_day,
    }
}

/// Asks Windows for the next event in the coming week (or one going on now).
fn read() -> windows::core::Result<Option<Raw>> {
    use windows::ApplicationModel::Appointments::*;
    use windows::Foundation::{DateTime, TimeSpan};
    let store = AppointmentManager::RequestStoreAsync(AppointmentStoreAccessType::AllCalendarsReadOnly)?.get()?;
    let now = now_ticks();
    let day = 864_000_000_000i64;
    let opts = FindAppointmentsOptions::new()?;
    let props = opts.FetchProperties()?;
    props.Append(&AppointmentProperties::Subject()?)?;
    props.Append(&AppointmentProperties::StartTime()?)?;
    props.Append(&AppointmentProperties::Duration()?)?;
    props.Append(&AppointmentProperties::AllDay()?)?;
    opts.SetMaxCount(50)?;
    let found = store
        .FindAppointmentsAsyncWithOptions(DateTime { UniversalTime: now - day }, TimeSpan { Duration: 8 * day }, &opts)?
        .get()?;
    let mut best: Option<Raw> = None;
    for a in found {
        let start = a.StartTime()?.UniversalTime;
        let length = a.Duration()?.Duration;
        // Not the ones that are over.
        if start + length <= now {
            continue;
        }
        let r = Raw { title: a.Subject()?.to_string(), start, all_day: a.AllDay()? };
        // Timed events before all-day ones on the same day; otherwise the soonest.
        let key = |r: &Raw| (r.start, r.all_day);
        if best.as_ref().is_none_or(|b| key(&r) < key(b)) {
            best = Some(r);
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(mins: i64, hour: u32, minute: u32, days: i64, all_day: bool) -> Event {
        Event { title: "Design review".into(), mins, hour, minute, days, all_day }
    }

    #[test]
    fn soon_says_how_many_minutes() {
        assert_eq!(when(&ev(23, 16, 5, 0, false)), "4:05 PM · in 23 min");
    }

    #[test]
    fn later_today_says_how_many_hours() {
        assert_eq!(when(&ev(150, 9, 0, 0, false)), "9:00 AM · in 2 h");
    }

    #[test]
    fn started_says_now() {
        assert_eq!(when(&ev(-5, 12, 0, 0, false)), "12:00 PM · now");
    }

    #[test]
    fn tomorrow_and_later_days() {
        assert_eq!(when(&ev(900, 0, 30, 1, false)), "Tomorrow 12:30 AM");
        assert_eq!(when(&ev(4000, 14, 15, 3, false)), "In 3 days · 2:15 PM");
    }

    #[test]
    fn all_day_events() {
        assert_eq!(when(&ev(-60, 0, 0, 0, true)), "All day today");
        assert_eq!(when(&ev(600, 0, 0, 1, true)), "All day tomorrow");
        assert_eq!(when(&ev(5000, 0, 0, 4, true)), "All day · in 4 days");
    }
}
