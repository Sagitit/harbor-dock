//! Opt-in support recording and delivery.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

const MAX_EVENTS: usize = 128;
const ENDPOINT: Option<&str> = option_env!("HARBOR_DIAGNOSTICS_ENDPOINT");
pub const WM_APP_DELIVERY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 83;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Delivery {
    #[default]
    Idle,
    Empty,
    Sending,
    Sent,
    Failed,
}

#[derive(Clone, Copy)]
pub enum Operation {
    AppLaunch, ExplorerLaunch, QuickSettings, Hdr, PowerMode, Wifi, Bluetooth,
    AudioOutput, Microphone, AudioDevice, Graphics, Settings, Weather, Stocks, Updater,
}

impl Operation {
    fn label(self) -> &'static str {
        match self {
            Self::AppLaunch => "app-launch",
            Self::ExplorerLaunch => "explorer-launch",
            Self::QuickSettings => "quick-settings",
            Self::Hdr => "hdr",
            Self::PowerMode => "power-mode",
            Self::Wifi => "wifi",
            Self::Bluetooth => "bluetooth",
            Self::AudioOutput => "audio-output",
            Self::Microphone => "microphone",
            Self::AudioDevice => "audio-device",
            Self::Graphics => "graphics",
            Self::Settings => "settings",
            Self::Weather => "weather",
            Self::Stocks => "stocks",
            Self::Updater => "updater",
        }
    }
}

#[derive(Clone, Copy)]
pub enum Outcome {
    Started,
    Succeeded,
    Unavailable,
    Failed,
    WindowsError(u32),
    Enabled,
    Disabled,
    RecoveryNeeded,
}

impl Outcome {
    pub fn availability(available: bool) -> Self {
        if available { Self::Succeeded } else { Self::Unavailable }
    }

    pub fn result(succeeded: bool) -> Self {
        if succeeded { Self::Succeeded } else { Self::Failed }
    }

    pub fn windows_result(result: windows::core::Result<()>) -> Self {
        result.map_or_else(|error| Self::WindowsError(error.code().0 as u32), |_| Self::Succeeded)
    }
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Started => f.write_str("started"),
            Self::Succeeded => f.write_str("succeeded"),
            Self::Unavailable => f.write_str("unavailable"),
            Self::Failed => f.write_str("failed"),
            Self::WindowsError(code) => write!(f, "failed (0x{code:08X})"),
            Self::Enabled => f.write_str("enabled"),
            Self::Disabled => f.write_str("disabled"),
            Self::RecoveryNeeded => f.write_str("recovery needed"),
        }
    }
}

pub struct Activity {
    session: u64,
    operation: Operation,
}

pub fn delivery_available() -> bool {
    !cfg!(feature = "store") && ENDPOINT.is_some_and(|url| url.starts_with("https://") && url.ends_with("/v1/reports"))
}

#[derive(Clone, Copy)]
pub enum BrightnessScope {
    Disabled,
    CurrentDisplay,
    AllDisplays,
}

#[derive(Clone, Copy)]
pub enum BrightnessError {
    MonitorCount(u32),
    NoPhysicalMonitor,
    MonitorHandles(u32),
    Read(u32),
    InvalidRange,
}

impl std::fmt::Display for BrightnessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MonitorCount(code) => write!(f, "GetNumberOfPhysicalMonitorsFromHMONITOR failed (0x{code:08X})"),
            Self::NoPhysicalMonitor => f.write_str("Windows returned no physical monitors"),
            Self::MonitorHandles(code) => write!(f, "GetPhysicalMonitorsFromHMONITOR failed (0x{code:08X})"),
            Self::Read(code) => write!(f, "GetMonitorBrightness failed (0x{code:08X})"),
            Self::InvalidRange => f.write_str("monitor returned an invalid brightness range or value"),
        }
    }
}

pub enum BrightnessEvent {
    Reading(usize),
    Result { display: usize, error: Option<BrightnessError> },
    Finished { sliders: usize, applied: bool },
}

#[derive(Clone, Copy)]
pub struct Probe {
    session: u64,
    number: u64,
}

#[derive(Default)]
struct Recording {
    active: bool,
    send_when_stopped: bool,
    delivery: Delivery,
    session: u64,
    probes: u64,
    started: Option<Instant>,
    windows_build: Option<u32>,
    events: VecDeque<String>,
}

impl Recording {
    fn start(&mut self, windows_build: Option<u32>, send_when_stopped: bool) {
        if self.delivery == Delivery::Sending {
            return;
        }
        self.active = true;
        self.send_when_stopped = send_when_stopped;
        self.delivery = Delivery::Idle;
        self.session += 1;
        self.probes = 0;
        self.started = Some(Instant::now());
        self.windows_build = windows_build;
        self.events.clear();
    }

    fn stop(&mut self) -> Option<String> {
        if !std::mem::take(&mut self.active) || !self.send_when_stopped {
            return None;
        }
        if self.events.is_empty() {
            self.delivery = Delivery::Empty;
            return None;
        }
        self.delivery = Delivery::Sending;
        self.report()
    }

