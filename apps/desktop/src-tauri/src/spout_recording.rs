//! Optional recording follows sender presence, never whether frames are moving.

const OFF_CONFIRM_NS: i64 = 500_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop { cutoff_ns: i64 },
}

#[derive(Default, Debug)]
pub struct SpoutRecording {
    start_latched: bool,
    suppressed: bool,
    first_missing_ns: Option<i64>,
    stop_requested: bool,
    was_recording: bool,
    /// Why the latest automatic Start/Stop failed. It belongs to that attempt:
    /// the next attempt, a take that starts, or a disable/reset clears it.
    error: Option<String>,
}

impl SpoutRecording {
    pub fn new() -> Self {
        Self::default()
    }

    /// `allowed` is the caller's opt-in and mode/input/OBS eligibility.
    /// `recording` includes commands in flight, if commands are asynchronous.
    /// `None` means enumeration failed; it never confirms an OFF interval.
    pub fn sample(
        &mut self,
        now_ns: i64,
        allowed: bool,
        sender_present: Option<bool>,
        ready: bool,
        recording: bool,
    ) -> Option<Action> {
        if !allowed {
            *self = Self::default();
            return None;
        }

        // Also fail closed if a recording ends without an explicit failure or
        // manual-stop callback. An expected presence-driven Stop can rearm.
        if self.was_recording && !recording && !self.stop_requested {
            self.manual_stop();
        }
        self.was_recording = recording;
        if !recording {
            self.stop_requested = false;
        } else if !self.stop_requested {
            self.start_latched = true;
        }

        match sender_present {
            None => {
                self.first_missing_ns = None;
                None
            }
            Some(true) => {
                self.first_missing_ns = None;
                if ready && !recording && !self.start_latched && !self.suppressed {
                    self.start_latched = true;
                    self.error = None;
                    Some(Action::Start)
                } else {
                    None
                }
            }
            Some(false) => {
                let missing = *self.first_missing_ns.get_or_insert(now_ns);
                if now_ns.saturating_sub(missing) < OFF_CONFIRM_NS {
                    return None;
                }
                self.start_latched = false;
                self.suppressed = false;
                if recording && !self.stop_requested {
                    self.stop_requested = true;
                    Some(Action::Stop { cutoff_ns: missing })
                } else {
                    None
                }
            }
        }
    }

    pub fn manual_stop(&mut self) {
        self.suppressed = true;
        self.start_latched = true;
    }

    pub fn start_failed(&mut self, error: String) {
        self.manual_stop();
        self.error = Some(error);
    }

    pub fn stop_failed(&mut self, error: String) {
        self.manual_stop();
        self.error = Some(error);
    }

    pub fn recording_failed(&mut self) {
        self.manual_stop();
    }

