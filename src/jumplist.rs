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

/// One jump-list file as last read: its stamp (changed, size), its text (lower-case, read at
/// both byte alignments, for a quick "is this program named in it" check), and its lines once
/// parsed. Files are read again only when they change.
struct Cached {
    stamp: (std::time::SystemTime, u64),
    hay: [Vec<u16>; 2],
    lines: Option<Vec<Line>>,
}

static CACHE: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Cached>>> = std::sync::LazyLock::new(Default::default);

fn folder() -> Option<std::path::PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    Some(std::path::Path::new(&appdata).join(r"Microsoft\Windows\Recent\CustomDestinations"))
}

/// Brings the cache up to date with the folder: new and changed files are read, gone ones
/// forgotten. The files are read and parsed without holding the cache, so a right-click never
/// waits on the background reader (or the other way round).
fn sync() {
    let Some(dir) = folder() else { return };
    let Ok(files) = std::fs::read_dir(dir) else {
        if let Ok(mut c) = CACHE.lock() {
            c.clear();
        }
        return;
    };
    let mut listed = Vec::new();
    for f in files.flatten() {
        let Ok(meta) = f.metadata() else { continue };
        // Kept small: a jump list is a few kilobytes.
        if !meta.is_file() || meta.len() > 4 << 20 {
            continue;
        }
        listed.push((f.path(), (meta.modified().unwrap_or(std::time::UNIX_EPOCH), meta.len())));
    }
    let stale: Vec<_> = {
        let Ok(c) = CACHE.lock() else { return };
        listed.iter().filter(|(p, s)| c.get(p).is_none_or(|e| e.stamp != *s)).map(|(p, s)| (p.clone(), *s, c.get(p).map(|e| e.stamp))).collect()
    };
    let mut fresh = Vec::new();
    for (path, stamp, before) in stale {
        let Ok(bytes) = std::fs::read(&path) else { continue };
        let lower = |c: u16| if (b'A' as u16..=b'Z' as u16).contains(&c) { c + 32 } else { c };
        let words = |b: &[u8]| -> Vec<u16> { b.chunks_exact(2).map(|c| lower(u16::from_le_bytes([c[0], c[1]]))).collect() };
        let hay = [words(&bytes), words(bytes.get(1..).unwrap_or(&[]))];
        let lines = Some(parse(&bytes));
        fresh.push((path, before, Cached { stamp, hay, lines }));
    }
    // Keep a result only if the file is still the one it read, and nobody else has published
    // for it since this read began (a slow, older read never replaces a newer one). The files
    // are looked at before taking the cache, so a right-click never waits on the disk.
    let current: Vec<_> = fresh.iter().map(|(path, ..)| std::fs::metadata(path).ok().map(|m| (m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len()))).collect();
    let Ok(mut c) = CACHE.lock() else { return };
    for ((path, before, entry), now) in fresh.into_iter().zip(current) {
        if now == Some(entry.stamp) && c.get(&path).map(|e| e.stamp) == before {
            c.insert(path, entry);
        }
    }
    let seen: std::collections::HashSet<_> = listed.into_iter().map(|(p, _)| p).collect();
    c.retain(|p, _| seen.contains(p));
}

/// Reads the jump lists in the background (soon after start), so the first right-click on an
/// app finds them ready.
pub fn warm() {
    let _ = std::thread::Builder::new().name("Harbor jump lists".into()).spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        sync();
    });
}

/// Does a task's program belong to the app `target` names? The same program name in the app's
/// own folder (or the folder above, for apps that start through an updater beside a versioned
/// folder): another app that happens to use the same file name doesn't count.
fn belongs(task_path: &str, target: &crate::apps::Target) -> bool {
    let task = task_path.to_lowercase();
    let Some(name) = target.exe_name.as_deref() else { return false };
    if let Some(exe) = target.exe.as_deref() {
        if task == exe {
            return true;
        }
        if crate::apps::file_name(&task) != name {
            return false;
        }
        let parent = |p: &str| p.rsplit_once('\\').map(|(d, _)| d.to_string()).unwrap_or_default();
        let (td, ed) = (parent(&task), parent(exe));
        return !ed.is_empty() && (td == ed || td.starts_with(&format!("{ed}\\")) || ed.starts_with(&format!("{td}\\")));
    }
    crate::apps::file_name(&task) == name
}

/// The jump list of the app `target` points at (e.g. Steam), if it has one.
pub fn for_program(target: &crate::apps::Target) -> Vec<Line> {
    let Some(exe_name) = target.exe_name.as_deref().filter(|n| !n.is_empty()) else { return Vec::new() };
    let needle: Vec<u16> = exe_name.to_lowercase().encode_utf16().collect();
    sync();
    let Ok(cache) = CACHE.lock() else { return Vec::new() };
    let mut best: Option<(std::time::SystemTime, Vec<Line>)> = None;
    for c in cache.values() {
        // Cheap check first: does the program's name appear in the file at all?
        if !c.hay.iter().any(|h| h.windows(needle.len()).any(|w| w == &needle[..])) {
            continue;
        }
        let Some(lines) = c.lines.as_ref() else { continue };
        if !lines.iter().any(|l| matches!(l, Line::Task(t) if belongs(&t.path, target))) {
            continue;
        }
        // Several files can match (old copies): the newest wins.
        if best.as_ref().is_none_or(|(t, _)| c.stamp.0 > *t) {
            best = Some((c.stamp.0, lines.clone()));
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
