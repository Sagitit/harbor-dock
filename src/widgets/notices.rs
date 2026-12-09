//! Notifications: a bell with how many notifications are waiting in Windows' notification
//! centre; wider, the newest one's app logo, and (if switched on) its title. Read every 5 s
//! on a thread of its own while the dock shows.

use super::paint::{Face, measure, paint};
use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use windows::UI::Composition::CompositionDrawingSurface;
use windows::core::*;

/// The count on the bell: nothing for none, "99+" past 99.
pub fn count_label(n: usize) -> String {
    match n {
        0 => String::new(),
        1..=99 => n.to_string(),
        _ => "99+".into(),
    }
}

/// What was last read.
#[derive(Clone, Default)]
struct Seen {
    read: bool,
    allowed: bool,
    count: usize,
    app: String,
    title: String,
    /// Which notification (to tell when the newest one changes).
    id: u32,
    logo: Option<std::sync::Arc<(Vec<u8>, u32, u32)>>,
}

static SEEN: Mutex<Option<Seen>> = Mutex::new(None);
static WANTED: AtomicUsize = AtomicUsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);

fn start() {
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        loop {
            if WANTED.load(Ordering::Relaxed) == 0 {
                STARTED.store(false, Ordering::Relaxed);
                return;
            }
            if super::dock_shown() {
                if let Ok(n) = crate::notes::newest() {
                    let changed = SEEN.lock().map(|mut s| {
                        let old = s.clone().unwrap_or_default();
                        let id = n.note.as_ref().map_or(0, |x| x.id);
                        if old.read && old.allowed == n.allowed && old.count == n.count && old.id == id {
                            return false;
                        }
                        *s = Some(Seen {
                            read: true,
                            allowed: n.allowed,
                            count: n.count,
                            app: n.note.as_ref().map(|x| x.app.clone()).unwrap_or_default(),
                            title: n.note.as_ref().map(|x| x.title.clone()).unwrap_or_default(),
                            id,
                            logo: n.logo.map(std::sync::Arc::new),
                        });
                        true
                    });
                    if changed.unwrap_or(false) {
                        crate::media::poke();
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    });
}

pub struct NoticesWidget {
    seen: Seen,
    text: bool,
}

impl Default for NoticesWidget {
    fn default() -> Self {
        WANTED.fetch_add(1, Ordering::Relaxed);
        NoticesWidget { seen: Seen::default(), text: false }
    }
}

impl Drop for NoticesWidget {
    fn drop(&mut self) {
        WANTED.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Widget for NoticesWidget {
    fn id(&self) -> WidgetId {
        WidgetId::Notices
    }

    fn update(&mut self, cfg: &Config) -> bool {
        start();
        if let Some(s) = SEEN.lock().ok().and_then(|s| s.clone()) {
            self.seen = s;
        }
        self.text = cfg.notices_text;
        true
    }

    fn key(&self, _ctx: &Ctx) -> String {
        let s = &self.seen;
        format!("{}|{}|{}|{}|{}|{}", s.read, s.allowed, s.count, s.id, self.text, s.logo.is_some())
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let s = ctx.s;
        let (pad, size) = (14.0 * s, 13.0 * s);
        let seen = &self.seen;
        let label = count_label(seen.count);
        let bell_w = 22.0 * s;
        let count_w = if label.is_empty() { 0.0 } else { measure(ctx, &label, Face::Bold, size).ceil() + 6.0 * s };
        let base = 2.0 * pad + bell_w + count_w;
        let has_newest = seen.count > 0 && (seen.logo.is_some() || !seen.title.is_empty());
        let logo_side = 22.0 * s;
        let with_logo = base + 10.0 * s + logo_side;
        let title = if self.text { seen.title.clone() } else { String::new() };
        let title_w = if title.is_empty() { 0.0 } else { measure(ctx, &title, Face::Text, size).ceil().min(260.0 * s) };
        let full = with_logo + if title_w > 0.0 { 8.0 * s + title_w } else { 0.0 };
        let min = base.ceil();
        let max = (520.0 * s).max(min);
        let natural = if has_newest { if title_w > 0.0 { full } else { with_logo } } else { base };
        let w = ctx.width.unwrap_or(natural).clamp(min, max).round();
        let show_logo = has_newest && w + 0.5 >= with_logo;
        let show_title = show_logo && title_w > 0.0 && w >= with_logo + 8.0 * s + 40.0 * s;
        let used = if show_title { w.min(full) } else if show_logo { with_logo } else { base };
        let (hover, pressed) = (ctx.hover == Some(0), ctx.pressed == Some(0));
        let dim = if seen.allowed || !seen.read { 0.96 } else { 0.5 };
        paint(ctx, surface, w, |p| {
            if hover {
                p.hover(4.0 * s, w - 4.0 * s, pressed)?;
            }
            let mid = (p.h / 2.0).round();
            let mut x = ((w - used) / 2.0 + pad).round();
            // A bell (with a dot of the accent when there are some).
            p.text("\u{EA8F}", x, mid, x + bell_w + 4.0 * s, Face::Icon, 17.0 * s, p.ink(), dim)?;
            x += bell_w;
            if !label.is_empty() {
                x += 6.0 * s;
                p.text(&label, x, mid, x + count_w, Face::Bold, size, p.ink(), dim)?;
                x += count_w - 6.0 * s;
            }
            if show_logo {
                x += 10.0 * s;
                match seen.logo.as_deref() {
                    Some(logo) => p.image(logo, x, mid - logo_side / 2.0, logo_side, 5.0 * s)?,
                    None => p.round(x, mid - logo_side / 2.0, x + logo_side, mid + logo_side / 2.0, 5.0 * s, p.ink(), 0.15)?,
                }
                x += logo_side;
                if show_title {
                    x += 8.0 * s;
                    p.text(&title, x, mid, w - pad, Face::Text, size, p.ink(), 0.9)?;
                }
            }
            Ok(())
        })?;
        Ok(Drawn { w, zones: vec![[0.0, w]], min, max })
    }

    fn click(&mut self, _zone: usize) {
        // Win+N: Windows' notification centre.
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
        };
        let keys = [key(VK_LWIN, false), key(VK_N, false), key(VK_N, true), key(VK_LWIN, true)];
        unsafe {
            SendInput(&keys, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn tip(&self, _zone: usize) -> String {
        let s = &self.seen;
        if s.read && !s.allowed {
            return "Can't read notifications: allow it in Windows Settings \u{2192} Privacy \u{2192} Notifications".into();
        }
        match s.count {
            0 => "No notifications".into(),
            n => {
                let what = if n == 1 { "1 notification".to_string() } else { format!("{n} notifications") };
                if s.app.is_empty() {
                    what
                } else if self.text && !s.title.is_empty() {
                    format!("{what} \u{B7} newest: {}: {}", s.app, s.title)
                } else {
                    format!("{what} \u{B7} newest from {}", s.app)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_label_caps() {
        assert_eq!(count_label(0), "");
        assert_eq!(count_label(5), "5");
        assert_eq!(count_label(99), "99");
        assert_eq!(count_label(150), "99+");
    }
}
