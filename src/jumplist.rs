//! Apps' jump lists (Steam's Library, Store, Friends…; recent items), read from where Windows
//! keeps them, so the dock's own menu can show them in its own style.
//!
//! Apps hand their lists to Windows, which saves each one as a .customDestinations-ms file:
//! categories of ordinary shortcuts. We read those and match them to the app by program.


use windows::Win32::System::Com::StructuredStorage::{PropVariantToBoolean, PropVariantToStringAlloc};
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};
use windows::Win32::UI::Shell::*;
use windows::core::*;

const PKEY_TITLE: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0xF29F85E0_4FF9_1068_AB91_08002B27B3D9), pid: 2 };
const PKEY_SEPARATOR: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 6 };
/// {00021401-0000-0000-C000-000000000046}: a shortcut follows.
const SHELL_LINK: [u8; 16] = [0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46];
const MAX_PER_GROUP: usize = 8;

#[derive(Clone, Debug)]
pub struct Task {
    pub title: String,
    pub path: String,
    pub args: String,
    pub dir: String,
}

#[derive(Clone, Debug)]
pub enum Line {
    /// A category's name ("Recent"); the app's tasks have none.
    Group(String),
    Task(Task),
    Separator,
}

/// The jump list of the app whose program is `exe_name` (e.g. "steam.exe"), if it has one.
pub fn for_program(exe_name: &str) -> Vec<Line> {
    let exe_name = exe_name.to_lowercase();
    if exe_name.is_empty() {
        return Vec::new();
    }
    let Ok(appdata) = std::env::var("APPDATA") else { return Vec::new() };
    let dir = std::path::Path::new(&appdata).join("Microsoft\\Windows\\Recent\\CustomDestinations");
    let Ok(files) = std::fs::read_dir(dir) else { return Vec::new() };
    let needle: Vec<u16> = exe_name.encode_utf16().collect();
    let mut best: Option<(std::time::SystemTime, Vec<Line>)> = None;
    for f in files.flatten() {
        let Ok(bytes) = std::fs::read(f.path()) else { continue };
        // Cheap check first: does the program's name appear in the file at all?
        if !contains_utf16_ci(&bytes, &needle) {
            continue;
        }
        let lines = parse(&bytes);
        let mine = lines.iter().any(|l| matches!(l, Line::Task(t) if crate::apps::file_name(&t.path) == exe_name));
        if !mine {
            continue;
        }
        // Several files can match (old copies): the newest wins.
        let when = f.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(t, _)| when > *t) {
            best = Some((when, lines));
        }
    }
    best.map(|(_, l)| l).unwrap_or_default()
}

/// Runs a task, as Windows would from the taskbar.
pub fn run(t: &Task) {
    let dir = if t.dir.is_empty() { None } else { Some(HSTRING::from(t.dir.as_str())) };
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(t.path.as_str()),
            &HSTRING::from(t.args.as_str()),
            dir.as_ref().map(|d| PCWSTR(d.as_ptr())).unwrap_or(PCWSTR::null()),
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}

fn contains_utf16_ci(bytes: &[u8], needle: &[u16]) -> bool {
    let hay: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let lower = |c: u16| if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c };
    // Text can start on an odd byte too.
    let odd: Vec<u16> = bytes.get(1..).unwrap_or(&[]).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    [hay, odd].iter().any(|h| h.windows(needle.len()).any(|w| w.iter().zip(needle).all(|(&a, &b)| lower(a) == b)))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// The file: version, category count, a reserved word, then each category:
