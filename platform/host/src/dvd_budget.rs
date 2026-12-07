//! Admission limits for event-loop work between scheduled presentations.
use std::time::{Duration, Instant};

/// Keep a quarter of the refresh interval for drawing and submission. This is
/// a work-admission deadline, not a replacement for the audio presentation clock.
pub(super) fn background_deadline(completed: Instant, period: Duration) -> Instant {
    completed + period.mul_f64(0.75)
}

pub(super) fn media_deadline(
    now: Instant,
    background: Option<Instant>,
    period: Duration,
) -> Instant {
    let quantum = (period / 8).min(Duration::from_millis(2));
    background.map_or(now + quantum, |deadline| deadline.min(now + quantum))
}

/// A long source hold is not a missed display deadline. Permit background work
/// while the next scheduled picture/field is more than one refresh away.
pub(super) fn allow_idle_work(
    now: Instant,
    previous: Option<Instant>,
    wake: Instant,
    period: Duration,
) -> Option<Instant> {
    if wake.saturating_duration_since(now) > period {
        wake.checked_sub(period / 4)
    } else {
        previous
    }
}

pub(super) fn audio_reserve(period: Duration, sample_rate: u32) -> u64 {
    // Cover two refresh intervals plus the normal event-loop wake interval.
    let reserve = period * 2 + Duration::from_millis(5);
    u64::try_from((reserve.as_nanos() * u128::from(sample_rate)).div_ceil(1_000_000_000))
        .unwrap_or(u64::MAX)
}

pub(super) fn can_yield(has_video: bool, audio_ended: bool, queued: u32, reserve: u64) -> bool {
    has_video && (audio_ended || u64::from(queued) >= reserve)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn media_work_stops_at_the_earlier_deadline_without_extending_an_overdue_turn() {
        let now = Instant::now();
        let period = Duration::from_millis(16);
        assert_eq!(
            media_deadline(now, None, period),
            now + Duration::from_millis(2)
        );
        assert_eq!(
            media_deadline(
                now,
                Some(now.checked_sub(Duration::from_millis(1)).unwrap()),
                period
            ),
            now.checked_sub(Duration::from_millis(1)).unwrap()
        );
        assert_eq!(
            background_deadline(now, period),
            now + Duration::from_millis(12)
        );
        assert_eq!(
            media_deadline(now, None, Duration::from_millis(8)),
            now + Duration::from_millis(1)
        );
    }
    #[test]
    fn sparse_video_uses_its_next_deadline_without_relaxing_a_due_presentation() {
        let now = Instant::now();
        let period = Duration::from_millis(16);
        let expired = Some(now.checked_sub(Duration::from_millis(1)).unwrap());
        assert_eq!(allow_idle_work(now, expired, now, period), expired);
        assert_eq!(allow_idle_work(now, expired, now + period, period), expired);
        let distant = now + Duration::from_secs(1);
        let idle = allow_idle_work(now, expired, distant, period);
        assert_eq!(
            idle,
            Some(distant.checked_sub(Duration::from_millis(4)).unwrap())
        );
        assert_eq!(
            media_deadline(now, idle, period),
            now + Duration::from_millis(2)
        );
    }

    #[test]
    fn time_limit_cannot_starve_pcm_refill_or_the_next_picture() {
        let reserve = audio_reserve(Duration::from_millis(16), 48_000);
        assert_eq!(reserve, 1776);
        assert!(!can_yield(true, false, 1775, reserve));
        assert!(can_yield(true, false, 1776, reserve));
        assert!(!can_yield(false, true, 0, reserve));
        assert!(can_yield(true, true, 0, reserve));
        assert_eq!(audio_reserve(Duration::from_millis(20), 96_000), 4320);
    }
}
