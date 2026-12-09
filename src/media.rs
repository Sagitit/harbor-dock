//! What's playing: the song, the artist, the album art and whether it's playing, from whichever
//! app Windows says is playing (Spotify, a browser, Apple Music, VLC…), and its play/pause,
//! next and previous buttons. The same source as Windows' own media controls.
//!
//! Nothing is asked over and over: Windows tells us when the playing app, the song or play/pause
//! changes (on threads of its own), the new state is kept here, and the dock is told to show it.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
use windows::Graphics::Imaging::*;
use windows::Media::Control::*;
use windows::Storage::Streams::IRandomAccessStream;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::*;

/// Posted to the controller window when what's playing changed.
pub const WM_APP_MEDIA: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 29;

/// Album art: BGRA pixels (premultiplied), width, height.
pub type Art = Arc<(Vec<u8>, u32, u32)>;

#[derive(Clone, Default)]
pub struct Now {
    pub title: String,
    pub artist: String,
    /// The app playing it (as Windows names it: "Spotify.exe", a Store app's ID…).
    pub app: String,
    pub playing: bool,
    pub can_prev: bool,
    pub can_next: bool,
    /// The app says it can jump to another point in the song (the bar can be dragged).
    pub can_seek: bool,
    pub can_toggle: bool,
    pub art: Option<Art>,
    /// The logo of the app playing it.
    pub app_icon: Option<Art>,
    /// Where the song was (seconds) at `at`, and how long it is (0: the app doesn't say).
    pub position: f64,
    pub length: f64,
    pub at: Option<std::time::Instant>,
}

impl Now {
    /// How far through the song it is now (0-1), and the seconds left; None if the app
    /// doesn't say how long the song is.
    pub fn progress(&self) -> Option<(f32, f32)> {
        if self.length < 1.0 {
            return None;
        }
        let moved = if self.playing { self.at.map_or(0.0, |t| t.elapsed().as_secs_f64()) } else { 0.0 };
        let pos = (self.position + moved).clamp(0.0, self.length);
        Some(((pos / self.length) as f32, (self.length - pos) as f32))
    }

    /// What the dock draws, as text (it's drawn again only when this changes).
    pub fn key(&self) -> String {
        format!(
            "{}|{}|{}|{}{}{}|{}",
            self.title,
            self.artist,
            self.playing,
            self.can_prev,
            self.can_next,
            self.can_toggle,
            self.art.as_ref().map_or(0, |a| Arc::as_ptr(a) as usize)
        )
    }
}

static NOW: Mutex<Option<Now>> = Mutex::new(None);
static NOTIFY: AtomicIsize = AtomicIsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
/// Windows' list of playing apps, and the one we're listening to (with its two event tokens).
static MANAGER: Mutex<Option<GlobalSystemMediaTransportControlsSessionManager>> = Mutex::new(None);
static WATCHED: Mutex<Option<(GlobalSystemMediaTransportControlsSession, [EventRegistrationToken; 3])>> = Mutex::new(None);
/// One look at a time (Windows' events come on several threads).
static LOOKING: Mutex<()> = Mutex::new(());
/// The art last read, which song it's for, and when that song was first seen (its art is read
/// again for a few seconds after that, then kept).
static ART: Mutex<Option<(String, Art, std::time::Instant)>> = Mutex::new(None);

/// What's playing now, if anything.
pub fn current() -> Option<Now> {
    NOW.lock().ok().and_then(|n| n.clone())
}

/// Starts listening (once); `notify` gets `WM_APP_MEDIA` when something changes.
pub fn start(notify: HWND) {
    NOTIFY.store(notify.0 as isize, Ordering::Relaxed);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        let _ = (|| -> Result<()> {
            let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.get()?;
            manager.CurrentSessionChanged(&TypedEventHandler::new(|_, _| {
                look();
                Ok(())
            }))?;
            manager.SessionsChanged(&TypedEventHandler::new(|_, _| {
                look();
                Ok(())
            }))?;
            if let Ok(mut m) = MANAGER.lock() {
                *m = Some(manager);
            }
            look();
            Ok(())
        })();
    });
}

/// Something a widget shows changed (from another thread): the docks draw their widgets again.
pub fn poke() {
    notify();
}

