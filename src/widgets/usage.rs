//! Codex and Claude Code quota widgets.

use super::paint::{Face, measure, paint};
use super::usage_data::UsageWindow;
use super::usage_source::{Provider, Reading, unix_now};
use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use crate::menu::Entry;
use std::borrow::Cow;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use windows::UI::Composition::CompositionDrawingSurface;
use windows::core::Result;

const HELP: usize = 1;
const DONE: usize = 2;
const PERIODS: [(u64, &str); 2] = [(300, "5-hour"), (10_080, "Weekly")];
const CLAUDE_HELPER: &str = include_str!("../../docs/claude-usage-statusline.ps1");
const CLAUDE_POWERSHELL_OPTIONS: &str = " -NonInteractive -ExecutionPolicy RemoteSigned";
const CLAUDE_POLICY_GUIDE: &str = "If you used the dock's earlier example, replace only its statusLine command with the one above. RemoteSigned applies to this PowerShell process. If your organization uses Group Policy to block the helper, ask your administrator about a permitted status line helper.\r\n\r\n";

pub(super) struct UsageWidget {
    provider: Provider,
    source: Arc<Mutex<Reading>>,
    reading: Reading,
    logo: Option<(Vec<u8>, u32, u32)>,
    page: Option<usize>,
    wide: bool,
}

impl UsageWidget {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider, source: provider.subscribe(), reading: Reading::Loading,
            logo: installed_logo(provider), page: None, wide: false,
        }
    }

    fn name(&self) -> &'static str {
        match self.provider {
            Provider::Codex => "Codex",
            Provider::Claude => "Claude",
        }
    }

    fn message(&self) -> &'static str {
        match (&self.reading, self.provider) {
            (Reading::Loading, _) => "Reading usage…",
            (Reading::MissingCli, _) => "Codex CLI is required",
            (Reading::MissingSnapshot, _) => "Waiting for a Claude Code reading",
            (Reading::Unavailable, Provider::Codex) => "Check Codex CLI sign-in or connection",
            (Reading::Unavailable, Provider::Claude) => "No Claude Code usage available",
            (Reading::Ready(_), _) => "Waiting for the next usage reading",
        }
    }
}

fn quota_windows(reading: &Reading, now: u64) -> [Option<&UsageWindow>; PERIODS.len()] {
    let Reading::Ready(snapshot) = reading else { return [None; PERIODS.len()] };
    let mut slots = PERIODS.map(|(minutes, _)| snapshot.active(now).find(|window| window.minutes == Some(minutes)));
    let preferred = slots;
    let other = snapshot.active(now).filter(|window| !preferred.iter().flatten().any(|chosen| std::ptr::eq(*chosen, *window)));
    for (slot, window) in slots.iter_mut().filter(|slot| slot.is_none()).zip(other) {
        *slot = Some(window);
    }
    slots
}

fn quota_label(period: usize, window: Option<&UsageWindow>) -> Cow<'static, str> {
    let Some(window) = window else { return PERIODS[period].1.into() };
    match window.minutes {
        None => "Usage".into(),
        Some(minutes) => {
            if let Some((_, label)) = PERIODS.iter().find(|(known, _)| *known == minutes) {
                return (*label).into();
            }
            let (length, unit) = if minutes.is_multiple_of(1440) {
                (minutes / 1440, 'd')
            } else if minutes.is_multiple_of(60) {
                (minutes / 60, 'h')
            } else {
                (minutes, 'm')
            };
            format!("{length}{unit}").into()
        }
    }
}

fn compact_page(page: Option<usize>, windows: &[Option<&UsageWindow>; PERIODS.len()]) -> usize {
    // Start on the available quota when a plan only reports the weekly limit.
    page.unwrap_or_else(|| usize::from(windows[0].is_none() && windows[1].is_some()))
}

struct UsageLayout {
    w: f32,
    min: f32,
    max: f32,
    wide: bool,
}

fn layout(width: Option<f32>, chrome: f32, text: f32, track_gap: f32, s: f32) -> UsageLayout {
    let min = (chrome + text + 7.0 * s).ceil();
    // Stacked rows share the same horizontal space. Leave 26 DIPs for each progress track.
    let stacked = (chrome + text + 2.0 * track_gap + 26.0 * s).ceil();
    let max = (248.0 * s).ceil().max(stacked);
    let w = width.unwrap_or(stacked).round().clamp(min, max);
    UsageLayout { w, min, max, wide: w >= stacked }
}

