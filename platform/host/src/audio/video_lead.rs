//! Time before a local DVD's first PCM sample, measured on the device clock.
use super::{Duration, StreamInstant};

#[derive(Debug, Default)]
pub(super) struct VideoLead {
    pub video_pts: Option<u64>,
    pub audio_pts: Option<u64>,
    start: Option<StreamInstant>,
}

impl VideoLead {
    /// Return the silent prefix of a device buffer, without consuming PCM credit.
    pub fn prefix(&mut self, at: StreamInstant, frames: usize, rate: u32) -> usize {
        let Some((video, audio)) = self.video_pts.zip(self.audio_pts) else {
            return 0;
        };
        if video >= audio {
            return 0;
        }
        let start = *self.start.get_or_insert(at);
        let ticks = audio - video;
        let end = start
            + Duration::from_secs(ticks / 90_000)
            + Duration::from_nanos((ticks % 90_000 * 1_000_000_000).div_ceil(90_000));
        let remaining = end.duration_since(at).as_nanos();
        let samples = (remaining * u128::from(rate)).div_ceil(1_000_000_000);
        frames.min(usize::try_from(samples).unwrap_or(usize::MAX))
    }

    pub fn start_pending(&self) -> bool {
        self.start.is_none()
    }

    pub fn before_device_start(&self, now: StreamInstant) -> bool {
        self.start.is_some_and(|start| now < start)
    }

    pub fn position(&self, now: StreamInstant) -> Option<u64> {
        let start = self.start?;
        let ticks = now.duration_since(start).as_nanos() * 90_000 / 1_000_000_000;
        let pts = self
            .video_pts?
            .saturating_add(u64::try_from(ticks).unwrap_or(u64::MAX));
        (now >= start && pts < self.audio_pts?).then_some(pts)
    }

    pub fn resume(&mut self, elapsed: Duration) {
        if let Some(start) = &mut self.start {
            *start += elapsed;
        }
    }
}