fn notify() {
    let h = NOTIFY.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(HWND(h as *mut _), WM_APP_MEDIA, WPARAM(0), LPARAM(0));
        }
    }
}

/// Reads what's playing now and tells the dock.
fn look() {
    let Ok(_one) = LOOKING.lock() else { return };
    let manager = MANAGER.lock().ok().and_then(|m| m.clone());
    let session = manager.as_ref().and_then(|m| m.GetCurrentSession().ok());
    watch(session.as_ref());
    let now = session.and_then(|s| read(&s).ok());
    // A new song (or play/pause): apps (browsers above all) often say how long it is and where it is a moment
    // after its name, without saying they did. Look again shortly (0.4, 1.2 and 4.2 s on).
    let song = now.as_ref().map(|n| format!("{}|{}|{}|{}", n.app, n.title, n.artist, n.playing));
    if let Ok(mut last) = LAST_SONG.lock() {
        if *last != song {
            last.clone_from(&song);
            if song.is_some() {
                std::thread::spawn(|| {
                    for wait in [400, 800, 3000] {
                        std::thread::sleep(std::time::Duration::from_millis(wait));
                        look();
                    }
                });
            }
        }
    }
    let mut now = now;
    if let Ok(mut n) = NOW.lock() {
        // Some apps (Zen, Firefox) go back to saying a song is 0 s long, e.g. after pause and
        // play: keep what they said before for the same song, moved on to where it is now.
        if let (Some(new), Some(old)) = (now.as_mut(), n.as_ref()) {
            let same = new.app == old.app && new.title == old.title && new.artist == old.artist;
            if same && new.length < 1.0 {
                if let Some((at, _)) = old.progress() {
                    new.length = old.length;
                    new.position = at as f64 * old.length;
                    new.at = Some(std::time::Instant::now());
                }
            }
        }
        n.clone_from(&now);
    }
    notify();
    // Playing, but the app hasn't said how long the song is: ask again every 2 s until it does.
    if now.as_ref().is_some_and(|n| n.playing && n.length < 1.0) && !ASKING.swap(true, Ordering::Relaxed) {
        std::thread::spawn(|| {
            for _ in 0..300 {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if !current().is_some_and(|n| n.playing && n.length < 1.0) {
                    break;
                }
                look();
            }
            ASKING.store(false, Ordering::Relaxed);
        });
    }
}

/// Asking every 2 s for a song's length (see `look`).
static ASKING: AtomicBool = AtomicBool::new(false);

/// The song last seen (app, title, artist, playing), to notice a new one.
static LAST_SONG: Mutex<Option<String>> = Mutex::new(None);

/// Listens to `session`'s song and play/pause changes (and no longer to the one before).
fn watch(session: Option<&GlobalSystemMediaTransportControlsSession>) {
    let Ok(mut w) = WATCHED.lock() else { return };
    let id = |s: &GlobalSystemMediaTransportControlsSession| s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
    if let (Some(old), Some(new)) = (w.as_ref(), session) {
        if old.0 == *new || id(&old.0) == id(new) {
            return;
        }
    }
    if let Some((old, [a, b, c])) = w.take() {
        let _ = old.RemoveMediaPropertiesChanged(a);
        let _ = old.RemovePlaybackInfoChanged(b);
        let _ = old.RemoveTimelinePropertiesChanged(c);
    }
    let Some(s) = session else { return };
    let a = s.MediaPropertiesChanged(&TypedEventHandler::new(|_, _| {
        // Off this thread: Windows waits for its event to be handled.
        std::thread::spawn(look);
        Ok(())
    }));
    let b = s.PlaybackInfoChanged(&TypedEventHandler::new(|_, _| {
        std::thread::spawn(look);
        Ok(())
    }));
    // Moved through the song (a seek, or the app saying where it is now).
    let c = s.TimelinePropertiesChanged(&TypedEventHandler::new(|_, _| {
        std::thread::spawn(look);
        Ok(())
    }));
    if let (Ok(a), Ok(b), Ok(c)) = (a, b, c) {
        *w = Some((s.clone(), [a, b, c]));
    }
}