fn installed_logo(provider: Provider) -> Option<(Vec<u8>, u32, u32)> {
    // The Windows shell supplies app artwork from installed packages. No logo files are bundled.
    let app = match provider {
        Provider::Codex => r"shell:AppsFolder\OpenAI.Codex_2p2nqsd0c76g0!App",
        Provider::Claude => r"shell:AppsFolder\Claude_pzs8sxrjxfjjc!Claude",
    };
    crate::apps::load_icon(app, 48).or_else(|| {
        let Provider::Claude = provider else { return None };
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        [local.join("AnthropicClaude").join("Claude.exe"), local.join("Programs").join("Claude").join("Claude.exe")]
            .iter().filter(|path| path.is_file())
            .find_map(|path| crate::apps::load_icon(&path.to_string_lossy(), 48))
    })
}

impl Widget for UsageWidget {
    fn id(&self) -> WidgetId {
        match self.provider {
            Provider::Codex => WidgetId::CodexUsage,
            Provider::Claude => WidgetId::ClaudeUsage,
        }
    }

    fn update(&mut self, _cfg: &Config) -> bool {
        self.reading = self.source.lock().unwrap_or_else(|e| e.into_inner()).clone();
        true
    }

    fn key(&self, _ctx: &Ctx) -> String {
        let used = quota_windows(&self.reading, unix_now()).map(|window| window.map(|window| (window.minutes, window.used)));
        format!("{:?}|{used:?}", self.page)
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let windows = quota_windows(&self.reading, unix_now());
        let labels: [_; PERIODS.len()] = std::array::from_fn(|i| quota_label(i, windows[i]));
        let selected = compact_page(self.page, &windows);
        let s = ctx.s;
        let (pad, logo_side, track_gap) = (12.0 * s, 20.0 * s, 8.0 * s);
        let (label_size, value_size) = (11.5 * s, 12.5 * s);
        let brand = if self.logo.is_some() { logo_side } else { measure(ctx, self.name(), Face::Bold, value_size).ceil() };
        let first = pad + brand + 8.0 * s;
        let label_width = labels.iter().map(|label| measure(ctx, label, Face::Text, label_size)).fold(0.0, f32::max).ceil();
        let value_width = ["99.9%", "100%", "N/A"].iter().map(|value| measure(ctx, value, Face::Bold, value_size)).fold(0.0, f32::max).ceil();
        let UsageLayout { w, min, max, wide } = layout(ctx.width, first + pad, label_width + value_width, track_gap, s);
        let right = w - pad;
        let wide_track_left = first + label_width + track_gap;
        let wide_track_width = right - value_width - track_gap - wide_track_left;
        let visible = if wide { 0..PERIODS.len() } else { selected..selected + 1 };
        let accent = usage_accent(ctx.light);
        paint(ctx, surface, w, |p| {
            if ctx.hover == Some(0) {
                p.hover(0.0, w, ctx.pressed == Some(0))?;
            }
            let ink = p.ink();
            let mid = ctx.h / 2.0;
            if let Some(logo) = &self.logo {
                p.image(logo, pad, mid - logo_side / 2.0, logo_side, 0.0)?;
            } else {
                p.text(self.name(), pad, mid, pad + brand + s, Face::Bold, value_size, ink, 0.96)?;
            }
            for (position, period) in visible.enumerate() {
                let label = &labels[period];
                let window = windows[period];
                let value = window.map_or_else(|| "N/A".into(), |window| percentage(window.used));
                let value_text_width = measure(ctx, &value, Face::Bold, value_size);
                let value_left = right - value_text_width;
                let (text_y, label_x, label_right, value_x, track_x, track_y, track_width) = if wide {
                    let row_y = mid + (position as f32 - 0.5) * 20.0 * s;
                    let label_text_width = measure(ctx, label, Face::Text, label_size);
                    let label_x = first + (label_width - label_text_width) / 2.0;
                    let value_x = right - (value_width + value_text_width) / 2.0;
                    (row_y, label_x, wide_track_left - 4.0 * s, value_x, wide_track_left, row_y, wide_track_width)
                } else {
                    (mid - 4.5 * s, first, value_left - 3.0 * s, value_left, first, mid + 7.0 * s, right - first - 15.0 * s)
                };
                p.text(label, label_x, text_y, label_right, Face::Text, label_size, ink, 0.74)?;
                p.text(&value, value_x, text_y, right + s, Face::Bold, value_size, ink, if window.is_some() { 0.96 } else { 0.65 })?;
                if let Some(window) = window {
                    p.centered_bar(track_x, track_y, track_width, window.used as f32 / 100.0, accent)?;
                }
                if !wide {
                    let dot = 2.5 * s;
                    for i in 0..PERIODS.len() {
                        let x = right - dot - (PERIODS.len() - 1 - i) as f32 * 5.5 * s;
                        p.round(x, track_y - dot / 2.0, x + dot, track_y + dot / 2.0, dot / 2.0, ink, if i == period { 0.84 } else { 0.26 })?;
                    }
                }
            }
            Ok(())
        })?;
        self.wide = wide;
        Ok(Drawn { w, zones: vec![[0.0, w]], min, max, form: if wide { 2 } else { 1 }, page: if wide { 0 } else { selected as u32 } })
    }

