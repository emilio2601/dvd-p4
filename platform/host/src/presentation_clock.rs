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

/// Session-selected clock source, evaluated against current device consumption.
/// Contains timing metadata only; the session still owns handoff/EOF policy.
#[derive(Clone, Copy)]
pub(crate) struct AudioPresentationReference {
    pub position: dvd_p4_player_core::PresentationClock,
    pub audio_pts: Option<u64>,
    pub rendered_frames: u64,
    pub paused_ns: u64,
    pub video_clock: bool,
    pub last_pts: u64,
}
impl AudioPresentationReference {
    pub(crate) fn observe(
        &mut self,
        clock: dvd_p4_player_core::presentation::Clock,
        paused_ns: u64,
    ) -> Option<dvd_p4_player_core::PresentationClock> {
        if clock.epoch != self.position.epoch || clock.sample_rate == 0 {
            return None;
        }
        let pts = if self.video_clock {
            let elapsed = clock
                .monotonic_ns
                .saturating_sub(self.position.monotonic_ns)
                .saturating_sub(paused_ns.saturating_sub(self.paused_ns));
            self.position
                .pts_90khz
                .saturating_add(u64::try_from(u128::from(elapsed) * 90_000 / 1_000_000_000).ok()?)
        } else {
            self.audio_pts?.saturating_add(
                u64::try_from(
                    u128::from(clock.rendered_frames.saturating_sub(self.rendered_frames)) * 90_000
                        / u128::from(clock.sample_rate),
                )
                .ok()?,
            )
        };
        // A provisional wall-clock handoff must hold until returned PCM catches up.
        self.last_pts = self.last_pts.max(pts);
        Some(dvd_p4_player_core::PresentationClock {
            pts_90khz: self.last_pts,
            monotonic_ns: clock.monotonic_ns,
            ..self.position
        })
    }
}

#[cfg(test)]
mod audio_reference_tests {
    use super::*;
    use dvd_p4_player_core::{
        PresentationClock, PresentationPolicy, VideoDecision, presentation::Clock,
    };

    #[test]
    fn queued_picture_tracks_stalled_samples_then_recovers_at_each_sample_rate() {
        for rate in [44_100, 48_000, 96_000] {
            let mut reference = AudioPresentationReference {
                position: PresentationClock {
                    epoch: 3,
                    pts_90khz: 90_000,
                    monotonic_ns: 1_000_000_000,
                },
                audio_pts: Some(90_000),
                rendered_frames: 0,
                paused_ns: 0,
                video_clock: false,
                last_pts: 90_000,
            };
            let mut clock = Clock {
                epoch: 3,
                sample_rate: rate,
                rendered_frames: 0,
                monotonic_ns: 1_000_000_000,
                queued_frames: 0,
                underruns: 0,
            };
            // This queued picture was due at 1.1 s. After a 50 ms device stall,
            // it still needs 100 ms of media, rather than the cached 50 ms.
            clock.monotonic_ns += 50_000_000;
            let live = reference.observe(clock, 0).unwrap();
            assert_eq!(live.pts_90khz, 90_000);
            assert_eq!(
                PresentationPolicy::default()
                    .decide(3, 99_000, live)
                    .unwrap(),
                VideoDecision::WaitUntil {
                    deadline_ns: 1_149_000_000,
                    drop_after_ns: 1_250_000_000
                }
            );
            clock.rendered_frames = u64::from(rate / 10);
            clock.monotonic_ns += 100_000_000;
            assert_eq!(reference.observe(clock, 0).unwrap().pts_90khz, 99_000);
            clock.epoch = 4;
            assert!(reference.observe(clock, 0).is_none());
        }
    }

    #[test]
    fn wall_handoff_excludes_pause_and_returned_audio_holds_until_caught_up() {
        let mut reference = AudioPresentationReference {
            position: PresentationClock {
                epoch: 1,
                pts_90khz: 90_000,
                monotonic_ns: 1_000_000_000,
            },
            audio_pts: Some(90_000),
            rendered_frames: 0,
            paused_ns: 0,
            video_clock: true,
            last_pts: 90_000,
        };
        let mut clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 0,
            monotonic_ns: 1_100_000_000,
            queued_frames: 0,
            underruns: 0,
        };
        for step in 1..=99 {
            clock.monotonic_ns = 1_000_000_000 + step * 1_000_003;
            reference.observe(clock, 0).unwrap();
        }
        clock.monotonic_ns = 1_100_000_000;
        assert_eq!(reference.observe(clock, 0).unwrap().pts_90khz, 99_000);
        clock.monotonic_ns += 1_000_000_000;
        assert_eq!(
            reference.observe(clock, 1_000_000_000).unwrap().pts_90khz,
            99_000
        );
        reference.video_clock = false;
        assert_eq!(
            reference.observe(clock, 1_000_000_000).unwrap().pts_90khz,
            99_000
        );
        clock.rendered_frames = 9_600;
        assert_eq!(
            reference.observe(clock, 1_000_000_000).unwrap().pts_90khz,
            108_000
        );
    }
}
