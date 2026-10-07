//! Monotonic fallback timing when a route has no audio clock anchor.
use crate::{PTS_HZ, PresentationClock, PresentationError};

/// Platforms supply monotonic time and the cumulative time held by user pause.
/// Later queued pictures do not move the media anchor. Audio-clock handoff or
/// an epoch change must reset this clock.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SilentVideoClock {
    anchor: Option<PresentationClock>,
    anchor_pause_ns: u64,
    last_monotonic_ns: u64,
    last_pause_ns: u64,
}
impl SilentVideoClock {
    /// Anchors the first picture and returns its pause-adjusted clock reference.
    /// # Errors
    /// Rejects stale epochs, regressing clock counters, and arithmetic overflow.
    pub fn observe(
        &mut self,
        epoch: u32,
        pts_90khz: u64,
        monotonic_ns: u64,
        paused_ns: u64,
    ) -> Result<PresentationClock, PresentationError> {
        if let Some(anchor) = self.anchor {
            if anchor.epoch != epoch {
                return Err(PresentationError::StaleEpoch {
                    expected: anchor.epoch,
                    actual: epoch,
                });
            }
        } else {
            self.anchor = Some(PresentationClock {
                epoch,
                pts_90khz,
                monotonic_ns,
            });
            self.anchor_pause_ns = paused_ns;
            self.last_monotonic_ns = monotonic_ns;
            self.last_pause_ns = paused_ns;
        }
        self.reference(monotonic_ns, paused_ns)
    }

    /// Returns the current media position, excluding all user pause time.
    /// # Errors
    /// Rejects a missing anchor, regressing counters, and arithmetic overflow.
    pub fn position(
        &mut self,
        monotonic_ns: u64,
        paused_ns: u64,
    ) -> Result<PresentationClock, PresentationError> {
        let mut next = *self;
        let anchor = next.reference(monotonic_ns, paused_ns)?;
        let elapsed = monotonic_ns.saturating_sub(anchor.monotonic_ns);
        let ticks = u128::from(elapsed) * u128::from(PTS_HZ) / 1_000_000_000;
        let pts_90khz = anchor
            .pts_90khz
            .checked_add(u64::try_from(ticks).map_err(|_| PresentationError::TimelineOverflow)?)
            .ok_or(PresentationError::TimelineOverflow)?;
        *self = next;
        Ok(PresentationClock {
            pts_90khz,
            monotonic_ns,
            ..anchor
        })
    }

