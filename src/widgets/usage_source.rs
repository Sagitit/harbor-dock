//! Opt-in quota readers shared by all monitors. The dock only keeps the parsed readings.

use super::usage_data::{Snapshot, claude_desktop_snapshot, claude_snapshot, codex_snapshot, newest};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

#[derive(Clone, Copy)]
pub(super) enum Provider {
    Codex,
    Claude,
}

#[derive(Clone, Default, PartialEq)]
pub(super) enum Reading {
    #[default]
    Loading,
    Ready(Snapshot),
    MissingCli,
    MissingSnapshot,
    Unavailable,
}

type Shared = Mutex<Reading>;
static CODEX: Mutex<Weak<Shared>> = Mutex::new(Weak::new());
static CLAUDE: Mutex<Weak<Shared>> = Mutex::new(Weak::new());

const REPLY_LIMIT: u64 = 256 * 1024;
const SNAPSHOT_LIMIT: u64 = 8 * 1024;
/// The Claude desktop app's usage history (a few hundred small samples).
const DESKTOP_LIMIT: u64 = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

impl Provider {
    pub fn subscribe(self) -> Arc<Shared> {
        let source = match self {
            Self::Codex => &CODEX,
            Self::Claude => &CLAUDE,
        };
        let mut current = source.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(shared) = current.upgrade() {
            return shared;
        }
        let shared = Arc::new(Mutex::new(Reading::Loading));
        let interest = Arc::downgrade(&shared);
        if std::thread::Builder::new().name("dock-usage".into()).spawn(move || watch(self, interest)).is_ok() {
            *current = Arc::downgrade(&shared);
        } else {
            *shared.lock().unwrap_or_else(|e| e.into_inner()) = Reading::Unavailable;
        }
        shared
    }
}

