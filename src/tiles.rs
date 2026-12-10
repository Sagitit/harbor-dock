//! The buttons Quick Settings can show, which ones you chose, and what each does.
//!
//! Your choice is kept in `quick-tiles.txt` next to the settings file, one name per line.

use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tile {
    Wifi,
    Bluetooth,
    Mute,
    Hdr,
    PowerMode,
    DarkMode,
    NightLight,
    Snip,
    Project,
    Cast,
    Accessibility,
    LiveCaptions,
}

pub const ALL: [Tile; 12] = [
    Tile::Wifi,
    Tile::Bluetooth,
    Tile::Mute,
    Tile::Hdr,
    Tile::PowerMode,
    Tile::DarkMode,
    Tile::NightLight,
    Tile::Snip,
    Tile::Project,
    Tile::Cast,
    Tile::Accessibility,
    Tile::LiveCaptions,
];

const DEFAULT: [Tile; 7] = [Tile::Wifi, Tile::Bluetooth, Tile::Mute, Tile::Hdr, Tile::DarkMode, Tile::Snip, Tile::PowerMode];

impl Tile {
    fn id(self) -> &'static str {
        match self {
            Tile::Wifi => "wifi",
            Tile::Bluetooth => "bluetooth",
            Tile::Mute => "mute",
            Tile::Hdr => "hdr",
            Tile::PowerMode => "power-mode",
            Tile::DarkMode => "dark-mode",
            Tile::NightLight => "night-light",
            Tile::Snip => "snip",
            Tile::Project => "project",
            Tile::Cast => "cast",
            Tile::Accessibility => "accessibility",
            Tile::LiveCaptions => "live-captions",
        }
    }

    /// The Segoe Fluent Icons glyph, or None for a tile that shows a word instead (HDR).
    pub fn glyph(self) -> Option<&'static str> {
        Some(match self {
            Tile::Wifi => "\u{E701}",
            Tile::Bluetooth => "\u{E702}",
            Tile::Mute => "\u{E767}",
            Tile::Hdr => return None,
            Tile::PowerMode => "\u{E945}",
            Tile::DarkMode => "\u{E790}",
            Tile::NightLight => "\u{E708}",
            Tile::Snip => "\u{E8C6}",
            Tile::Project => "\u{E7F4}",
            Tile::Cast => "\u{EC15}",
            Tile::Accessibility => "\u{E776}",
            Tile::LiveCaptions => "\u{ED1E}",
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Tile::Wifi => "Wi-Fi",
            Tile::Bluetooth => "Bluetooth",
            Tile::Mute => "Mute",
            Tile::Hdr => "HDR",
            Tile::PowerMode => "Power mode",
            Tile::DarkMode => "Dark mode",
            Tile::NightLight => "Night light",
            Tile::Snip => "Screen snip",
            Tile::Project => "Project",
            Tile::Cast => "Cast",
            Tile::Accessibility => "Accessibility",
            Tile::LiveCaptions => "Live captions",
        }
    }

    /// Where a right-click (or a click on a tile that only opens something) goes.
    pub fn page(self) -> &'static str {
        match self {
            Tile::Wifi => "ms-settings:network-wifi",
            Tile::Bluetooth => "ms-settings:bluetooth",
            Tile::Mute => "ms-settings:sound",
            Tile::Hdr => "ms-settings:display-hdr",
            Tile::PowerMode => "ms-settings:powersleep",
            Tile::DarkMode => "ms-settings:colors",
            Tile::NightLight => "ms-settings:nightlight",
            Tile::Snip => "ms-screenclip:",
            Tile::Project => "ms-settings-displays-topology:projection",
            Tile::Cast => "ms-settings-connectabledevices:devicediscovery",
            Tile::Accessibility => "ms-settings:easeofaccess",
            Tile::LiveCaptions => "LiveCaptions.exe",
        }
    }
}