    fn scroll(&mut self, steps: i32) -> bool {
        if self.wide { return false; }
        let selected = compact_page(self.page, &quota_windows(&self.reading, unix_now()));
        let next = super::pages::scrolled(selected, PERIODS.len(), steps);
        if next == selected { return false; }
        self.page = Some(next);
        true
    }

    fn click(&mut self, _zone: usize) {}

    fn list(&self, _open: bool) -> Option<Vec<Entry>> {
        let now = unix_now();
        let mut entries = vec![Entry::Header(self.id().title().into())];
        if let Reading::Ready(snapshot) = &self.reading {
            for (i, window) in snapshot.active(now).enumerate() {
                let window_name = window.minutes.map_or_else(|| format!("Usage window {}", i + 1), window_title);
                let reset = window.resets_at.map_or_else(
                    || "Reset time unavailable".into(),
                    |reset| format!("Resets in {}", duration(reset.saturating_sub(now), true)),
                );
                entries.push(Entry::Meter {
                    title: format!("{window_name}  ·  {} used", percentage(window.used)),
                    detail: reset,
                    fraction: window.used as f32 / 100.0,
                });
            }
            if entries.len() == 1 {
                entries.push(Entry::Label(self.message().into()));
            }
            let elapsed = now.saturating_sub(snapshot.observed_at);
            entries.push(Entry::Separator);
            entries.push(Entry::Label(if elapsed < 60 {
                "Reading saved just now".into()
            } else {
                format!("Reading saved {} ago", duration(elapsed, false))
            }));
        } else {
            entries.push(Entry::Label(self.message().into()));
            if !matches!(self.reading, Reading::Loading) {
                entries.push(Entry::item(HELP, "Setup instructions", Some('\u{E897}')));
            }
        }
        entries.push(Entry::item(DONE, "Done", Some('\u{E73E}')));
        Some(entries)
    }

    fn picked(&mut self, id: usize) {
        if id == HELP {
            open_setup(self.id());
        }
    }

    fn tip(&self, _zone: usize) -> String {
        let windows = quota_windows(&self.reading, unix_now());
        let selected = compact_page(self.page, &windows);
        let visible = if self.wide { 0..PERIODS.len() } else { selected..selected + 1 };
        let mut tip = self.id().title().to_owned();
        for period in visible {
            let window = windows[period];
            let label = quota_label(period, window);
            let usage = window.map_or_else(|| "unavailable".into(), |window| format!("{} used", percentage(window.used)));
            tip.push_str(&format!(" · {label} {usage}"));
        }
        if !self.wide {
            tip.push_str(" · Scroll to switch");
        }
        tip
    }
}

