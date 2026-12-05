//! What the dock's status area shows next to the tray icons: the time and date, and whether
//! you're online, how loud the sound is, and the battery. Clicking opens Windows' own panels.

use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::Win32::Globalization::*;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::*;
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Power::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::*;

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Net {
    #[default]
    Offline,
    Wired,
    Wifi,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct State {
    pub time: String,
    pub date: String,
    pub long_date: String,
    pub net: Net,
    /// Volume 0..1 and muted.
    pub volume: Option<(f32, bool)>,
    /// Battery percent and plugged in; None on PCs without a battery.
    pub battery: Option<(u8, bool)>,
}

impl State {
    /// The Segoe Fluent Icons glyphs for network, sound and battery, in that order.
    pub fn glyphs(&self) -> Vec<String> {
        let mut g = vec![
            match self.net {
                Net::Wifi => "\u{E701}",
                Net::Wired => "\u{E839}",
                Net::Offline => "\u{F384}",
            }
            .to_string(),
        ];
        if let Some((v, muted)) = self.volume {
            g.push(
                if muted || v <= 0.001 {
                    "\u{E74F}"
                } else if v < 0.34 {
                    "\u{E993}"
                } else if v < 0.67 {
                    "\u{E994}"
                } else {
                    "\u{E995}"
                }
                .to_string(),
            );
        }
        if let Some((pct, plugged)) = self.battery {
            let step = ((pct as u32 + 5) / 10).min(10);
            let base = if plugged { 0xEBAB } else { 0xEBA0 };
            g.push(char::from_u32(base + step).unwrap_or('\u{EBA0}').to_string());
        }
        g
    }

    /// Words for the system icons' tooltip.
    pub fn system_tip(&self) -> String {
        let mut parts = vec![match self.net {
            Net::Wifi => "Wi-Fi connected".to_string(),
            Net::Wired => "Ethernet connected".to_string(),
            Net::Offline => "No internet".to_string(),
        }];
        if let Some((v, muted)) = self.volume {
            parts.push(if muted { "Sound muted".to_string() } else { format!("Volume {}%", (v * 100.0).round()) });
        }
        if let Some((pct, plugged)) = self.battery {
            parts.push(format!("Battery {pct}%{}", if plugged { " (plugged in)" } else { "" }));
        }
        parts.join("  ·  ")
    }
}

/// Reads everything now.
pub fn read() -> State {
    let (time, date, long_date) = clock();
    State { time, date, long_date, net: network(), volume: volume(), battery: battery() }
}

/// Show seconds in the clock (from the settings).
pub static SECONDS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn clock() -> (String, String, String) {
    unsafe {
        let mut buf = [0u16; 128];
        let fmt = |n: i32, buf: &[u16]| String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize]);
        let n = GetTimeFormatEx(PCWSTR::null(), if SECONDS.load(std::sync::atomic::Ordering::Relaxed) { TIME_FORMAT_FLAGS(0) } else { TIME_NOSECONDS }, None, PCWSTR::null(), Some(&mut buf));
        let time = fmt(n, &buf);
        let n = GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null());
        let date = fmt(n, &buf);
        let n = GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, None, PCWSTR::null(), Some(&mut buf), PCWSTR::null());
        let long_date = fmt(n, &buf);
        (time, date, long_date)
    }
}

fn network() -> Net {
    unsafe {
        let mut index = 0u32;
        // Which connection would reach the internet (8.8.8.8)? None: offline.
        if GetBestInterface(u32::from_ne_bytes([8, 8, 8, 8]), &mut index) != 0 {
            return Net::Offline;
        }
        let mut row = MIB_IF_ROW2 { InterfaceIndex: index, ..Default::default() };
        if GetIfEntry2(&mut row).is_err() {
            return Net::Wired;
        }
        // IF_TYPE_IEEE80211
        if row.Type == 71 { Net::Wifi } else { Net::Wired }
    }
}

fn battery() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    // 128: no battery; 255: unknown.
    if s.BatteryFlag & 128 != 0 || s.BatteryFlag == 255 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some((s.BatteryLifePercent, s.ACLineStatus == 1))
}

thread_local! {
    /// The speakers' volume control, looked up again now and then (the default device can change).
    static SPEAKERS: RefCell<Option<(IAudioEndpointVolume, Instant)>> = const { RefCell::new(None) };
}

fn speakers() -> Option<IAudioEndpointVolume> {
    SPEAKERS.with(|s| {
        let mut s = s.borrow_mut();
        if s.as_ref().is_none_or(|(_, t)| t.elapsed() > Duration::from_secs(10)) {
            *s = unsafe {
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eMultimedia))
                    .and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None))
                    .ok()
                    .map(|v| (v, Instant::now()))
            };
        }
        s.as_ref().map(|(v, _)| v.clone())
    })
}

/// Volume 0..1 and whether it's muted.
pub fn volume() -> Option<(f32, bool)> {
    let v = speakers()?;
    unsafe { Some((v.GetMasterVolumeLevelScalar().ok()?, v.GetMute().ok()?.as_bool())) }
}

/// Sets the volume (0..1); any sound above zero also unmutes.
pub fn set_volume(level: f32) {
    let Some(v) = speakers() else { return };
    unsafe {
        let _ = v.SetMasterVolumeLevelScalar(level.clamp(0.0, 1.0), std::ptr::null());
        if level > 0.0 {
            let _ = v.SetMute(false, std::ptr::null());
        }
    }
}

pub fn set_mute(muted: bool) {
    if let Some(v) = speakers() {
        unsafe {
            let _ = v.SetMute(muted, std::ptr::null());
        }
    }
}

/// Battery percent and plugged in; None on PCs without a battery.
pub fn battery_now() -> Option<(u8, bool)> {
    battery()
}

/// Turns the volume up or down by `delta` (0..1 scale); turning it up also unmutes.
pub fn change_volume(delta: f32) {
    let Some(v) = speakers() else { return };
    unsafe {
        let now = v.GetMasterVolumeLevelScalar().unwrap_or(0.0);
        let _ = v.SetMasterVolumeLevelScalar((now + delta).clamp(0.0, 1.0), std::ptr::null());
        if delta > 0.0 {
            let _ = v.SetMute(false, std::ptr::null());
        }
    }
}

/// Opens a Windows page or panel by its address, e.g. "ms-actioncenter:".
pub fn open(uri: &str) {
    let wide: Vec<u16> = uri.encode_utf16().chain(Some(0)).collect();
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL);
    }
}
