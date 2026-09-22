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