pub(crate) fn open_setup(id: WidgetId) {
    let result = (|| -> io::Result<PathBuf> {
        let dir = usage_dir()?;
        std::fs::create_dir_all(&dir)?;
        let (name, text) = match id {
            WidgetId::CodexUsage => ("Codex Usage.txt", String::from(
                "Codex Usage\r\n\r\nInstall a current Codex CLI and sign in with ChatGPT. Make codex.exe available through your Windows PATH, or use the standard global npm installation. Restart Not Another Dock after installing the CLI or changing PATH.\r\n\r\nTurn on Codex Usage in Settings > Widgets. The dock requests your quota windows from the CLI while the dock is visible. Click the widget for reset countdowns.\r\n\r\nCodex App Server documentation\r\nhttps://learn.chatgpt.com/docs/app-server#6-rate-limits-chatgpt\r\n",
            )),
            WidgetId::ClaudeUsage => {
                let script = dir.join("claude-usage-statusline.ps1");
                write_setup_file(&script, CLAUDE_HELPER)?;
                refresh_claude_helper();
                let settings = serde_json::json!({"statusLine": {"type": "command", "command": format!("powershell.exe -NoLogo -NoProfile{CLAUDE_POWERSHELL_OPTIONS} -File \"{}\"", script.display())}});
                ("Claude Usage.txt", format!(
                    "Claude Usage\r\n\r\nIf you have no status line, add the statusLine entry below to your Claude Code user settings. Merge it into the existing JSON to keep your preferences.\r\n\r\n{settings:#}\r\n\r\n{CLAUDE_POLICY_GUIDE}If you already have a custom status line, keep its command. A PowerShell status line can call the helper with -StatusLineJson $json -SnapshotOnly after reading the Claude Code JSON into $json.\r\n\r\nHelper: {}\r\n\r\nTurn on Claude Usage in Settings > Widgets. Claude Code provides subscription usage after the first response in an eligible session. The helper saves the 5-hour and 7-day percentages, reset timestamps and observation time locally. Click the widget for reset countdowns and the age of the last reading.\r\n\r\nClaude Code status line documentation\r\nhttps://code.claude.com/docs/en/statusline#available-data\r\n", script.display(),
                ))
            }
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "Unknown usage widget")),
        };
        let guide = dir.join(name);
        if id == WidgetId::ClaudeUsage {
            let mut saved = String::new();
            if std::fs::File::open(&guide).and_then(|file| file.take(8192).read_to_string(&mut saved)).is_ok() {
                let original = text.replace(CLAUDE_POWERSHELL_OPTIONS, "").replace(CLAUDE_POLICY_GUIDE, "")
                    .replace("have a custom status line", "have a status line");
                if saved == original {
                    std::fs::write(&guide, &text)?;
                }
            }
        }
        write_setup_file(&guide, &text)?;
        Ok(guide)
    })();
    match result {
        Ok(guide) => crate::status::open(&guide.to_string_lossy()),
        Err(_) => unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
            use windows::core::w;
            MessageBoxW(None, w!("The usage setup guide couldn’t be saved in your Windows user profile."), w!("Not Another Dock"), MB_OK | MB_ICONWARNING);
        },
    }
}

fn usage_dir() -> io::Result<PathBuf> {
    // An unpackaged Claude Code session must be able to see the helper exported by the Store build.
    Ok(std::env::var_os("USERPROFILE").map(PathBuf::from).filter(|dir| dir.is_absolute())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Windows user profile unavailable"))?
        .join(".not-another-dock").join("usage"))
}

pub(super) fn refresh_claude_helper() {
    let Ok(dir) = usage_dir() else { return };
    let path = dir.join("claude-usage-statusline.ps1");
    let is_previous = || -> Option<()> {
        let mut text = String::new();
        std::fs::File::open(&path).ok()?.take(8193).read_to_string(&mut text).ok()?;
        if text.len() > 8192 { return None; }
        let text = text.replace("\r\n", "\n");
        let digest = crate::update::sha256(text.as_bytes())?;
        // Replace only the exact prior helper shipped by the dock, preserving customized scripts.
        let previous = crate::update::parse_sha256("eab1be778c104dde69826e191b3fe3ff3b27ec5c4e65940ae15fd644fe0aac95")?;
        (digest == previous).then_some(())
    };
    if is_previous().is_none() { return; }
    let temp = dir.join(format!(".claude-usage-{}.tmp", std::process::id()));
    let Ok(mut file) = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp) else { return };
    let written = file.write_all(CLAUDE_HELPER.as_bytes()).is_ok();
    drop(file);
    if written && is_previous().is_some() && std::fs::rename(&temp, &path).is_ok() { return; }
    let _ = std::fs::remove_file(&temp);
}

