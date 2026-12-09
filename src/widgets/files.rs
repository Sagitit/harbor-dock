//! Browser downloads: a file still downloading sits in the Downloads folder under a name of its
//! own ("setup.exe.crdownload" in Chrome, Edge, Helium and the like; "setup.exe.part" in
//! Firefox and Zen). Which app has it open says where it comes from. Browsers don't tell
//! other apps how big the file will be, so these show how much has come and how fast.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

/// The name a file will have once downloaded, from its name while downloading (None: it isn't
/// a download in progress).
pub fn finished_name(file: &str) -> Option<String> {
    // Only A-Z lowered, so positions in it are positions in `file`.
    let lower = file.to_ascii_lowercase();
    let stem = ["crdownload", "part", "partial"].iter().find_map(|ext| lower.strip_suffix(&format!(".{ext}")).map(|s| &file[..s.len()]))?;
    if stem.is_empty() {
        return None;
    }
    if stem.starts_with("Unconfirmed ") && stem[12..].chars().all(|c| c.is_ascii_digit()) {
        return Some("Download".into());
    }
    Some(stem.to_string())
}

/// Bytes a second, from two looks at a growing file `secs` apart.
pub fn speed(before: u64, now: u64, secs: f32) -> u64 {
    if secs <= 0.0 || now < before {
        return 0;
    }
    ((now - before) as f64 / secs as f64) as u64
}

/// A size to show: "850 KB", "12 MB", "1.2 GB".
pub fn size_text(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} GB", b / (1024.0 * 1024.0 * 1024.0))
    } else if b >= 1024.0 * 1024.0 {
        format!("{:.0} MB", b / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", b / 1024.0)
    }
}

/// A download in progress.
pub struct Partial {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    /// Bytes a second (smoothed).
    pub speed: u64,
    /// The app downloading it (its program).
    pub app: Option<String>,
}

/// What the look keeps between looks.
#[derive(Default)]
pub struct Look {
    dir: Option<PathBuf>,
    /// Per file: when and how big it was last time, and its speed then.
    last: HashMap<PathBuf, (Instant, u64, u64)>,
    /// Per file: which program has it open (looked up now and then: it doesn't change).
    apps: HashMap<PathBuf, (Instant, Option<String>)>,
}

impl Look {
    pub fn downloads(&mut self) -> Vec<Partial> {
        // Asked each time (it's quick): the Downloads folder can be moved.
        let Some(dir) = downloads_folder().or_else(|| self.dir.clone()) else { return Vec::new() };
        self.dir = Some(dir.clone());
        let mut out = Vec::new();
        let now = Instant::now();
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let Some(name) = e.file_name().to_str().and_then(finished_name) else { continue };
            // The file itself, not the folder's note of it: that lags while the file is being written.
            let Ok(meta) = std::fs::metadata(e.path()) else { continue };
            if !meta.is_file() {
                continue;
            }
            let path = e.path();
            let app = match self.apps.get(&path) {
                Some((at, app)) if at.elapsed() < Duration::from_secs(5) => app.clone(),
                _ => {
                    let app = holder(&path);
                    self.apps.insert(path.clone(), (now, app.clone()));
                    app
                }
            };
            // A leftover from a download that stopped: nothing has it open and it hasn't changed
            // for a while, or it hasn't changed for half an hour (a paused one, or an old file
            // some other app has open).
            let age = meta.modified().ok().and_then(|m| SystemTime::now().duration_since(m).ok()).unwrap_or(Duration::MAX);
            if (app.is_none() && age > Duration::from_secs(20)) || age > Duration::from_secs(30 * 60) {
                continue;
            }
            let size = meta.len();
            let speed = match self.last.get(&path) {
                Some(&(at, before, was)) => {
                    let secs = now.duration_since(at).as_secs_f32();
                    if secs < 0.5 {
                        was
                    } else {
                        let s = speed(before, size, secs);
                        // Smoothed, so it doesn't jump about every second.
                        if was == 0 { s } else { (was * 2 + s) / 3 }
                    }
                }
                None => 0,
            };
            if self.last.get(&path).is_none_or(|&(at, _, _)| now.duration_since(at) >= Duration::from_millis(500)) {
                self.last.insert(path.clone(), (now, size, speed));
            }
            out.push(Partial { path, name, size, speed, app });
        }
        let seen: Vec<PathBuf> = out.iter().map(|p| p.path.clone()).collect();
        self.last.retain(|p, _| seen.contains(p));
        self.apps.retain(|p, _| seen.contains(p));
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }
}