/// Opens what [`Tile::page`] names: a Windows page, or a program that comes with Windows
/// (from the system folder, never by bare name).
pub fn open_page(page: &str) {
    if page.ends_with(".exe") {
        crate::apps::launch(&crate::apps::system_program(page), "");
    } else {
        crate::status::open(page);
    }
}

fn file() -> std::path::PathBuf {
    crate::config::config_dir().join("quick-tiles.txt")
}

/// The tiles you chose, in order.
pub fn chosen() -> Vec<Tile> {
    let Ok(text) = std::fs::read_to_string(file()) else { return DEFAULT.to_vec() };
    parse(&text)
}

fn parse(text: &str) -> Vec<Tile> {
    let mut out: Vec<Tile> = Vec::new();
    for line in text.lines() {
        if let Some(t) = ALL.iter().copied().find(|t| t.id() == line.trim()) {
            if !out.contains(&t) {
                out.push(t);
            }
        }
    }
    out
}

pub fn save(tiles: &[Tile]) {
    let text: String = tiles.iter().map(|t| format!("{}\n", t.id())).collect();
    crate::config::write_if_changed(&file(), &text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_mode_is_a_regular_tile_with_a_stable_saved_id() {
        assert!(DEFAULT.contains(&Tile::PowerMode));
        assert_eq!(parse("wifi\npower-mode\nmute\npower-mode\n"), [Tile::Wifi, Tile::PowerMode, Tile::Mute]);
        assert_eq!(parse("wifi\nmute\n"), [Tile::Wifi, Tile::Mute]);
    }

    #[test]
    fn wide_color_support_does_not_make_an_hdr_tile() {
        let active = |flags, mode| reported_hdr(flags, mode).map(|state| state.active);
        assert_eq!(active(0b0100_0011, Some(1)), None);
        assert_eq!(active(0b0001_0001, Some(0)), Some(false));
        assert_eq!(active(0b0001_0011, Some(2)), Some(true));
        assert_eq!(active(0b0111, None), None);
        assert_eq!(active(0b0001, None), Some(false));
        assert_eq!(active(0b0011, None), Some(true));
    }

    #[test]
    fn hdr_preference_survives_a_temporary_sdr_signal() {
        let state = reported_hdr(0b0011_0001, Some(0)).unwrap();
        assert!(!state.active);
        assert_eq!(state.configured, Some(true));
        assert_eq!(state.setter, SET_HDR_STATE);
        assert_eq!(reported_hdr(0b0001, None).unwrap().configured, None);
    }
}

// ---------------------------------------------------------------- HDR

// The pinned windows crate predates the HDR-specific Windows 11 display configuration packets.
const GET_ADVANCED_COLOR_INFO_2: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(15);
const SET_HDR_STATE: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(16);

#[repr(C)]
#[derive(Default)]
struct AdvancedColorInfo2 {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    flags: u32,
    color_encoding: u32,
    bits_per_channel: u32,
    active_color_mode: u32,
}

struct HdrState {
    active: bool,
    configured: Option<bool>,
    setter: DISPLAYCONFIG_DEVICE_INFO_TYPE,
}

fn reported_hdr(flags: u32, active_color_mode: Option<u32>) -> Option<HdrState> {
    const HDR_SUPPORTED: u32 = 1 << 4;
    const HDR_USER_ENABLED: u32 = 1 << 5;
    const HDR_MODE: u32 = 2;
    const ADVANCED_COLOR_SUPPORTED: u32 = 1;
    const ADVANCED_COLOR_ENABLED: u32 = 1 << 1;
    const WIDE_COLOR_ENFORCED: u32 = 1 << 2;
    match active_color_mode {
        Some(mode) => (flags & HDR_SUPPORTED != 0).then_some(HdrState {
            active: mode == HDR_MODE,
            configured: Some(flags & HDR_USER_ENABLED != 0),
            setter: SET_HDR_STATE,
        }),
        None => (flags & (ADVANCED_COLOR_SUPPORTED | WIDE_COLOR_ENFORCED) == ADVANCED_COLOR_SUPPORTED)
            .then_some(HdrState {
                active: flags & ADVANCED_COLOR_ENABLED != 0,
                configured: None,
                setter: DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE,
            }),
    }
}

/// Every screen that's on, as (adapter, target), from Windows' display setup.
fn targets() -> Vec<(LUID, u32)> {
    unsafe {
        let (mut np, mut nm) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
            return Vec::new();
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
            return Vec::new();
        }
        paths.truncate(np as usize);
        paths.iter().filter(|p| p.targetInfo.targetAvailable.as_bool()).map(|p| (p.targetInfo.adapterId, p.targetInfo.id)).collect()
    }
}

