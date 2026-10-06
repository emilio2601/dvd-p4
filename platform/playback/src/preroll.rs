//! Presentation filtering after decoder restart. Audio uses the 720 kHz clock.

/// Samples before the target cannot enter the new output epoch. DVD audio is
/// 48 kHz, so each sample frame spans 15 ticks. Round a partial sample upward.
#[must_use]
pub fn audio_skip(first_tick: u64, frames: usize, target: Option<u64>) -> usize {
    audio_skip_rate(first_tick, frames, target, 48_000)
}

/// Return the sample count before a target at the selected PCM rate.
#[must_use]
pub fn audio_skip_rate(
    first_tick: u64,
    frames: usize,
    target: Option<u64>,
    sample_rate_hz: u32,
) -> usize {
    let ticks = target.unwrap_or(0).saturating_sub(first_tick);
    let count = (u128::from(ticks) * u128::from(sample_rate_hz)).div_ceil(720_000);
    usize::try_from(count).unwrap_or(usize::MAX).min(frames)
}

/// Stateful caption and subtitle processing must precede this presentation test.
#[must_use]
pub fn present_video(pts_90khz: u64, target: Option<u64>) -> bool {
    target.is_none_or(|tick| pts_90khz >= tick.div_ceil(8))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_sample_and_picture_boundaries() {
        assert_eq!(audio_skip(720_000, 80, Some(720_001)), 1);
        assert_eq!(audio_skip(720_000, 80, Some(720_060)), 4);
        assert_eq!(audio_skip(720_000, 80, Some(u64::MAX)), 80);
        assert_eq!(audio_skip(720_000, 80, None), 0);
        assert!(!present_video(90_000, Some(720_001)));
        assert!(present_video(90_001, Some(720_001)));
        assert!(present_video(u64::MAX, Some(u64::MAX)));
    }
}
