use serde::{Deserialize, Serialize};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimerState {
    pub total_secs: u32,
    pub remaining_secs: u32,
    pub running: bool,
    pub mode: String,
    pub finished: bool,
    #[serde(default)]
    started: bool,
    #[serde(default)]
    pub stopwatch_mode: bool,
    #[serde(default)]
    pub stopwatch_running: bool,
    #[serde(default)]
    pub stopwatch_secs: u32,
    #[serde(default)]
    pub last_lap_secs: Option<u32>,
}

impl Default for TimerState {
    fn default() -> Self {
        Self {
            total_secs: 25 * 60,
            remaining_secs: 25 * 60,
            running: false,
            mode: "Pomodoro".to_string(),
            finished: false,
            started: false,
            stopwatch_mode: false,
            stopwatch_running: false,
            stopwatch_secs: 0,
            last_lap_secs: None,
        }
    }
}

impl TimerState {
    pub fn set_preset(&mut self, minutes: u32, mode: String) {
        let mins = minutes.clamp(1, 240);
        self.total_secs = mins * 60;
        self.remaining_secs = self.total_secs;
        self.running = false;
        self.finished = false;
        self.started = false;
        self.mode = if mode.trim().is_empty() {
            format!("{mins}m Timer")
        } else {
            mode
        };
    }

    pub fn toggle(&mut self) {
        if self.finished || self.remaining_secs == 0 {
            self.remaining_secs = self.total_secs;
            self.finished = false;
        }
        self.running = !self.running;
        self.started = true;
    }

    pub fn reset(&mut self) {
        self.remaining_secs = self.total_secs;
        self.running = false;
        self.finished = false;
        self.started = false;
    }

    pub fn is_in_progress(&self) -> bool {
        self.started && !self.finished
    }

    /// Advances countdown/stopwatch by 1 second. Returns true when state changed, and second tuple element is true if countdown just finished.
    pub fn tick_one_second(&mut self) -> (bool, bool) {
        let mut changed = false;
        let mut finished_now = false;
        if self.running {
            if self.remaining_secs > 1 {
                self.remaining_secs -= 1;
                changed = true;
            } else {
                self.remaining_secs = 0;
                self.running = false;
                self.finished = true;
                self.started = false;
                changed = true;
                finished_now = true;
            }
        }
        if self.stopwatch_running {
            self.stopwatch_secs = self.stopwatch_secs.saturating_add(1);
            changed = true;
        }
        (changed, finished_now)
    }

    pub fn set_stopwatch_mode(&mut self, enabled: bool) {
        self.stopwatch_mode = enabled;
    }

    pub fn stopwatch_toggle(&mut self) {
        self.stopwatch_running = !self.stopwatch_running;
    }

    pub fn stopwatch_reset(&mut self) {
        self.stopwatch_running = false;
        self.stopwatch_secs = 0;
        self.last_lap_secs = None;
    }

    pub fn stopwatch_lap(&mut self) {
        if self.stopwatch_secs > 0 || self.stopwatch_running {
            self.last_lap_secs = Some(self.stopwatch_secs);
        }
    }

    pub fn ack_finished(&mut self) {
        self.finished = false;
    }
}

pub fn play_completion_beep() {
    unsafe {
        let _ = MessageBeep(MB_ICONASTERISK);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_tick_pause_complete_reset() {
        let mut timer = TimerState::default();
        timer.set_preset(1, "Focus".to_string());
        assert_eq!(timer.total_secs, 60);
        assert_eq!(timer.remaining_secs, 60);
        assert!(!timer.running);

        // Does not tick when paused
        assert_eq!(timer.tick_one_second(), (false, false));

        // Start and tick down to 1 second
        timer.toggle();
        assert!(timer.running);
        timer.toggle();
        assert!(timer.is_in_progress());
        timer.toggle();
        for _ in 0..59 {
            let (changed, done) = timer.tick_one_second();
            assert!(changed);
            assert!(!done);
        }
        assert_eq!(timer.remaining_secs, 1);

        // Final tick finishes
        let (changed, done) = timer.tick_one_second();
        assert!(changed);
        assert!(done);
        assert!(timer.finished);
        assert!(!timer.is_in_progress());
        assert!(!timer.running);
        assert_eq!(timer.remaining_secs, 0);

        // Reset restores total_secs
        timer.reset();
        assert_eq!(timer.remaining_secs, 60);
        assert!(!timer.finished);
        assert!(!timer.running);
    }

    #[test]
    fn stopwatch_counts_laps_and_resets() {
        let mut timer = TimerState::default();
        timer.set_stopwatch_mode(true);
        assert!(timer.stopwatch_mode);
        assert_eq!(timer.tick_one_second(), (false, false));

        timer.stopwatch_toggle();
        for _ in 0..5 {
            assert_eq!(timer.tick_one_second(), (true, false));
        }
        assert_eq!(timer.stopwatch_secs, 5);

        timer.stopwatch_lap();
        assert_eq!(timer.last_lap_secs, Some(5));

        timer.stopwatch_toggle();
        assert_eq!(timer.tick_one_second(), (false, false));

        timer.stopwatch_reset();
        assert_eq!(timer.stopwatch_secs, 0);
        assert_eq!(timer.last_lap_secs, None);
        assert!(!timer.stopwatch_running);
    }
}
