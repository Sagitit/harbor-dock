//! A frame clock in step with the display: while it runs, a window gets a message once per
//! frame Windows composes (240 times a second on a 240 Hz screen), instead of a timer's ~64.
//! Animations driven by it move as smoothly as the screen allows.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

#[derive(Default)]
pub struct FrameClock {
    state: Arc<Mutex<FrameState>>,
}

#[derive(Default, PartialEq, Eq)]
enum Worker {
    #[default]
    Stopped,
    Running,
    Waiting,
}

#[derive(Default)]
struct FrameState {
    worker: Worker,
    generation: usize,
    queued: bool,
}

impl FrameState {
    fn arrived(&mut self, generation: usize) -> Option<bool> {
        if generation != self.generation || self.worker == Worker::Stopped {
            return None;
        }
        self.queued = false;
        Some(self.worker == Worker::Waiting)
    }
}

impl FrameClock {
    pub fn new() -> FrameClock {
        FrameClock::default()
    }

    /// Starts posting `msg` to `hwnd` each frame (does nothing if already running).
    pub fn start(&self, hwnd: HWND, msg: u32) {
        let generation = {
            let mut state = self.state.lock().unwrap();
            if state.worker == Worker::Running {
                return;
            }
            state.worker = Worker::Running;
            state.generation = state.generation.wrapping_add(1);
            state.queued = false;
            state.generation
        };
        let shared = self.state.clone();
        let h = hwnd.0 as isize;
        std::thread::spawn(move || {
            let mut unanswered: Option<Instant> = None;
            loop {
                // Waits for the next frame the screen shows. When nothing on screen changes
                // Windows may not compose and returns at once: never spin, wait a little.
                let t = Instant::now();
                if unsafe { DwmFlush() }.is_err() || t.elapsed() < Duration::from_millis(2) {
                    std::thread::sleep(Duration::from_millis(4));
                }
                let mut state = shared.lock().unwrap();
                if state.worker != Worker::Running || state.generation != generation {
                    break;
                }
                if !state.queued {
                    unanswered = None;
                    if unsafe { PostMessageW(HWND(h as *mut _), msg, WPARAM(generation), LPARAM(0)) }.is_err() {
                        state.worker = Worker::Stopped;
                        break;
                    }
                    state.queued = true;
                } else if unanswered.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(1) {
                    // Leave the pending frame queued. Its arrival will resume the clock.
                    state.worker = Worker::Waiting;
                    break;
                }
            }
        });
    }

    pub fn stop(&self) {
        self.state.lock().unwrap().worker = Worker::Stopped;
    }

    /// Acknowledges a frame for the current run, returning false for stale messages.
    pub fn arrived(&self, hwnd: HWND, msg: u32, generation: usize) -> bool {
        let resume = self.state.lock().unwrap().arrived(generation);
        let Some(resume) = resume else { return false };
        if resume {
            self.start(hwnd, msg);
        }
        true
    }
}

impl Drop for FrameClock {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_frame_resumes_only_a_waiting_worker() {
        let mut state = FrameState { worker: Worker::Waiting, generation: 3, queued: true };
        assert_eq!(state.arrived(2), None);
        assert!(state.queued);
        assert_eq!(state.arrived(3), Some(true));
        assert!(!state.queued);

        state.worker = Worker::Stopped;
        assert_eq!(state.arrived(3), None);
    }
}
