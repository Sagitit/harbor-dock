//! Lock, sleep, sign out, restart and shut down, for the power button in Quick Settings (the
//! Windows taskbar, with its Start menu, is usually hidden while the dock runs).
//!
//! These are Windows' ordinary, polite requests: an app with unsaved work can still stop a
//! restart or shutdown, and Windows shows its usual screen for that. Nothing is forced.

use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::Shutdown::*;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Lock,
    Sleep,
    SignOut,
    Restart,
    ShutDown,
}

impl Action {
    /// In the order the menu shows them.
    pub const ALL: [Action; 5] = [Action::Lock, Action::Sleep, Action::SignOut, Action::Restart, Action::ShutDown];

    pub fn label(self) -> &'static str {
        match self {
            Action::Lock => "Lock",
            Action::Sleep => "Sleep",
            Action::SignOut => "Sign out",
            Action::Restart => "Restart",
            Action::ShutDown => "Shut down",
        }
    }

    /// Its icon (Segoe Fluent Icons).
    pub fn glyph(self) -> char {
        match self {
            Action::Lock => '\u{E72E}',
            Action::Sleep => '\u{E708}',
            Action::SignOut => '\u{F3B1}',
            Action::Restart => '\u{E777}',
            Action::ShutDown => '\u{E7E8}',
        }
    }

    /// The question asked once more before it happens: only for the ones that close your apps.
    pub fn question(self) -> Option<&'static str> {
        match self {
            Action::Lock | Action::Sleep => None,
            Action::SignOut => Some("Sign out of Windows?"),
            Action::Restart => Some("Restart your PC?"),
            Action::ShutDown => Some("Shut down your PC?"),
        }
    }

    /// The menu item's id for it.
    pub fn id(self) -> usize {
        Action::ALL.iter().position(|&a| a == self).unwrap_or(0) + 1
    }

    pub fn from_id(id: usize) -> Option<Action> {
        id.checked_sub(1).and_then(|i| Action::ALL.get(i).copied())
    }

    /// Asks Windows to do it. With HARBOR_POWER_TEST=1 it's only written to the dock's log
    /// (for trying the menu without your PC going off).
    pub fn run(self) {
        if std::env::var("HARBOR_POWER_TEST").is_ok_and(|v| v == "1") {
            crate::health::log(&format!("power (test, not done): {}", self.label()));
            return;
        }
        let ok = unsafe {
            match self {
                Action::Lock => LockWorkStation().is_ok(),
                Action::Sleep => {
                    allow_shutdown();
                    SetSuspendState(false, false, false).as_bool()
                }
                Action::SignOut => ExitWindowsEx(EWX_LOGOFF, reason()).is_ok(),
                Action::Restart => {
                    allow_shutdown();
                    ExitWindowsEx(EWX_REBOOT, reason()).is_ok()
                }
                Action::ShutDown => {
                    allow_shutdown();
                    // Like the Start menu's: with fast startup on, the next start is quicker.
                    ExitWindowsEx(EWX_POWEROFF | EWX_HYBRID_SHUTDOWN, reason()).is_ok() || ExitWindowsEx(EWX_POWEROFF, reason()).is_ok()
                }
            }
        };
        if !ok {
            crate::health::log(&format!("power: Windows refused {}: {}", self.label(), windows::core::Error::from_win32()));
        }
    }
}

/// A planned shutdown, as the Start menu gives.
fn reason() -> SHUTDOWN_REASON {
    SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_MINOR_OTHER | SHTDN_REASON_FLAG_PLANNED
}

/// Windows only lets a program restart, shut down or put the PC to sleep once it has switched
/// on its right to (which every signed-in user has).
unsafe fn allow_shutdown() {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return;
        }
        let mut luid = LUID::default();
        if LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid).is_ok() {
            let tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }] };
            let _ = AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None);
        }
        let _ = CloseHandle(token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_ones_that_close_your_apps_ask_first() {
        let asks: Vec<_> = Action::ALL.iter().filter(|a| a.question().is_some()).map(|a| a.label()).collect();
        assert_eq!(asks, ["Sign out", "Restart", "Shut down"]);
    }

    #[test]
    fn menu_ids_lead_back_to_their_action_and_zero_is_none() {
        for a in Action::ALL {
            assert_eq!(Action::from_id(a.id()), Some(a));
        }
        assert_eq!(Action::from_id(0), None);
        assert_eq!(Action::from_id(6), None);
    }
}