fn watch(provider: Provider, interest: Weak<Shared>) {
    if matches!(provider, Provider::Claude) {
        super::usage::refresh_claude_helper();
    }
    let mut next = Instant::now();
    let mut visible_windows = 0;
    while interest.strong_count() > 0 {
        if Instant::now() >= next && super::dock_shown() {
            let result = match provider {
                Provider::Codex => read_codex(&interest),
                Provider::Claude => read_claude(),
            };
            let Some(shared) = interest.upgrade() else { return };
            if !super::dock_shown() {
                drop(shared);
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            let mut interval = match provider {
                Provider::Codex if matches!(result, Reading::Ready(_)) => Duration::from_secs(5 * 60),
                Provider::Codex => Duration::from_secs(2 * 60),
                Provider::Claude => Duration::from_secs(10),
            };
            let active_windows = if let Reading::Ready(snapshot) = &result {
                let now = unix_now();
                if let Some(expiry) = snapshot.active(now).map(|window| snapshot.expires_at(window)).min() {
                    interval = interval.min(Duration::from_secs(expiry - now));
                }
                snapshot.active(now).count()
            } else {
                0
            };
            next = Instant::now() + interval;
            let mut cached = shared.lock().unwrap_or_else(|e| e.into_inner());
            if *cached != result || visible_windows != active_windows {
                visible_windows = active_windows;
                *cached = result;
                drop(cached);
                crate::media::poke();
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Claude's usage from the newer of two local readings: the one the Claude Code status line
/// saves (with reset times), and the one the Claude desktop app keeps for itself.
fn read_claude() -> Reading {
    let now = unix_now();
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute());
    let (status_line, missing) = match local.as_ref().map(|base| read_small(&base.join("HarborDock").join("claude-usage.json"), SNAPSHOT_LIMIT)) {
        Some(Ok(bytes)) => (claude_snapshot(&bytes, now), false),
        Some(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => (None, true),
        _ => (None, false),
    };
    match newest(status_line, read_claude_desktop(local.as_deref(), now), now) {
        Some(snapshot) => Reading::Ready(snapshot),
        None if missing => Reading::MissingSnapshot,
        None => Reading::Unavailable,
    }
}

/// The newest reading the Claude desktop app saved, from any of its installs: %LOCALAPPDATA%\
/// Claude-Data\Claude_…, the Store package's folder, or %APPDATA%\Claude.
fn read_claude_desktop(local: Option<&Path>, now: u64) -> Option<Snapshot> {
    let named = |parent: PathBuf| -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(parent) else { return Vec::new() };
        entries
            .flatten()
            .take(4096)
            .filter(|entry| entry.file_name().to_str().and_then(|name| name.get(..7)).is_some_and(|start| start.eq_ignore_ascii_case("claude_")))
            .map(|entry| entry.path())
            .take(16)
            .collect()
    };
    let mut roots = Vec::new();
    if let Some(local) = local {
        roots.extend(named(local.join("Claude-Data")));
        roots.extend(named(local.join("Packages")).into_iter().map(|package| package.join("LocalCache").join("Roaming").join("Claude")));
    }
    if let Some(roaming) = std::env::var_os("APPDATA").map(PathBuf::from).filter(|p| p.is_absolute()) {
        roots.push(roaming.join("Claude"));
    }
    roots
        .iter()
        .filter_map(|root| read_small(&root.join("plan-usage-history.json"), DESKTOP_LIMIT).ok())
        .filter_map(|bytes| claude_desktop_snapshot(&bytes, now))
        .max_by_key(|snapshot| snapshot.observed_at)
}

/// A file's bytes, if it's no bigger than `limit`.
fn read_small(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other("file too big"));
    }
    Ok(bytes)
}

fn codex_executable() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let (platform, target) = if cfg!(target_arch = "aarch64") {
        ("codex-win32-arm64", "aarch64-pc-windows-msvc")
    } else {
        ("codex-win32-x64", "x86_64-pc-windows-msvc")
    };
    for dir in std::env::split_paths(&path).filter(|dir| dir.is_absolute()) {
        let exe = dir.join("codex.exe");
        if exe.is_file() {
            return Some(exe);
        }
        // npm may put only a command script on PATH. Use the official native binary directly.
        let packages = dir.join("node_modules").join("@openai");
        for vendor in [packages.join(platform).join("vendor"), packages.join("codex").join("node_modules").join("@openai").join(platform).join("vendor"), packages.join("codex").join("vendor")] {
            let exe = vendor.join(target).join("bin").join("codex.exe");
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

fn read_codex(interest: &Weak<Shared>) -> Reading {
    let Some(exe) = codex_executable() else { return Reading::MissingCli };
    let Some(cwd) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute()) else { return Reading::Unavailable };
    // A kill-on-close job also cleans up child processes when the query is canceled or the dock exits.
    let Some(job) = query_job() else { return Reading::Unavailable };
    let mut command = Command::new(exe);
    let Ok(mut child) = command.args(["app-server", "--listen", "stdio://"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn() else { return Reading::Unavailable };
    let assigned = unsafe { AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(child.as_raw_handle())) }.is_ok();
    let snapshot = if assigned { query(&mut child, interest) } else { None };
    drop(job);
    let _ = child.kill();
    let _ = child.wait();
    snapshot.map_or(Reading::Unavailable, Reading::Ready)
}

fn query_job() -> Option<OwnedHandle> {
    unsafe {
        let handle = CreateJobObjectW(None, None).ok()?;
        let job = OwnedHandle::from_raw_handle(handle.0);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            handle, JobObjectExtendedLimitInformation,
            &limits as *const _ as *const _, std::mem::size_of_val(&limits) as u32,
        ).ok()?;
        Some(job)
    }
}

fn query(child: &mut Child, interest: &Weak<Shared>) -> Option<Snapshot> {
    let deadline = Instant::now() + TIMEOUT;
    let mut input = child.stdin.take()?;
    let output = child.stdout.take()?;
    let (send, receive) = mpsc::sync_channel(2);
    // Read and write away from the UI. The parent owns the deadline and job even on blocked I/O.
    std::thread::Builder::new().name("dock-codex-pipe".into()).spawn(move || {
        let mut output = BufReader::new(output);
        let initialize = json!({"id":1,"method":"initialize","params":{"clientInfo":{
            "name":"not_another_dock","title":"Not Another Dock","version":env!("CARGO_PKG_VERSION")
        }}});
        if write_rpc(&mut input, &initialize).is_none() {
            return;
        }
        let Some(_) = read_rpc(&mut output, 1) else { return };
        if write_rpc(&mut input, &json!({"method":"initialized","params":{}})).is_none()
            || write_rpc(&mut input, &json!({"id":2,"method":"account/rateLimits/read"})).is_none() {
            return;
        }
        let _ = send.send(read_rpc(&mut output, 2).and_then(|result| codex_snapshot(&result, unix_now())));
    }).ok()?;
    wait_for_reply(receive, deadline, interest)
}

fn write_rpc(input: &mut impl Write, message: &Value) -> Option<()> {
    serde_json::to_writer(&mut *input, message).ok()?;
    input.write_all(b"\n").ok()?;
    input.flush().ok()
}

fn read_rpc(output: &mut impl BufRead, id: u64) -> Option<Value> {
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = output.take(REPLY_LIMIT + 1).read_until(b'\n', &mut line).ok()?;
        if read == 0 || read as u64 > REPLY_LIMIT {
            return None;
        }
        let mut message: Value = serde_json::from_slice(&line).ok()?;
        if message["id"].as_u64() == Some(id) {
            return message.get_mut("result").map(Value::take);
        }
    }
}

fn wait_for_reply(receive: Receiver<Option<Snapshot>>, deadline: Instant, interest: &Weak<Shared>) -> Option<Snapshot> {
    while interest.strong_count() > 0 && super::dock_shown() {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        match receive.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(result) => return result,
            Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    None
}
