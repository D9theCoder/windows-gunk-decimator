//! Clock for everything that moves. It ticks once for each picture of the screen. `SetTimer` cannot
//! do this: it ticks about 64 times in a second at best, and not at the same time as the screen.

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use super::theme;

/// The window gets this message for each frame and answers with `FrameClock::tick`.
pub const WM_FRAME: u32 = WM_APP + 40;
/// Longest step, so that nothing jumps after the window was busy.
const MAX_STEP: Duration = Duration::from_millis(50);

struct Run {
    active: AtomicBool,
    /// A frame that the window did not draw yet. More of them would block the input.
    pending: AtomicBool,
}

#[derive(Default)]
pub struct FrameClock {
    run: RefCell<Option<Arc<Run>>>,
    last: Cell<Option<Instant>>,
}

impl FrameClock {
    /// Does nothing if the clock runs already.
    pub fn start(&self, hwnd: HWND) {
        let mut current = self.run.borrow_mut();
        let is_active = |run: &Arc<Run>| run.active.load(Ordering::Acquire);
        if current.as_ref().is_some_and(is_active) {
            return;
        }
        let run = Arc::new(Run {
            active: AtomicBool::new(true),
            pending: AtomicBool::new(false),
        });
        self.last.set(Some(Instant::now()));
        let target = hwnd as isize;
        let ticker = run.clone();
        thread::spawn(move || loop {
            wait_for_frame();
            if !ticker.active.load(Ordering::Acquire) {
                return;
            }
            let sent = ticker.pending.swap(true, Ordering::AcqRel)
                || unsafe { PostMessageW(target as HWND, WM_FRAME, 0, 0) } != 0;
            if !sent {
                // The window is gone, or its queue is full. The next `start` tries again.
                ticker.active.store(false, Ordering::Release);
                return;
            }
        });
        current.replace(run);
    }

    pub fn stop(&self) {
        if let Some(run) = self.run.take() {
            run.active.store(false, Ordering::Release);
        }
    }

    /// Calls `draw` with the time since the last frame, in seconds. The clock stops if nothing
    /// moves anymore, which `draw` tells with `false`.
    pub fn tick(&self, draw: impl FnOnce(f32) -> bool) {
        let now = Instant::now();
        let step = self.last.replace(Some(now)).map_or(Duration::ZERO, |last| {
            now.saturating_duration_since(last).min(MAX_STEP)
        });
        if !draw(step.as_secs_f32()) {
            self.stop();
        }
        if let Some(run) = self.run.borrow().as_ref() {
            run.pending.store(false, Ordering::Release);
        }
    }
}

impl Drop for FrameClock {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Blocks until the desktop shows the next picture.
pub fn wait_for_frame() {
    const TOO_SHORT: Duration = Duration::from_micros(500);
    let start = Instant::now();
    // The call can return at once, for example while the screen is off.
    if !theme::wait_for_composition() || start.elapsed() < TOO_SHORT {
        thread::sleep(Duration::from_millis(8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_follow_the_screen_and_a_finished_motion_stops_the_clock() {
        let frames = 30;
        let start = Instant::now();
        (0..frames).for_each(|_| wait_for_frame());
        let average = start.elapsed() / frames;
        println!("one frame: {average:?}");
        assert!(average > Duration::from_millis(1) && average < Duration::from_millis(60));

        let clock = FrameClock::default();
        clock.start(std::ptr::null_mut());
        clock.tick(|step| {
            assert!(step <= MAX_STEP.as_secs_f32());
            true
        });
        assert!(clock.run.borrow().is_some());
        clock.tick(|_| false);
        assert!(clock.run.borrow().is_none());
    }
}