fn write_setup_file(path: &Path, text: &str) -> io::Result<()> {
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => file.write_all(text.as_bytes()),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists && path.is_file() => Ok(()),
        Err(err) => Err(err),
    }
}

fn percentage(used: f64) -> String {
    if used.fract() == 0.0 {
        format!("{used:.0}%")
    } else {
        format!("{:.1}%", (used * 10.0).floor() / 10.0)
    }
}

fn window_title(minutes: u64) -> String {
    if minutes.is_multiple_of(1440) {
        format!("{}-day window", minutes / 1440)
    } else if minutes.is_multiple_of(60) {
        format!("{}-hour window", minutes / 60)
    } else {
        format!("{minutes}-minute window")
    }
}

fn duration(seconds: u64, round_up: bool) -> String {
    let minutes = if round_up { seconds.div_ceil(60) } else { seconds / 60 };
    match minutes {
        0..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h {}m", minutes / 60, minutes % 60),
        _ => format!("{}d {}h", minutes / 1440, minutes / 60 % 24),
    }
}

fn usage_accent(light: bool) -> (f32, f32, f32) {
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    let kind = if light { UIColorType::AccentDark1 } else { UIColorType::AccentLight2 };
    UISettings::new().and_then(|settings| settings.GetColorValue(kind)).map_or((0.30, 0.62, 0.91), |color| {
        (color.R as f32 / 255.0, color.G as f32 / 255.0, color.B as f32 / 255.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::usage_data::Snapshot;

    fn window(minutes: u64, reset: u64) -> UsageWindow {
        UsageWindow { minutes: Some(minutes), used: 42.0, resets_at: Some(reset) }
    }

    #[test]
    fn stacked_periods_fit_at_the_width_of_one_row_with_a_readable_bar() {
        let compact = layout(Some(136.0), 40.0, 55.0, 8.0, 1.0);
        let wide = layout(Some(137.0), 40.0, 55.0, 8.0, 1.0);
        assert!(!compact.wide);
        assert!(wide.wide);
        assert_eq!(layout(Some(1.0), 40.0, 55.0, 8.0, 1.0).w, 102.0);
        assert_eq!(layout(None, 40.0, 55.0, 8.0, 1.0).w, 137.0);
    }

    #[test]
    fn weekly_only_starts_on_weekly_and_expired_values_are_unavailable() {
        let reading = Reading::Ready(Snapshot { observed_at: 1, windows: vec![window(300, 100), window(10_080, 200)] });
        let both = quota_windows(&reading, 99);
        assert!(both.iter().all(Option::is_some));
        let weekly_only = quota_windows(&reading, 100);
        assert!(weekly_only[0].is_none());
        assert!(weekly_only[1].is_some());
        assert_eq!(compact_page(None, &weekly_only), 1);
        assert_eq!(compact_page(Some(0), &weekly_only), 0);
        assert!(quota_windows(&reading, 200).iter().all(Option::is_none));
    }

    #[test]
    fn a_reported_duration_and_an_unlabelled_window_fill_the_usage_slots() {
        let reading = Reading::Ready(Snapshot {
            observed_at: 1,
            windows: vec![window(15, 100), UsageWindow { minutes: None, used: 73.0, resets_at: None }],
        });
        let [first, second] = quota_windows(&reading, 10);
        assert_eq!(quota_label(0, first), "15m");
        assert_eq!(first.unwrap().used, 42.0);
        assert_eq!(quota_label(1, second), "Usage");
        assert_eq!(second.unwrap().used, 73.0);
    }

    #[test]
    fn wheel_wraps_compact_pages_but_does_not_page_wide_widgets() {
        let reading = Reading::Ready(Snapshot { observed_at: 1, windows: vec![window(300, u64::MAX), window(10_080, u64::MAX)] });
        let mut widget = UsageWidget {
            provider: Provider::Codex, source: Arc::new(Mutex::new(reading.clone())),
            reading, logo: None, page: None, wide: false,
        };
        assert!(widget.scroll(1));
        assert_eq!(widget.page, Some(1));
        assert!(widget.scroll(1));
        assert_eq!(widget.page, Some(0));
        assert!(widget.scroll(-1));
        assert_eq!(widget.page, Some(1));
        widget.wide = true;
        assert!(!widget.scroll(1));
        assert_eq!(widget.page, Some(1));
    }
}