fn read(s: &GlobalSystemMediaTransportControlsSession) -> Result<Now> {
    let props = s.TryGetMediaPropertiesAsync()?.get()?;
    let info = s.GetPlaybackInfo()?;
    let controls = info.Controls()?;
    let title = props.Title()?.to_string();
    let artist = props.Artist()?.to_string();
    let app = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
    let playing = info.PlaybackStatus()? == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;
    let (position, length) = timeline(s, playing).unwrap_or((0.0, 0.0));
    // The art. Apps often change the song's name first and its cover a moment later, so for a
    // few seconds after a song starts it's read again each look; then it's kept.
    let song = format!("{app}|{title}|{artist}");
    let cached = ART.lock().ok().and_then(|a| a.as_ref().filter(|(k, _, _)| *k == song).map(|(_, art, seen)| (art.clone(), *seen)));
    let settled = cached.as_ref().is_some_and(|(_, seen)| seen.elapsed().as_secs() >= 6);
    let art = if settled {
        cached.map(|(art, _)| art)
    } else {
        let seen = cached.as_ref().map_or_else(std::time::Instant::now, |(_, seen)| *seen);
        match props.Thumbnail().ok().and_then(|t| decode(&t).ok()) {
            Some(px) => {
                // The same picture as before: keep it (nothing to draw again).
                let art = match cached {
                    Some((old, _)) if *old == px => old,
                    _ => Arc::new(px),
                };
                if let Ok(mut a) = ART.lock() {
                    *a = Some((song.clone(), art.clone(), seen));
                }
                Some(art)
            }
            None => cached.map(|(art, _)| art),
        }
    };
    Ok(Now {
        title,
        artist,
        app_icon: app_icon(&app),
        app,
        playing,
        can_prev: controls.IsPreviousEnabled().unwrap_or(false),
        can_next: controls.IsNextEnabled().unwrap_or(false),
        can_seek: controls.IsPlaybackPositionEnabled().unwrap_or(false),
        can_toggle: controls.IsPlayPauseToggleEnabled().unwrap_or(false) || controls.IsPlayEnabled().unwrap_or(false) || controls.IsPauseEnabled().unwrap_or(false),
        art,
        position,
        length,
        at: Some(std::time::Instant::now()),
    })
}

/// Where the song is now and how long it is, in seconds. Apps say where it was when they last
/// said so: if it's playing, it has moved on since.
fn timeline(s: &GlobalSystemMediaTransportControlsSession, playing: bool) -> Result<(f64, f64)> {
    let t = s.GetTimelineProperties()?;
    let secs = |d: i64| d as f64 / 10_000_000.0;
    let start = secs(t.StartTime()?.Duration);
    let length = secs(t.EndTime()?.Duration) - start;
    if length < 1.0 {
        return Ok((0.0, 0.0));
    }
    let mut pos = secs(t.Position()?.Duration) - start;
    let said = t.LastUpdatedTime()?.UniversalTime;
    if playing && said > 0 {
        let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime() };
        let now = ((now.dwHighDateTime as i64) << 32) | now.dwLowDateTime as i64;
        let since = secs(now - said);
        if (0.0..length).contains(&since) {
            pos += since;
        }
    }
    Ok((pos.clamp(0.0, length), length))
}

/// The album art as small BGRA pixels (at most 160 px a side; it's drawn small).
pub fn decode(thumb: &windows::Storage::Streams::IRandomAccessStreamReference) -> Result<(Vec<u8>, u32, u32)> {
    let stream: IRandomAccessStream = thumb.OpenReadAsync()?.get()?.cast()?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.get()?;
    let (w, h) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
    if w == 0 || h == 0 {
        return Err(Error::from(E_FAIL));
    }
    let k = (160.0 / w.max(h) as f32).min(1.0);
    let (tw, th) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
    let transform = BitmapTransform::new()?;
    transform.SetScaledWidth(tw)?;
    transform.SetScaledHeight(th)?;
    transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
    let data = decoder
        .GetPixelDataTransformedAsync(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Premultiplied, &transform, ExifOrientationMode::RespectExifOrientation, ColorManagementMode::DoNotColorManage)?
        .get()?;
    let px = data.DetachPixelData()?.to_vec();
    if px.len() < (tw * th * 4) as usize {
        return Err(Error::from(E_FAIL));
    }
    Ok((px, tw, th))
}

