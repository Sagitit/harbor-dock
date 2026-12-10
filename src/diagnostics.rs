//! Opt-in, session-only support information.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

const MAX_EVENTS: usize = 128;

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
    session: u64,
    probes: u64,
    started: Option<Instant>,
    windows_build: Option<u32>,
    events: VecDeque<String>,
}

impl Recording {
    fn start(&mut self, windows_build: Option<u32>) {
        self.active = true;
        self.session += 1;
        self.probes = 0;
        self.started = Some(Instant::now());
        self.windows_build = windows_build;
        self.events.clear();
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
        let mut text = format!("Harbor Dock {} support log\r\nWindows build {build}\r\n\r\n", env!("CARGO_PKG_VERSION"));
        if self.events.is_empty() {
            text.push_str("Open Harbor Dock Quick Settings while recording to collect brightness details.\r\n");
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

pub fn status() -> (bool, bool) {
    RECORDING.lock().map(|log| (log.active, log.started.is_some())).unwrap_or_default()
}

pub fn toggle() {
    if let Ok(mut log) = RECORDING.lock() {
        if log.active {
            log.active = false;
        } else {
            log.start(windows_build());
        }
    }
}

pub fn report() -> Option<String> {
    RECORDING.lock().ok()?.report()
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
    fn recording_requires_consent_and_rejects_late_probe_results() {
        let mut log = Recording::default();
        assert!(log.begin_brightness(BrightnessScope::AllDisplays, 1).is_none());
        assert!(log.report().is_none());

        log.start(Some(26300));
        let first = log.begin_brightness(BrightnessScope::AllDisplays, 1).unwrap();
        log.record(first, BrightnessEvent::Reading(1));
        log.active = false;
        log.record(first, BrightnessEvent::Finished { sliders: 1, applied: true });
        assert!(!log.report().unwrap().contains("1 slider"));

        log.start(Some(26300));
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
        log.start(None);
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