    fn discard(&mut self) {
        if self.active {
            self.active = false;
            self.send_when_stopped = false;
            self.started = None;
            self.events.clear();
        }
    }

    fn record_operation(&mut self, operation: Operation, outcome: Outcome) {
        if self.active {
            let event = format!("App {} {outcome}", operation.label());
            let previous = self.events.back().and_then(|line| line.split_once(" ms  ")).map(|(_, detail)| detail);
            if previous != Some(event.as_str()) {
                self.push(event);
            }
        }
    }

    fn begin_activity(&mut self, operation: Operation) -> Option<Activity> {
        if !self.active {
            return None;
        }
        self.record_operation(operation, Outcome::Started);
        Some(Activity { session: self.session, operation })
    }

    fn finish_activity(&mut self, activity: Activity, outcome: Outcome) {
        if activity.session == self.session {
            self.record_operation(activity.operation, outcome);
        }
    }

    fn finish_delivery(&mut self, sent: bool) {
        self.delivery = if sent { Delivery::Sent } else { Delivery::Failed };
    }

    fn push(&mut self, line: String) {
        if self.events.len() == MAX_EVENTS {
            self.events.pop_front();
        }
        let elapsed = self.started.map_or(0, |start| start.elapsed().as_millis());
        self.events.push_back(format!("+{elapsed} ms  {line}"));
    }

    fn begin_brightness(&mut self, scope: BrightnessScope, displays: usize) -> Option<Probe> {
        if !self.active {
            return None;
        }
        self.probes += 1;
        let probe = Probe { session: self.session, number: self.probes };
        let scope = match scope {
            BrightnessScope::Disabled => "disabled in Settings",
            BrightnessScope::CurrentDisplay => "current display",
            BrightnessScope::AllDisplays => "all displays",
        };
        self.push(format!("Quick Settings brightness #{} requested ({scope}, {displays} display(s), DDC/CI)", probe.number));
        Some(probe)
    }

    fn record(&mut self, probe: Probe, event: BrightnessEvent) {
        // A slow driver can respond after recording stops or a new recording starts.
        if !self.active || probe.session != self.session {
            return;
        }
        let detail = match event {
            BrightnessEvent::Reading(display) => format!("display {display} – querying brightness"),
            BrightnessEvent::Result { display, error: None } => format!("display {display} – brightness control available"),
            BrightnessEvent::Result { display, error: Some(error) } => format!("display {display} – {error}"),
            BrightnessEvent::Finished { sliders, applied: true } => format!("finished with {sliders} slider(s) available"),
            BrightnessEvent::Finished { applied: false, .. } => "finished after a newer Quick Settings request".to_string(),
        };
        self.push(format!("Quick Settings brightness #{} {detail}", probe.number));
    }

    fn report(&self) -> Option<String> {
        self.started?;
        let build = self.windows_build.map_or_else(|| "unavailable".to_string(), |n| n.to_string());
        let mut text = format!("Not Another Dock {} support log\r\nWindows build {build}\r\n\r\n", env!("CARGO_PKG_VERSION"));
        if self.events.is_empty() {
            text.push_str("Reproduce the issue in Not Another Dock while recording to collect app diagnostics.\r\n");
        } else {
            for line in &self.events {
                text.push_str(line);
                text.push_str("\r\n");
            }
        }
        Some(text)
    }
}

static RECORDING: LazyLock<Mutex<Recording>> = LazyLock::new(|| Mutex::new(Recording::default()));

pub fn status() -> (bool, bool, Delivery) {
    RECORDING.lock().map(|log| (log.active, log.started.is_some(), log.delivery)).unwrap_or_default()
}

pub fn toggle(controller: windows::Win32::Foundation::HWND) {
    let Ok(mut log) = RECORDING.lock() else { return };
    if !log.active {
        log.start(windows_build(), delivery_available());
        return;
    }
    if let Some(report) = log.stop() {
        let controller = controller.0 as isize;
        let worker = std::thread::Builder::new().name("diagnostics-delivery".into()).spawn(move || {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
            let sent = ENDPOINT.is_some_and(|url| crate::net::post_support_log(url, &report).is_ok());
            if let Ok(mut log) = RECORDING.lock() {
                log.finish_delivery(sent);
            }
            if controller != 0 {
                unsafe { let _ = PostMessageW(HWND(controller as *mut _), WM_APP_DELIVERY, WPARAM(0), LPARAM(0)); }
            }
        });
        if worker.is_err() {
            log.finish_delivery(false);
        }
    }
}

pub fn report() -> Option<String> {
    RECORDING.lock().ok()?.report()
}

pub fn discard() {
    if let Ok(mut log) = RECORDING.lock() {
        log.discard();
    }
}

pub fn record_operation(operation: Operation, outcome: Outcome) {
    if let Ok(mut log) = RECORDING.lock() {
        log.record_operation(operation, outcome);
    }
}

