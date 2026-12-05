//! A frame clock in step with the display: while it runs, a window gets a message once per
//! frame Windows composes (240 times a second on a 240 Hz screen), instead of a timer's ~64.
//! Animations driven by it move as smoothly as the screen allows.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

#[derive(Default)]
pub struct FrameClock {
    /// Running, and which run (so an old thread still waiting on a frame bows out).
    on: Arc<AtomicBool>,
    run: Arc<AtomicU64>,
    /// A frame message is waiting to be handled: don't post another (no backlog).
    queued: Arc<AtomicBool>,
}

impl FrameClock {
    pub fn new() -> FrameClock {
        FrameClock::default()
    }

    /// Starts posting `msg` to `hwnd` each frame (does nothing if already running).
    pub fn start(&self, hwnd: HWND, msg: u32) {
        if self.on.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = self.run.fetch_add(1, Ordering::AcqRel) + 1;
        let (on, run, queued) = (self.on.clone(), self.run.clone(), self.queued.clone());
        let h = hwnd.0 as isize;
        std::thread::spawn(move || {
            while on.load(Ordering::Acquire) && run.load(Ordering::Acquire) == me {
                // Waits for the next frame the screen shows.
                if unsafe { DwmFlush() }.is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(4));
                }
                if !queued.swap(true, Ordering::AcqRel) {
                    unsafe {
                        let _ = PostMessageW(HWND(h as *mut _), msg, WPARAM(0), LPARAM(0));
                    }
                }
            }
        });
    }

    pub fn stop(&self) {
        self.on.store(false, Ordering::Release);
    }

    /// Call on handling the frame message, so the next one can be posted.
    pub fn arrived(&self) {
        self.queued.store(false, Ordering::Release);
    }
}