fn downloads_folder() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::*;
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// The program that has `path` open (asked of Windows' Restart Manager, which knows).
fn holder(path: &std::path::Path) -> Option<String> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows::Win32::System::RestartManager::*;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::core::{PCWSTR, PWSTR};
    unsafe {
        let mut session = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        if RmStartSession(&mut session, 0, PWSTR(key.as_mut_ptr())) != ERROR_SUCCESS {
            return None;
        }
        let wide: Vec<u16> = path.as_os_str().encode_wide_z();
        let mut found = None;
        if RmRegisterResources(session, Some(&[PCWSTR(wide.as_ptr())]), None, None) == ERROR_SUCCESS {
            let mut list = vec![RM_PROCESS_INFO::default(); 4];
            let (mut needed, mut count, mut reasons) = (0u32, list.len() as u32, 0u32);
            let mut r = RmGetList(session, &mut needed, &mut count, Some(list.as_mut_ptr()), &mut reasons);
            // More have it open than there was room for: again, with room for them all.
            if r == ERROR_MORE_DATA && needed > 0 && needed <= 256 {
                list = vec![RM_PROCESS_INFO::default(); needed as usize];
                count = needed;
                r = RmGetList(session, &mut needed, &mut count, Some(list.as_mut_ptr()), &mut reasons);
            }
            if r == ERROR_SUCCESS {
                for p in list.iter().take((count as usize).min(list.len())) {
                    let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, p.Process.dwProcessId) else { continue };
                    let mut buf = [0u16; 1024];
                    let mut len = buf.len() as u32;
                    let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
                    let _ = CloseHandle(h);
                    if ok {
                        found = Some(String::from_utf16_lossy(&buf[..len as usize]));
                        break;
                    }
                }
            }
        }
        let _ = RmEndSession(session);
        found
    }
}

trait WideZ {
    fn encode_wide_z(&self) -> Vec<u16>;
}

impl WideZ for std::ffi::OsStr {
    fn encode_wide_z(&self) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        self.encode_wide().chain(std::iter::once(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_files_still_downloading() {
        assert_eq!(finished_name("setup.exe.crdownload").as_deref(), Some("setup.exe"));
        assert_eq!(finished_name("Movie.MKV.PART").as_deref(), Some("Movie.MKV"));
        assert_eq!(finished_name("photo.jpg.partial").as_deref(), Some("photo.jpg"));
        // Chrome's name before it knows the real one.
        assert_eq!(finished_name("Unconfirmed 812345.crdownload").as_deref(), Some("Download"));
        // Finished files, and names that only look like it.
        assert_eq!(finished_name("setup.exe"), None);
        assert_eq!(finished_name(".crdownload"), None);
        assert_eq!(finished_name("notes.partition"), None);
        assert_eq!(finished_name("{130}{130}.zip.part").as_deref(), Some("{130}{130}.zip"));
    }

    #[test]
    fn finds_the_program_that_has_a_file_open() {
        let path = std::env::temp_dir().join(format!("harbor-holder-{}.crdownload", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let me = std::env::current_exe().unwrap();
        let found = holder(&path);
        drop(file);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(found.map(|p| p.to_lowercase()), Some(me.to_string_lossy().to_lowercase()));
    }

    #[test]
    fn sizes_to_show() {
        assert_eq!(size_text(870_400), "850 KB");
        assert_eq!(size_text(12 * 1024 * 1024), "12 MB");
        assert_eq!(size_text(1_288_490_189), "1.2 GB");
        assert_eq!(size_text(0), "0 KB");
    }

    #[test]
    fn speed_from_two_looks() {
        assert_eq!(speed(1_000_000, 3_000_000, 2.0), 1_000_000);
        // A file that shrank (started again) or no time between looks: no speed.
        assert_eq!(speed(3_000_000, 1_000_000, 2.0), 0);
        assert_eq!(speed(0, 1_000, 0.0), 0);
    }
}
