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
    DarkMode,
    NightLight,
    Snip,
    Project,
    Cast,
    Accessibility,
    LiveCaptions,
}

pub const ALL: [Tile; 11] = [
    Tile::Wifi,
    Tile::Bluetooth,
    Tile::Mute,
    Tile::Hdr,
    Tile::DarkMode,
    Tile::NightLight,
    Tile::Snip,
    Tile::Project,
    Tile::Cast,
    Tile::Accessibility,
    Tile::LiveCaptions,
];

const DEFAULT: [Tile; 6] = [Tile::Wifi, Tile::Bluetooth, Tile::Mute, Tile::Hdr, Tile::DarkMode, Tile::Snip];

impl Tile {
    fn id(self) -> &'static str {
        match self {
            Tile::Wifi => "wifi",
            Tile::Bluetooth => "bluetooth",
            Tile::Mute => "mute",
            Tile::Hdr => "hdr",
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

// ---------------------------------------------------------------- HDR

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
        paths.iter().map(|p| (p.targetInfo.adapterId, p.targetInfo.id)).collect()
    }
}

/// (supported, on) for one screen.
fn hdr_of(adapter: LUID, id: u32) -> Option<(bool, bool)> {
    unsafe {
        let mut info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
        info.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO;
        info.header.size = std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32;
        info.header.adapterId = adapter;
        info.header.id = id;
        if DisplayConfigGetDeviceInfo(&mut info.header) != 0 {
            return None;
        }
        let v = info.Anonymous.value;
        Some((v & 1 != 0, v & 2 != 0))
    }
}

/// None if no screen can do HDR; otherwise whether it's on (on any screen that can).
pub fn hdr() -> Option<bool> {
    let states: Vec<(bool, bool)> = targets().into_iter().filter_map(|(a, i)| hdr_of(a, i)).filter(|s| s.0).collect();
    if states.is_empty() { None } else { Some(states.iter().any(|s| s.1)) }
}

/// Turns HDR on or off on every screen that can do it.
pub fn set_hdr(on: bool) {
    for (adapter, id) in targets() {
        if hdr_of(adapter, id).is_some_and(|s| s.0) {
            unsafe {
                let mut set = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE::default();
                set.header.r#type = DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE;
                set.header.size = std::mem::size_of::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>() as u32;
                set.header.adapterId = adapter;
                set.header.id = id;
                set.Anonymous.value = on as u32;
                let _ = DisplayConfigSetDeviceInfo(&set.header);
            }
        }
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