/// The current HDR state and the matching setter, if this screen supports HDR.
fn hdr_of(adapter: LUID, id: u32) -> Option<HdrState> {
    unsafe {
        let mut info2 = AdvancedColorInfo2 {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: GET_ADVANCED_COLOR_INFO_2,
                size: std::mem::size_of::<AdvancedColorInfo2>() as u32,
                adapterId: adapter,
                id,
            },
            ..Default::default()
        };
        if DisplayConfigGetDeviceInfo(&mut info2.header) == 0 {
            return reported_hdr(info2.flags, Some(info2.active_color_mode));
        }

        let mut info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
        info.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
        info.header.size = std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32;
        info.header.adapterId = adapter;
        info.header.id = id;
        if DisplayConfigGetDeviceInfo(&mut info.header) != 0 {
            return None;
        }
        reported_hdr(info.Anonymous.value, None)
    }
}

/// None if no screen can do HDR; otherwise whether it's on (on any screen that can).
pub fn hdr() -> Option<bool> {
    let mut states = targets().into_iter().filter_map(|(a, i)| hdr_of(a, i).map(|state| state.active));
    let first = states.next()?;
    Some(first || states.any(|on| on))
}

/// Turns HDR on or off on every screen that can do it.
pub fn set_hdr(on: bool) {
    for (adapter, id) in targets() {
        let Some(state) = hdr_of(adapter, id) else { continue };
        // Battery policy can suspend the signal while the user's HDR setting stays on.
        if state.configured == Some(on) {
            continue;
        }
        // The HDR-specific and legacy setters have the same header and one-bit payload.
        let mut set = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE::default();
        set.header.r#type = state.setter;
        set.header.size = std::mem::size_of::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>() as u32;
        set.header.adapterId = adapter;
        set.header.id = id;
        set.Anonymous.value = on as u32;
        let code = unsafe { DisplayConfigSetDeviceInfo(&set.header) };
        use crate::diagnostics::{self, Operation, Outcome};
        let outcome = if code == 0 { Outcome::Succeeded } else { Outcome::WindowsError(code as u32) };
        diagnostics::record_operation(Operation::Hdr, outcome);
    }
}

// ---------------------------------------------------------------- dark mode

const PERSONALIZE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

pub fn dark_mode() -> bool {
    unsafe {
        let mut v = 1u32;
        let mut size = 4u32;
        let ok = RegGetValueW(HKEY_CURRENT_USER, PERSONALIZE, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as *mut _), Some(&mut size));
        ok.is_ok() && v == 0
    }
}

/// Switches apps and Windows itself to dark (or light), as Settings > Colours does.
pub fn set_dark_mode(dark: bool) {
    unsafe {
        let v = (!dark) as u32;
        for name in [w!("AppsUseLightTheme"), w!("SystemUsesLightTheme")] {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, PERSONALIZE, name, REG_DWORD.0, Some(&v as *const _ as *const _), 4);
        }
    }
    // Tell every window the colours changed: away from the UI, since each window may take a
    // while to answer (the panel shows the new state straight away meanwhile).
    std::thread::spawn(|| unsafe {
        let topic = w!("ImmersiveColorSet");
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(topic.as_ptr() as isize), SMTO_ABORTIFHUNG, 200, None);
    });
}