#[derive(Clone, Copy)]
pub enum Button {
    Previous,
    PlayPause,
    Next,
}

/// Presses one of the playing app's buttons (off the dock's thread: it waits for the app).
pub fn press(b: Button) {
    std::thread::spawn(move || {
        let Some(s) = MANAGER.lock().ok().and_then(|m| m.as_ref().and_then(|m| m.GetCurrentSession().ok())) else { return };
        let _ = match b {
            Button::Previous => s.TrySkipPreviousAsync().and_then(|a| a.get()),
            Button::PlayPause => s.TryTogglePlayPauseAsync().and_then(|a| a.get()),
            Button::Next => s.TrySkipNextAsync().and_then(|a| a.get()),
        };
    });
}

/// Jumps the playing song to `seconds` in (off the dock's thread: it waits for the app).
pub fn seek(seconds: f64) {
    std::thread::spawn(move || {
        let Some(s) = MANAGER.lock().ok().and_then(|m| m.as_ref().and_then(|m| m.GetCurrentSession().ok())) else { return };
        // The app counts from where its timeline starts, in 100 ns steps.
        let start = s.GetTimelineProperties().and_then(|t| t.StartTime()).map(|t| t.Duration).unwrap_or(0);
        let _ = s.TryChangePlaybackPositionAsync(start + (seconds * 10_000_000.0) as i64).and_then(|a| a.get());
        // Read where the song really is, so the bar goes back if the app didn't move it.
        for wait in [500, 1500] {
            std::thread::sleep(std::time::Duration::from_millis(wait));
            look();
        }
    });
}

/// Brings the playing app to the front (or, a Store app with no window open, opens it).
pub fn open_player() {
    let Some(now) = current() else { return };
    if now.app.is_empty() || crate::apps::focus_app(&now.app) {
        return;
    }
    if !now.app.to_ascii_lowercase().ends_with(".exe") {
        crate::apps::launch(&format!("shell:AppsFolder\\{}", now.app), "");
    }
}

/// Where a playing app's logo comes from.
#[derive(Debug, PartialEq)]
enum IconSource {
    /// A program: the logo of the running program by this name.
    Process(String),
    /// A Store app (or another registered app ID): its entry in the shell's app list.
    Shell(String),
    None,
}

fn icon_source(app: &str) -> IconSource {
    let app = app.trim();
    if app.is_empty() {
        IconSource::None
    } else if app.to_ascii_lowercase().ends_with(".exe") {
        IconSource::Process(app.to_string())
    } else {
        IconSource::Shell(format!("shell:AppsFolder\\{app}"))
    }
}

/// The full path of a running program, found by its file name.
fn process_path(exe: &str) -> Option<String> {
    use windows::Win32::System::Diagnostics::ToolHelp::*;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(exe) {
                    if let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, e.th32ProcessID) {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
                            found = Some(String::from_utf16_lossy(&buf[..len as usize]));
                        }
                        let _ = CloseHandle(h);
                    }
                    if found.is_some() {
                        break;
                    }
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// The playing app's logo (kept per app: looking it up is slow).
fn app_icon(app: &str) -> Option<Art> {
    static CACHE: Mutex<Vec<(String, Option<Art>)>> = Mutex::new(Vec::new());
    if let Some(hit) = CACHE.lock().ok().and_then(|c| c.iter().find(|(a, _)| a == app).map(|(_, i)| i.clone())) {
        return hit;
    }
    let path = match icon_source(app) {
        IconSource::Process(exe) => process_path(&exe),
        IconSource::Shell(p) => Some(p),
        IconSource::None => None,
    };
    let icon = path.and_then(|p| crate::apps::load_icon(&p, 64)).map(Arc::new);
    if let Ok(mut c) = CACHE.lock() {
        if c.len() > 16 {
            c.clear();
        }
        c.push((app.to_string(), icon.clone()));
    }
    icon
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_source_by_app_kind() {
        assert_eq!(icon_source("Spotify.exe"), IconSource::Process("Spotify.exe".into()));
        assert_eq!(icon_source("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), IconSource::Shell("shell:AppsFolder\\SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify".into()));
        assert_eq!(icon_source(""), IconSource::None);
    }
}