pub fn begin_activity(operation: Operation) -> Option<Activity> {
    RECORDING.lock().ok()?.begin_activity(operation)
}

pub fn finish_activity(activity: Option<Activity>, outcome: Outcome) {
    if let Some(activity) = activity && let Ok(mut log) = RECORDING.lock() {
        log.finish_activity(activity, outcome);
    }
}

pub fn begin_brightness(scope: BrightnessScope, displays: usize) -> Option<Probe> {
    RECORDING.lock().ok()?.begin_brightness(scope, displays)
}

pub fn record_brightness(probe: Option<Probe>, event: BrightnessEvent) {
    if let Some(probe) = probe && let Ok(mut log) = RECORDING.lock() {
        log.record(probe, event);
    }
}

fn windows_build() -> Option<u32> {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    let mut value = [0u16; 16];
    let mut bytes = std::mem::size_of_val(&value) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(value.as_mut_ptr().cast()),
            Some(&mut bytes),
        ).ok().ok()?;
    }
    let end = value.iter().position(|&c| c == 0)?;
    String::from_utf16(&value[..end]).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_events_require_consent_and_discard_blocks_upload_and_late_completions() {
        let mut log = Recording::default();
        assert!(log.begin_activity(Operation::Weather).is_none());
        log.record_operation(Operation::Graphics, Outcome::Failed);
        assert!(log.report().is_none());

        log.start(None, true);
        let unfinished = log.begin_activity(Operation::Weather).unwrap();
        log.discard();
        assert!(log.stop().is_none());
        assert!(log.report().is_none());

        log.start(None, true);
        log.finish_activity(unfinished, Outcome::Failed);
        log.record_operation(Operation::Graphics, Outcome::WindowsError(0x887A0007));
        let report = log.stop().unwrap();
        assert!(!report.contains("weather"));
        assert!(report.contains("App graphics failed (0x887A0007)"));
    }

    #[test]
    fn only_stopping_an_opted_in_nonempty_recording_prepares_delivery() {
        let mut log = Recording::default();
        let exercise_brightness = |log: &mut Recording| {
            log.begin_brightness(BrightnessScope::AllDisplays, 1).unwrap();
        };
        assert!(log.stop().is_none());
        log.start(Some(26300), false);
        exercise_brightness(&mut log);
        assert!(log.stop().is_none());
        assert!(log.report().is_some());

        log.start(Some(26300), true);
        assert!(log.stop().is_none());
        assert_eq!(log.delivery, Delivery::Empty);

        log.start(Some(26300), true);
        exercise_brightness(&mut log);
        let report = log.stop().unwrap();
        assert!(!log.active);
        assert_eq!(log.delivery, Delivery::Sending);
        assert!(log.stop().is_none());
        log.start(None, false);
        assert!(!log.active);
        log.finish_delivery(false);
        assert_eq!(log.delivery, Delivery::Failed);
        assert_eq!(log.report(), Some(report));

        log.start(None, true);
        exercise_brightness(&mut log);
        assert!(log.stop().is_some());
        log.finish_delivery(true);
        assert_eq!(log.delivery, Delivery::Sent);
    }

    #[test]
    fn recording_requires_consent_and_rejects_late_probe_results() {
        let mut log = Recording::default();
        assert!(log.begin_brightness(BrightnessScope::AllDisplays, 1).is_none());
        assert!(log.report().is_none());

        log.start(Some(26300), false);
        let first = log.begin_brightness(BrightnessScope::AllDisplays, 1).unwrap();
        log.record(first, BrightnessEvent::Reading(1));
        log.stop();
        log.record(first, BrightnessEvent::Finished { sliders: 1, applied: true });
        assert!(!log.report().unwrap().contains("1 slider"));

        log.start(Some(26300), false);
        log.record(first, BrightnessEvent::Reading(9));
        let current = log.begin_brightness(BrightnessScope::Disabled, 0).unwrap();
        log.record(current, BrightnessEvent::Finished { sliders: 0, applied: true });
        let report = log.report().unwrap();
        assert!(report.contains("disabled in Settings"));
        assert!(report.contains("Windows build 26300"));
        assert!(!report.contains("display 9"));
    }

    #[test]
    fn report_keeps_recent_results_with_numeric_errors() {
        let mut log = Recording::default();
        log.start(None, false);
        let probe = log.begin_brightness(BrightnessScope::CurrentDisplay, 1).unwrap();
        for display in 1..=MAX_EVENTS + 1 {
            log.record(probe, BrightnessEvent::Result { display, error: Some(BrightnessError::Read(0xC0262582)) });
        }
        let report = log.report().unwrap();
        assert_eq!(report.matches("GetMonitorBrightness").count(), MAX_EVENTS);
        assert!(report.contains("display 2"));
        assert!(!report.contains("display 1 –"));
        assert!(report.contains("0xC0262582"));
    }
}
