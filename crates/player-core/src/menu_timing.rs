//! Menu action and still timing. The platform supplies monotonic time.
//! DVD still values and button policy: `docs/DVD_MENUS.md`.

use core::time::Duration;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Completion {
    #[default]
    Playing,
    Waiting(Duration),
    Indefinite,
    Delivered,
}

/// Route-local menu deadlines on a clock that stops during pause.
/// All supplied times must use one monotonic origin.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MenuTiming {
    action: Option<(Duration, [u8; 8])>,
    completion: Completion,
    paused_at: Option<Duration>,
    paused_total: Duration,
}

impl MenuTiming {
    /// Clears route deadlines and retains the pause state and clock origin.
    pub fn reset_route(&mut self) {
        self.action = None;
        self.completion = Completion::Playing;
    }

    /// Stops or resumes deadline progression. Repeated state requests do nothing.
    pub fn set_paused(&mut self, now: Duration, paused: bool) {
        match (self.paused_at, paused) {
            (None, true) => self.paused_at = Some(now),
            (Some(start), false) => {
                self.paused_total = self.paused_total.saturating_add(now.saturating_sub(start));
                self.paused_at = None;
            }
            _ => {}
        }
    }

    fn active_time(&self, now: Duration) -> Duration {
        self.paused_at
            .unwrap_or(now)
            .saturating_sub(self.paused_total)
    }

    /// Replaces a pending action. A zero delay is used for forced activation.
    pub fn queue_action(&mut self, now: Duration, delay: Duration, command: [u8; 8]) {
        self.action = Some((self.active_time(now).saturating_add(delay), command));
    }

    #[must_use]
    pub const fn action_pending(&self) -> bool {
        self.action.is_some()
    }

    /// Returns a due action once. No action is delivered during pause.
    #[must_use]
    pub fn take_action(&mut self, now: Duration) -> Option<[u8; 8]> {
        if self.paused_at.is_some() {
            return None;
        }
        let (deadline, command) = self.action?;
        if self.active_time(now) < deadline {
            return None;
        }
        self.action = None;
        Some(command)
    }

    #[must_use]
    pub fn completion_started(&self) -> bool {
        self.completion != Completion::Playing
    }

    /// Starts the authored still once: zero ends now, 255 holds indefinitely.
    pub fn finish_route(&mut self, now: Duration, still_seconds: u8) {
        if self.completion_started() {
            return;
        }
        self.completion = if still_seconds == 255 {
            Completion::Indefinite
        } else {
            Completion::Waiting(
                self.active_time(now)
                    .saturating_add(Duration::from_secs(u64::from(still_seconds))),
            )
        };
    }

    /// Returns true once when the still ends. Pause prevents delivery.
    #[must_use]
    pub fn take_route_end(&mut self, now: Duration) -> bool {
        if self.paused_at.is_some() {
            return false;
        }
        if let Completion::Waiting(deadline) = self.completion
            && self.active_time(now) >= deadline
        {
            self.completion = Completion::Delivered;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn action_fires_at_deadline_once_and_can_be_replaced() {
        let mut timer = MenuTiming::default();
        timer.queue_action(ms(100), ms(200), [1; 8]);
        assert_eq!(timer.take_action(ms(299)), None);
        timer.queue_action(ms(299), Duration::ZERO, [2; 8]);
        assert_eq!(timer.take_action(ms(299)), Some([2; 8]));
        assert!(!timer.action_pending());
        assert_eq!(timer.take_action(ms(1000)), None);
    }

    #[test]
    fn pause_preserves_remaining_delay_and_ignores_repeated_requests() {
        let mut timer = MenuTiming::default();
        timer.queue_action(ms(100), ms(200), [7; 8]);
        timer.set_paused(ms(150), true);
        timer.set_paused(ms(200), true);
        assert_eq!(timer.take_action(ms(5000)), None);
        timer.set_paused(ms(5150), false);
        timer.set_paused(ms(5200), false);
        assert_eq!(timer.take_action(ms(5299)), None);
        assert_eq!(timer.take_action(ms(5300)), Some([7; 8]));
    }

    #[test]
    fn action_queued_during_pause_starts_when_resumed() {
        let mut timer = MenuTiming::default();
        timer.set_paused(ms(100), true);
        timer.queue_action(ms(900), ms(200), [3; 8]);
        timer.set_paused(ms(1000), false);
        assert_eq!(timer.take_action(ms(1199)), None);
        assert_eq!(timer.take_action(ms(1200)), Some([3; 8]));
    }

    #[test]
    fn still_is_started_once_and_pause_holds_its_deadline() {
        let mut timer = MenuTiming::default();
        timer.finish_route(ms(100), 2);
        timer.finish_route(ms(1100), 9);
        timer.set_paused(ms(1100), true);
        assert!(!timer.take_route_end(ms(10000)));
        timer.set_paused(ms(10100), false);
        assert!(!timer.take_route_end(ms(11099)));
        assert!(timer.take_route_end(ms(11100)));
        assert!(!timer.take_route_end(ms(12000)));
        timer.finish_route(ms(12000), 0);
        assert!(!timer.take_route_end(ms(12000)));
    }

    #[test]
    fn route_reset_clears_indefinite_still_and_action_but_preserves_pause() {
        let mut timer = MenuTiming::default();
        timer.finish_route(ms(100), 255);
        assert!(!timer.take_route_end(ms(200)));
        timer.queue_action(ms(200), ms(200), [1; 8]);
        timer.set_paused(ms(300), true);
        timer.reset_route();
        assert!(!timer.action_pending());
        assert!(!timer.completion_started());
        timer.finish_route(ms(500), 0);
        assert!(!timer.take_route_end(ms(500)));
        timer.set_paused(ms(600), false);
        assert!(timer.take_route_end(ms(600)));
    }
    #[test]
    fn indefinite_still_has_no_time_deadline() {
        let mut timer = MenuTiming::default();
        timer.finish_route(ms(100), 255);
        assert!(!timer.take_route_end(Duration::MAX));
    }
}