    /// Discards the prior epoch and its pause counter baseline.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn reference(
        &mut self,
        monotonic_ns: u64,
        paused_ns: u64,
    ) -> Result<PresentationClock, PresentationError> {
        let anchor = self.anchor.ok_or(PresentationError::MissingVideoAnchor)?;
        if monotonic_ns < self.last_monotonic_ns || paused_ns < self.last_pause_ns {
            return Err(PresentationError::ClockRegressed);
        }
        let shifted = anchor
            .monotonic_ns
            .checked_add(paused_ns - self.anchor_pause_ns)
            .ok_or(PresentationError::TimelineOverflow)?;
        self.last_monotonic_ns = monotonic_ns;
        self.last_pause_ns = paused_ns;
        Ok(PresentationClock {
            monotonic_ns: shifted,
            ..anchor
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_frames_do_not_move_the_clock_and_pause_freezes_position() {
        let mut clock = SilentVideoClock::default();
        let first = clock.observe(1, 90_000, 1_000_000_000, 0).unwrap();
        assert_eq!(clock.observe(1, 180_000, 2_000_000_000, 0).unwrap(), first);
        assert_eq!(
            clock
                .position(3_000_000_000, 1_000_000_000)
                .unwrap()
                .pts_90khz,
            180_000
        );
        assert_eq!(
            clock
                .position(6_000_000_000, 4_000_000_000)
                .unwrap()
                .pts_90khz,
            180_000
        );
        let reference = clock
            .observe(1, 270_000, 6_000_000_000, 4_000_000_000)
            .unwrap();
        assert_eq!(reference.monotonic_ns, 5_000_000_000);
        assert_eq!(
            clock
                .position(7_000_000_000, 4_000_000_000)
                .unwrap()
                .pts_90khz,
            270_000
        );
    }

    #[test]
    fn reset_and_invalid_observations_do_not_retain_or_corrupt_an_anchor() {
        let mut clock = SilentVideoClock::default();
        assert_eq!(
            clock.position(1, 0),
            Err(PresentationError::MissingVideoAnchor)
        );
        clock.observe(3, 900, 100, 20).unwrap();
        let saved = clock;
        assert!(clock.observe(2, 900, 100, 20).is_err());
        assert_eq!(
            clock.position(99, 20),
            Err(PresentationError::ClockRegressed)
        );
        assert_eq!(
            clock.position(101, 19),
            Err(PresentationError::ClockRegressed)
        );
        assert_eq!(clock, saved);
        clock.reset();
        assert_eq!(clock.observe(4, 7, 0, 0).unwrap().pts_90khz, 7);
        let mut overflow = SilentVideoClock::default();
        overflow.observe(1, u64::MAX, 0, 0).unwrap();
        let saved = overflow;
        assert_eq!(
            overflow.position(1_000_000_000, 0),
            Err(PresentationError::TimelineOverflow)
        );
        assert_eq!(overflow, saved);
    }
}

// Shared platform policy for bounded video backpressure with absent PCM.
use core::time::Duration;

/// Audio-master handoff when video backpressure prevents forward demux.
/// Platforms reset this state at each discontinuity and subtract user pause.
#[derive(Debug, Default)]
pub struct Handoff {
    wall: Option<(Duration, u64)>,
    last_pts: Option<u64>,
}

/// One output-queue and pause-adjusted monotonic observation.
#[derive(Clone, Copy)]
pub struct Input {
    pub now: Duration,
    pub audio_pts: Option<u64>,
    pub video_pts: Option<u64>,
    pub audio_empty: bool,
    pub video_blocked: bool,
    pub audio: AudioState,
}

/// The producer's audio completion state; an empty queue is not EOF.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum AudioState {
    Running,
    Ended,
    Silent,
}

/// A change of presentation-clock source.
#[derive(Debug, Eq, PartialEq)]
pub enum Change {
    None,
    Video,
    Audio,
}

/// A media position that never regresses when late PCM returns.
pub struct Position {
    pub pts: u64,
    pub video_clock: bool,
    pub change: Change,
}

impl Handoff {
    /// Creates a clock with no media anchor.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            wall: None,
            last_pts: None,
        }
    }
    /// Whether provisional monotonic video timing is active.
    #[must_use]
    pub fn is_video_clock(&self) -> bool {
        self.wall.is_some()
    }

    /// Advances on monotonic time when video blocks behind empty PCM.
    /// Returns `None` until an audio or permitted video anchor is available.
    pub fn observe(&mut self, input: Input) -> Option<Position> {
        let video_clock = input.audio == AudioState::Silent
            || input.audio_empty
                && (input.audio == AudioState::Ended || self.wall.is_some() || input.video_blocked);
        let base = input
            .audio_pts
            .or(input.video_pts.filter(|_| video_clock))
            .or(self.last_pts.filter(|_| video_clock))?;
        let mut pts = base.max(self.last_pts.unwrap_or(base));
        let change;
        if video_clock {
            change = if self.wall.is_none() {
                Change::Video
            } else {
                Change::None
            };
            let (start, origin) = *self.wall.get_or_insert((input.now, pts));
            let elapsed = input.now.saturating_sub(start);
            let ticks = u64::try_from(elapsed.as_micros())
                .unwrap_or(u64::MAX)
                .saturating_mul(90)
                / 1000;
            pts = origin.saturating_add(ticks).max(pts);
        } else {
            change = if self.wall.take().is_some() {
                Change::Audio
            } else {
                Change::None
            };
            // PCM can return after an underrun. Hold the previous video position
            // until audio catches up, so the handoff cannot move time backwards.
        }
        self.last_pts = Some(pts);
        Some(Position {
            pts,
            video_clock,
            change,
        })
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::*;

    fn input(seconds: u64, audio_pts: u64, empty: bool, blocked: bool) -> Input {
        Input {
            now: Duration::from_secs(seconds),
            audio_pts: Some(audio_pts),
            video_pts: Some(audio_pts + 3003),
            audio_empty: empty,
            video_blocked: blocked,
            audio: AudioState::Running,
        }
    }

    #[test]
    fn full_video_queue_releases_without_guessing_audio_eof() {
        let mut clock = Handoff::default();
        assert!(
            !clock
                .observe(input(0, 90_000, false, true))
                .unwrap()
                .video_clock
        );
        let start = clock.observe(input(1, 180_000, true, true)).unwrap();
        assert_eq!(start.change, Change::Video);
        // The clock continues when the queue has space. EOF is still unknown.
        let tail = clock.observe(input(21, 180_000, true, false)).unwrap();
        assert_eq!(tail.pts, 1_980_000);
        assert!(tail.video_clock);
    }

    #[test]
    fn resumed_audio_holds_video_until_it_catches_up() {
        let mut clock = Handoff::default();
        clock.observe(input(0, 90_000, true, true)).unwrap();
        assert_eq!(
            clock.observe(input(2, 90_000, true, false)).unwrap().pts,
            270_000
        );
        let resumed = clock.observe(input(3, 180_000, false, true)).unwrap();
        assert_eq!(resumed.change, Change::Audio);
        assert_eq!(resumed.pts, 270_000);
        assert!(!resumed.video_clock);
        assert_eq!(
            clock.observe(input(4, 360_000, false, false)).unwrap().pts,
            360_000
        );
        let restart = clock.observe(input(5, 360_000, true, true)).unwrap();
        assert_eq!(restart.change, Change::Video);
        assert_eq!(restart.pts, 360_000);
    }

    #[test]
    fn pending_audio_and_short_video_queues_keep_the_audio_clock() {
        let mut clock = Handoff::default();
        for sample in [
            input(0, 90_000, false, true),
            input(15, 90_000, true, false),
        ] {
            let position = clock.observe(sample).unwrap();
            assert_eq!(position.pts, 90_000);
            assert!(!position.video_clock);
        }
        let mut startup = input(0, 0, true, false);
        startup.audio_pts = None;
        assert!(Handoff::default().observe(startup).is_none());
    }

    #[test]
    fn video_only_start_and_tail_seek_need_no_audio_anchor() {
        let mut clock = Handoff::default();
        let mut sample = input(10, 0, true, true);
        sample.audio_pts = None;
        sample.video_pts = Some(900_000);
        assert_eq!(clock.observe(sample).unwrap().pts, 900_000);
        // The caller subtracts cumulative pause time from the host clock.
        assert_eq!(
            clock.observe(input(10, 0, true, false)).unwrap().pts,
            900_000
        );
        assert_eq!(
            clock.observe(input(11, 0, true, false)).unwrap().pts,
            990_000
        );
        let resumed = clock.observe(input(12, 990_000, false, false)).unwrap();
        assert_eq!(resumed.change, Change::Audio);
        assert_eq!(resumed.pts, 990_000);
        assert!(!resumed.video_clock);
    }
}