/// 0 = named (u16 length + name, count, shortcuts), 1 = a Windows list (frequent/recent:
/// kept elsewhere), 2 = the app's tasks (count, shortcuts). Each category ends with BABFFBAB.
fn parse(b: &[u8]) -> Vec<Line> {
    let mut out = Vec::new();
    let Some(groups) = u32_at(b, 4) else { return out };
    let mut at = 12;
    for _ in 0..groups.min(16) {
        let Some(kind) = u32_at(b, at) else { break };
        at += 4;
        let mut name = None;
        match kind {
            0 => {
                let Some(len) = b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]]) as usize) else { break };
                at += 2;
                let Some(raw) = b.get(at..at + len * 2) else { break };
                let w: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                name = Some(String::from_utf16_lossy(&w));
                at += len * 2;
            }
            1 => {
                // Frequent/recent kept by Windows itself; nothing to read here.
                at += 4;
                skip_footer(b, &mut at);
                continue;
            }
            2 => {}
            _ => break,
        }
        let Some(count) = u32_at(b, at) else { break };
        at += 4;
        let mut tasks = Vec::new();
        for _ in 0..count.min(64) {
            if b.get(at..at + 16) != Some(&SHELL_LINK[..]) {
                // Something other than a shortcut (a file item): can't go on with this file.
                return out;
            }
            at += 16;
            let Some((line, used)) = (unsafe { load_link(&b[at..]) }) else { return out };
            at += used;
            tasks.extend(line);
        }
        skip_footer(b, &mut at);
        let real = tasks.iter().filter(|l| matches!(l, Line::Task(_))).count();
        if real == 0 {
            continue;
        }
        if !out.is_empty() {
            out.push(Line::Separator);
        }
        if let Some(n) = name {
            out.push(Line::Group(n));
        }
        out.extend(tasks.into_iter().take(MAX_PER_GROUP));
    }
    // No separator at either end, nor two in a row.
    out.dedup_by(|a, b| matches!((a, b), (Line::Separator, Line::Separator)));
    while matches!(out.last(), Some(Line::Separator)) {
        out.pop();
    }
    out
}

fn skip_footer(b: &[u8], at: &mut usize) {
    if u32_at(b, *at) == Some(0xBABF_FBAB) {
        *at += 4;
    }
}

/// Reads one shortcut from the start of `b`: what it runs, and how many bytes it took.
unsafe fn load_link(b: &[u8]) -> Option<(Option<Line>, usize)> {
    unsafe {
        let stream = SHCreateMemStream(Some(b))?;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistStream>().ok()?.Load(&stream).ok()?;
        let mut pos = 0u64;
        stream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos)).ok()?;
        let text = |buf: &[u16]| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(buf.len())]);
        let store = link.cast::<IPropertyStore>().ok();
        if let Some(st) = &store {
            if let Ok(v) = st.GetValue(&PKEY_SEPARATOR) {
                if PropVariantToBoolean(&v).is_ok_and(|b| b.as_bool()) {
                    return Some((Some(Line::Separator), pos as usize));
                }
            }
        }
        let mut buf = [0u16; 1024];
        let _ = link.GetPath(&mut buf, std::ptr::null_mut(), 0);
        let path = text(&buf);
        let mut buf = [0u16; 2048];
        let _ = link.GetArguments(&mut buf);
        let args = text(&buf);
        let mut buf = [0u16; 1024];
        let _ = link.GetWorkingDirectory(&mut buf);
        let dir = text(&buf);
        let mut title = String::new();
        if let Some(st) = &store {
            if let Ok(v) = st.GetValue(&PKEY_TITLE) {
                if let Ok(p) = PropVariantToStringAlloc(&v) {
                    title = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                }
            }
        }
        // Titles can point into the app's resources ("@C:\app.dll,-101").
        if title.starts_with('@') {
            let mut out = [0u16; 512];
            if SHLoadIndirectString(&HSTRING::from(title.as_str()), &mut out, None).is_ok() {
                title = text(&out);
            }
        }
        if title.is_empty() {
            let mut buf = [0u16; 512];
            if link.GetDescription(&mut buf).is_ok() {
                title = text(&buf);
            }
        }
        if title.is_empty() || path.is_empty() {
            return Some((None, pos as usize));
        }
        Some((Some(Line::Task(Task { title, path, args, dir })), pos as usize))
    }
}
