//! Host monotonic timing for presentation with no audio device.
use dvd_p4_player_core::output::VideoTiming;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Pause {
    started: Option<u64>,
    total: u64,
}
impl Pause {
    fn offset(&self, now: u64) -> u64 {
        self.total
            .saturating_add(self.started.map_or(0, |start| now.saturating_sub(start)))
    }
    fn set(&mut self, paused: bool, now: u64) {
        if paused {
            self.started.get_or_insert(now);
        } else if let Some(start) = self.started.take() {
            self.total = self.total.saturating_add(now.saturating_sub(start));
        }
    }
}

pub(crate) struct HostVideoClock {
    origin: Instant,
    pause: Mutex<Pause>,
}
impl HostVideoClock {
    pub(crate) fn new() -> Self {
        Self {
            origin: Instant::now(),
            pause: Mutex::new(Pause::default()),
        }
    }
    fn now(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }
    pub(crate) fn snapshot(&self) -> (u64, u64) {
        let pause = self
            .pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = self.now();
        (now, pause.offset(now))
    }
    pub(crate) fn set_paused(&self, paused: bool) {
        let mut state = self
            .pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.set(paused, self.now());
    }
}
impl VideoTiming for HostVideoClock {
    fn is_paused(&self) -> bool {
        self.pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .started
            .is_some()
    }
    fn pause_offset_ns(&self) -> u64 {
        self.snapshot().1
    }
    fn monotonic_now_ns(&self) -> u64 {
        self.now()
    }
    fn remaining_until(&self, monotonic_ns: u64) -> Duration {
        Duration::from_nanos(monotonic_ns.saturating_sub(self.now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_pause_commands_preserve_the_frozen_media_time() {
        let mut pause = Pause::default();
        pause.set(true, 10);
        pause.set(true, 20);
        assert_eq!(30 - pause.offset(30), 10);
        pause.set(false, 40);
        pause.set(false, 50);
        assert_eq!(50 - pause.offset(50), 20);
        pause.set(true, 60);
        assert_eq!(100 - pause.offset(100), 30);
    }
}