    /// A take that actually started, manual or automatic, supersedes the
    /// failed attempt. Suppression is unchanged, so a manual stop still pauses.
    pub fn recording_started(&mut self) {
        self.error = None;
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Paused after a user stop or failure, until confirmed OFF or disable.
    /// An active successful recording does not count as paused.
    pub fn waiting_for_off(&self) -> bool {
        self.suppressed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(value: i64) -> i64 {
        value * 1_000_000
    }

    #[test]
    fn already_on_waits_for_ready_and_starts_once_including_command_lag() {
        let mut follow = SpoutRecording::new();
        assert_eq!(follow.sample(0, false, Some(true), true, false), None);
        assert_eq!(follow.sample(ms(100), true, Some(true), false, false), None);
        assert_eq!(
            follow.sample(ms(200), true, Some(true), true, false),
            Some(Action::Start)
        );
        for now in [300, 400, 500] {
            assert_eq!(follow.sample(ms(now), true, Some(true), true, false), None);
        }
        assert_eq!(follow.sample(ms(600), true, Some(true), false, true), None);
        assert!(!follow.waiting_for_off());
        // A static camera is still present for as long as its sender exists.
        assert_eq!(
            follow.sample(ms(3_600_000), true, Some(true), true, true),
            None
        );
    }

    #[test]
    fn confirmed_off_stops_once_at_first_missing_and_rearms_after_completion() {
        let mut follow = SpoutRecording::new();
        assert_eq!(
            follow.sample(0, true, Some(true), true, false),
            Some(Action::Start)
        );
        assert_eq!(follow.sample(ms(100), true, Some(false), false, true), None);
        assert_eq!(follow.sample(ms(599), true, Some(false), false, true), None);
        assert_eq!(
            follow.sample(ms(600), true, Some(false), false, true),
            Some(Action::Stop { cutoff_ns: ms(100) })
        );
        assert_eq!(follow.sample(ms(700), true, Some(false), false, true), None);
        // Stop is still in flight even if Spout has returned.
        assert_eq!(follow.sample(ms(800), true, Some(true), true, true), None);
        assert_eq!(
            follow.sample(ms(900), true, Some(true), true, false),
            Some(Action::Start)
        );
    }

    #[test]
    fn enumeration_failure_breaks_missing_streak_without_stopping_or_rearming() {
        let mut follow = SpoutRecording::new();
        assert_eq!(
            follow.sample(0, true, Some(true), true, false),
            Some(Action::Start)
        );
        assert_eq!(follow.sample(ms(100), true, Some(false), false, true), None);
        assert_eq!(follow.sample(ms(500), true, None, false, true), None);
        assert_eq!(follow.sample(ms(600), true, Some(false), false, true), None);
        assert_eq!(
            follow.sample(ms(1099), true, Some(false), false, true),
            None
        );
        assert_eq!(
            follow.sample(ms(1100), true, Some(false), false, true),
            Some(Action::Stop { cutoff_ns: ms(600) })
        );

        let mut pending = SpoutRecording::new();
        assert_eq!(
            pending.sample(0, true, Some(true), true, false),
            Some(Action::Start)
        );
        assert_eq!(pending.sample(ms(100), true, None, true, false), None);
        assert_eq!(
            pending.sample(ms(1000), true, Some(true), true, false),
            None
        );
    }

    #[test]
    fn manual_stop_requires_continuous_confirmed_off_before_on_can_restart() {
        let mut follow = SpoutRecording::new();
        assert_eq!(
            follow.sample(0, true, Some(true), true, false),
            Some(Action::Start)
        );
        follow.manual_stop();
        assert!(follow.waiting_for_off());
        assert_eq!(follow.sample(ms(100), true, Some(true), true, false), None);
        assert_eq!(follow.sample(ms(200), true, Some(false), true, false), None);
        assert_eq!(follow.sample(ms(600), true, Some(false), true, false), None);
        assert_eq!(follow.sample(ms(650), true, Some(true), true, false), None);
        assert!(follow.waiting_for_off());
        assert_eq!(follow.sample(ms(700), true, Some(false), true, false), None);
        assert_eq!(
            follow.sample(ms(1200), true, Some(false), true, false),
            None
        );
        assert!(!follow.waiting_for_off());
        assert_eq!(
            follow.sample(ms(1300), true, Some(true), true, false),
            Some(Action::Start)
        );
    }

    #[test]
    fn start_and_recording_failures_cannot_loop_and_disable_resets_suppression() {
        for recording_failure in [false, true] {
            let mut follow = SpoutRecording::new();
            assert_eq!(
                follow.sample(0, true, Some(true), true, false),
                Some(Action::Start)
            );
            if recording_failure {
                follow.recording_failed();
            } else {
                follow.start_failed("start failed".into());
            }
            for now in [100, 500, 10_000] {
                assert_eq!(follow.sample(ms(now), true, Some(true), true, false), None);
            }
            assert!(follow.waiting_for_off());
            assert_eq!(
                follow.sample(ms(10_100), false, Some(true), true, false),
                None
            );
            assert!(!follow.waiting_for_off());
            assert_eq!(
                follow.sample(ms(10_200), true, Some(true), true, false),
                Some(Action::Start)
            );
        }
    }

    #[test]
    fn unexpected_recording_end_also_prevents_an_automatic_restart_loop() {
        let mut follow = SpoutRecording::new();
        assert_eq!(
            follow.sample(0, true, Some(true), true, false),
            Some(Action::Start)
        );
        assert_eq!(follow.sample(ms(100), true, Some(true), true, true), None);
        assert_eq!(follow.sample(ms(200), true, Some(true), true, false), None);
        assert!(follow.waiting_for_off());
        assert_eq!(follow.sample(ms(300), true, Some(true), true, false), None);
        assert_eq!(
            follow.sample(ms(400), true, Some(false), false, false),
            None
        );
        assert_eq!(
            follow.sample(ms(900), true, Some(false), false, false),
            None
        );
        assert_eq!(
            follow.sample(ms(1000), true, Some(true), true, false),
            Some(Action::Start)
        );
    }

    #[test]
    fn start_error_lasts_only_until_a_take_starts_or_follow_resets() {
        let mut follow = SpoutRecording::new();
        assert_eq!(
            follow.sample(0, true, Some(true), true, false),
            Some(Action::Start)
        );
        follow.start_failed("disk".into());
        assert_eq!(follow.sample(ms(100), true, Some(true), true, false), None);
        assert_eq!(follow.error(), Some("disk"));
        // A failed manual retry starts nothing, so the failure remains current.
        assert_eq!(follow.sample(ms(200), true, Some(true), true, false), None);
        assert_eq!(follow.error(), Some("disk"));
        follow.recording_started();
        assert_eq!(follow.sample(ms(300), true, Some(true), true, true), None);
        follow.manual_stop();
        assert_eq!(follow.sample(ms(400), true, Some(true), true, false), None);
        assert_eq!(follow.error(), None);
        assert!(follow.waiting_for_off(), "manual stop must still pause");

        // Confirmed OFF→ON makes a new attempt that can fail on its own.
        assert_eq!(follow.sample(ms(500), true, Some(false), true, false), None);
        assert_eq!(
            follow.sample(ms(1000), true, Some(false), true, false),
            None
        );
        assert_eq!(
            follow.sample(ms(1100), true, Some(true), true, false),
            Some(Action::Start)
        );
        follow.start_failed("busy".into());
        assert_eq!(follow.error(), Some("busy"));
        // Input/follow/mode disable forgets the attempt and its error.
        assert_eq!(
            follow.sample(ms(1200), false, Some(true), true, false),
            None
        );
        assert_eq!(follow.error(), None);
        assert_eq!(
            follow.sample(ms(1300), true, Some(true), true, false),
            Some(Action::Start)
        );
        assert_eq!(follow.error(), None);
    }

    #[test]
    fn stop_error_is_reported_until_the_next_automatic_attempt() {
        let mut follow = SpoutRecording::new();
        assert_eq!(
            follow.sample(0, true, Some(true), true, false),
            Some(Action::Start)
        );
        follow.recording_started();
        assert_eq!(follow.sample(ms(100), true, Some(false), false, true), None);
        assert_eq!(
            follow.sample(ms(600), true, Some(false), false, true),
            Some(Action::Stop { cutoff_ns: ms(100) })
        );
        follow.stop_failed("seal".into());
        for now in [700, 800] {
            assert_eq!(
                follow.sample(ms(now), true, Some(false), false, false),
                None
            );
            assert_eq!(follow.error(), Some("seal"));
        }
        assert_eq!(
            follow.sample(ms(900), true, Some(true), true, false),
            Some(Action::Start)
        );
        assert_eq!(follow.error(), None);
    }
}
