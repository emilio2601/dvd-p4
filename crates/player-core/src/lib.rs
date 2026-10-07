#![no_std]
#![doc = "Portable audio-master presentation timing and bounded credit policy."]

pub mod control;
pub mod decode_budget;
pub mod geometry;
pub mod menu_timing;
pub mod output;
pub mod presentation;
pub mod video_clock;

#[cfg(test)]
extern crate std;

use presentation::{AudioConfig, AudioData, Clock};

/// MPEG system-clock frequency used by companion timestamps.
pub const PTS_HZ: u64 = 90_000;
const PTS_MODULUS: u64 = 1 << 33;
const PTS_HALF_RANGE: u64 = PTS_MODULUS / 2;
/// Largest disagreement between a packet's PTS and the PTS implied by its
/// sample index that still counts as the same continuous stream.
pub const AUDIO_PTS_TOLERANCE_90KHZ: u64 = 90;

/// Presentation-policy failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PresentationError {
    /// A payload belongs to a different discontinuity epoch.
    StaleEpoch { expected: u32, actual: u32 },
    /// An audio packet began before the next expected sample.
    NonContiguousAudio { expected: u64, actual: u64 },
    /// Packet PTS did not agree with its absolute sample position.
    InconsistentAudioPts { expected: u64, actual: u64 },
    /// A clock observation used a different audio sample rate.
    ClockSampleRate { expected: u32, actual: u32 },
    /// A clock observation moved backward.
    ClockRegressed,
    /// Timing was requested before the first audio packet established an anchor.
    MissingAudioAnchor,
    /// PCM arrived after the producer closed this epoch's audio stream.
    AudioEnded,
    /// Video timing was requested before an explicit PTS established an anchor.
    MissingVideoAnchor,
    /// A raw PES timestamp exceeded its 33-bit field or regressed after
    /// presentation reordering.
    InvalidVideoPts,
    /// A decoded picture reported an invalid rational presentation duration.
    InvalidVideoDuration,
    /// Integer arithmetic exceeded the representable timeline.
    TimelineOverflow,
}

/// One video frame's unwrapped start time and rounded 90 kHz duration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoTimestamp {
    pub pts_90khz: u64,
    pub duration_90khz: u32,
}

/// Presentation-order video PTS unwrapping and bounded missing-PTS inference.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VideoTimeline {
    last_pts: Option<u64>,
    next_pts: Option<u64>,
}

impl VideoTimeline {
    /// Creates a timeline awaiting its first explicit 33-bit PES PTS.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_pts: None,
            next_pts: None,
        }
    }

    /// Creates a timeline with a container-provided first presentation time.
    ///
    /// Use this when the first displayed pictures can lack PES PTS. An explicit
    /// first picture PTS takes precedence over this hint.
    ///
    /// # Errors
    ///
    /// Returns an error if the hint is outside the 33-bit PTS range.
    pub const fn with_initial_pts(pts_90khz: u64) -> Result<Self, PresentationError> {
        if pts_90khz >= PTS_MODULUS {
            return Err(PresentationError::InvalidVideoPts);
        }
        Ok(Self {
            last_pts: None,
            next_pts: Some(pts_90khz),
        })
    }

    /// Resolves one presentation-ordered frame timestamp.
    ///
    /// An explicit raw PTS is unwrapped at the 33-bit boundary. A frame without
    /// a PTS follows the exact prior output duration rounded to the closest
    /// 90 kHz tick. Explicit timestamps correct any accumulated rounding.
    ///
    /// # Errors
    ///
    /// Returns an error without an initial or explicit PTS, for a regressing or
    /// out-of-range timestamp, an invalid duration, or arithmetic overflow.
    pub fn resolve(
        &mut self,
        raw_pts_90khz: Option<u64>,
        duration_numerator: u32,
        duration_denominator: u32,
    ) -> Result<VideoTimestamp, PresentationError> {
        if duration_denominator == 0 {
            return Err(PresentationError::InvalidVideoDuration);
        }
        let numerator = u64::from(duration_numerator)
            .checked_mul(PTS_HZ)
            .ok_or(PresentationError::TimelineOverflow)?;
        let denominator = u64::from(duration_denominator);
        let duration_90khz = numerator
            .checked_add(denominator / 2)
            .ok_or(PresentationError::TimelineOverflow)?
            / denominator;
        let duration_90khz = u32::try_from(duration_90khz.max(1))
            .map_err(|_| PresentationError::InvalidVideoDuration)?;

        let pts_90khz = if let Some(raw) = raw_pts_90khz {
            if raw >= PTS_MODULUS {
                return Err(PresentationError::InvalidVideoPts);
            }
            if let Some(last) = self.last_pts {
                let base = last & !(PTS_MODULUS - 1);
                let mut candidate = base
                    .checked_add(raw)
                    .ok_or(PresentationError::TimelineOverflow)?;
                if candidate.saturating_add(PTS_HALF_RANGE) < last {
                    candidate = candidate
                        .checked_add(PTS_MODULUS)
                        .ok_or(PresentationError::TimelineOverflow)?;
                }
                if candidate > last.saturating_add(PTS_HALF_RANGE) {
                    candidate = candidate
                        .checked_sub(PTS_MODULUS)
                        .ok_or(PresentationError::InvalidVideoPts)?;
                }
                if candidate < last {
                    return Err(PresentationError::InvalidVideoPts);
                }
                candidate
            } else {
                raw
            }
        } else {
            self.next_pts.ok_or(PresentationError::MissingVideoAnchor)?
        };
        self.last_pts = Some(pts_90khz);
        self.next_pts = Some(
            pts_90khz
                .checked_add(u64::from(duration_90khz))
                .ok_or(PresentationError::TimelineOverflow)?,
        );
        Ok(VideoTimestamp {
            pts_90khz,
            duration_90khz,
        })
    }
}

/// Receiver-owned bounded-capacity accounting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CreditWindow {
    capacity: u32,
    available: u32,
}

impl CreditWindow {
    /// Creates a full window. A zero-capacity window is valid but cannot accept
    /// data.
    #[must_use]
    pub const fn new(capacity: u32) -> Self {
        Self {
            capacity,
            available: capacity,
        }
    }

    /// Maximum units owned by the receiver.
    #[must_use]
    pub const fn capacity(self) -> u32 {
        self.capacity
    }

    /// Units granted but not yet consumed by incoming data.
    #[must_use]
    pub const fn available(self) -> u32 {
        self.available
    }

    /// Units currently held by incoming or queued data.
    #[must_use]
    pub const fn in_use(self) -> u32 {
        self.capacity - self.available
    }

    /// Consumes previously granted receiver capacity.
    ///
    /// # Errors
    ///
    /// Returns the requested and available counts when the peer exceeded its
    /// grant.
    pub fn consume(&mut self, units: u32) -> Result<(), CreditError> {
        if units > self.available {
            return Err(CreditError::Exceeded {
                requested: units,
                available: self.available,
            });
        }
        self.available -= units;
        Ok(())
    }

    /// Returns capacity after receiver storage becomes reusable.
    ///
    /// # Errors
    ///
    /// Returns the released and in-use counts if capacity would be returned
    /// twice.
    pub fn release(&mut self, units: u32) -> Result<(), CreditError> {
        let in_use = self.in_use();
        if units > in_use {
            return Err(CreditError::OverReleased {
                released: units,
                in_use,
            });
        }
        self.available += units;
        Ok(())
    }

    /// Drops all outstanding ownership at an epoch boundary.
    pub fn reset(&mut self) {
        self.available = self.capacity;
    }
}

/// Credit-accounting violation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CreditError {
    /// The sender used more than the receiver had granted.
    Exceeded { requested: u32, available: u32 },
    /// Storage was reported reusable more than once.
    OverReleased { released: u32, in_use: u32 },
}

/// Media position paired with the platform monotonic clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentationClock {
    /// Discontinuity generation.
    pub epoch: u32,
    /// Media playhead or timing reference in the unwrapped 90 kHz timeline.
    pub pts_90khz: u64,
    /// Monotonic time at which the observation was made.
    pub monotonic_ns: u64,
}

/// Validates audio continuity and correlates rendered samples with PTS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioTimeline {
    config: AudioConfig,
    anchor: Option<AudioAnchor>,
    next_sample: u64,
    last_clock: Option<Clock>,
    audio_ended: bool,
    tail_clock: Option<video_clock::SilentVideoClock>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AudioAnchor {
    pts_90khz: u64,
    first_sample: u64,
}

impl AudioTimeline {
    /// Starts a fresh discontinuity epoch.
    #[must_use]
    pub const fn new(config: AudioConfig) -> Self {
        Self {
            config,
            anchor: None,
            next_sample: 0,
            last_clock: None,
            audio_ended: false,
            tail_clock: None,
        }
    }

    /// Whether accepted audio has established a media-time anchor.
    #[must_use]
    pub const fn has_anchor(&self) -> bool {
        self.anchor.is_some()
    }

    /// Declares that all PCM for this epoch has been accepted. Repeated calls
    /// are harmless. An empty queue alone does not declare the end of audio.
    pub fn finish_audio(&mut self) {
        self.audio_ended = true;
    }

    /// Validates the producer's final sample index before closing audio.
    /// # Errors
    /// Rejects a different epoch or a final index that does not match accepted PCM.
    pub fn finish_audio_at(
        &mut self,
        end: presentation::AudioEnd,
    ) -> Result<(), PresentationError> {
        self.check_epoch(end.epoch)?;
        if end.end_sample != self.next_sample {
            return Err(PresentationError::NonContiguousAudio {
                expected: self.next_sample,
                actual: end.end_sample,
            });
        }
        self.finish_audio();
        Ok(())
    }

    /// Whether declared audio completion has reached the output device.
    #[must_use]
    pub fn is_finished_and_drained(&self) -> bool {
        self.audio_ended
            && self.last_clock.is_some_and(|clock| {
                clock.rendered_frames == self.next_sample && clock.queued_frames == 0
            })
    }

    /// Correlates consumed PCM, then advances on monotonic time after the
    /// declared final sample drains. User pause time does not advance the tail.
    /// Platforms must sample monotonic time and cumulative pause time together.
    /// # Errors
    /// Rejects invalid audio clocks, regressing pause counters, and overflow.
    pub fn observe_presentation_clock(
        &mut self,
        clock: Clock,
        paused_ns: u64,
    ) -> Result<PresentationClock, PresentationError> {
        let mut next = *self;
        let position = next.observe_clock(clock)?;
        if next.tail_clock.is_some() && clock.queued_frames != 0 {
            return Err(PresentationError::ClockRegressed);
        }
        if next.audio_ended && clock.rendered_frames > next.next_sample {
            return Err(PresentationError::NonContiguousAudio {
                expected: next.next_sample,
                actual: clock.rendered_frames,
            });
        }
        let position = if next.audio_ended
            && clock.rendered_frames == next.next_sample
            && clock.queued_frames == 0
        {
            let tail = next
                .tail_clock
                .get_or_insert_with(video_clock::SilentVideoClock::default);
            tail.observe(
                position.epoch,
                position.pts_90khz,
                clock.monotonic_ns,
                paused_ns,
            )?;
            tail.position(clock.monotonic_ns, paused_ns)?
        } else {
            position
        };
        *self = next;
        Ok(position)
    }

    /// Active discontinuity epoch.
    #[must_use]
    pub const fn epoch(&self) -> u32 {
        self.config.epoch
    }

    /// Accepts packet metadata after receiver credit has been consumed.
    ///
    /// The first packet establishes the PTS/sample correlation. Later packets
    /// must not regress, and their timestamps must agree with the
    /// sample-derived PTS to within [`AUDIO_PTS_TOLERANCE_90KHZ`], which
    /// absorbs multiplexer rounding while still exposing a discontinuity that
    /// should have started a new epoch.
    ///
    /// Returns the sample frames missing between the previous packet and this
    /// one. A gap whose PTS still agrees with the sample index is a packet the
    /// link lost, not a discontinuity; the sink plays it as silence.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale epoch, regressing sample index,
    /// inconsistent timestamp, or arithmetic overflow.
    pub fn accept_audio(&mut self, packet: &AudioData<'_>) -> Result<u64, PresentationError> {
        self.check_epoch(packet.epoch)?;
        if self.audio_ended {
            return Err(PresentationError::AudioEnded);
        }
        let mut missing = 0;
        if let Some(anchor) = self.anchor {
            missing = packet.first_sample.checked_sub(self.next_sample).ok_or(
                PresentationError::NonContiguousAudio {
                    expected: self.next_sample,
                    actual: packet.first_sample,
                },
            )?;
            let expected = pts_for_sample(anchor, packet.first_sample, self.config.sample_rate)?;
            if expected.abs_diff(packet.pts_90khz) > AUDIO_PTS_TOLERANCE_90KHZ {
                return Err(PresentationError::InconsistentAudioPts {
                    expected,
                    actual: packet.pts_90khz,
                });
            }
        } else {
            self.anchor = Some(AudioAnchor {
                pts_90khz: packet.pts_90khz,
                first_sample: packet.first_sample,
            });
        }
        self.next_sample = packet
            .first_sample
            .checked_add(u64::from(packet.frames))
            .ok_or(PresentationError::TimelineOverflow)?;
        Ok(missing)
    }

    /// Converts a rendered-sample observation into the master presentation
    /// clock and rejects regressing backend observations.
    ///
    /// A rendered position before the epoch's first accepted sample means the
    /// sink has not yet reached this epoch's audio and reports the anchor PTS.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale epoch, sample-rate mismatch, regressing
    /// observation, missing audio anchor, or arithmetic overflow.
    pub fn observe_clock(&mut self, clock: Clock) -> Result<PresentationClock, PresentationError> {
        self.check_epoch(clock.epoch)?;
        if clock.sample_rate != self.config.sample_rate {
            return Err(PresentationError::ClockSampleRate {
                expected: self.config.sample_rate,
                actual: clock.sample_rate,
            });
        }
        if self.last_clock.is_some_and(|previous| {
            clock.rendered_frames < previous.rendered_frames
                || clock.monotonic_ns < previous.monotonic_ns
        }) {
            return Err(PresentationError::ClockRegressed);
        }
        let anchor = self.anchor.ok_or(PresentationError::MissingAudioAnchor)?;
        let pts_90khz = if clock.rendered_frames < anchor.first_sample {
            anchor.pts_90khz
        } else {
            pts_for_sample(anchor, clock.rendered_frames, clock.sample_rate)?
        };
        self.last_clock = Some(clock);
        Ok(PresentationClock {
            epoch: clock.epoch,
            pts_90khz,
            monotonic_ns: clock.monotonic_ns,
        })
    }

    fn check_epoch(&self, actual: u32) -> Result<(), PresentationError> {
        if actual == self.config.epoch {
            Ok(())
        } else {
            Err(PresentationError::StaleEpoch {
                expected: self.config.epoch,
                actual,
            })
        }
    }
}

/// Tunable video scheduling thresholds in 90 kHz ticks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentationPolicy {
    /// A frame no farther ahead than this may be presented immediately.
    pub early_tolerance_90khz: u32,
    /// A frame at least this far behind the playhead is dropped.
    pub late_drop_90khz: u32,
}

impl Default for PresentationPolicy {
    fn default() -> Self {
        Self {
            early_tolerance_90khz: 90,
            late_drop_90khz: 9_000,
        }
    }
}

impl PresentationPolicy {
    /// Chooses whether a complete video frame should wait, present, or be
    /// dropped against an audio-clock observation.
    ///
    /// Frames that are not dropped carry the monotonic time at which they
    /// become late by `late_drop_90khz`, so the presentation worker can drop a
    /// frame that stalled in its queue after this decision was made.
    ///
    /// # Errors
    ///
    /// Returns an error when the frame and clock belong to different epochs or
    /// when conversion of a future deadline overflows.
    pub fn decide(
        self,
        frame_epoch: u32,
        frame_pts_90khz: u64,
        clock: PresentationClock,
    ) -> Result<VideoDecision, PresentationError> {
        if frame_epoch != clock.epoch {
            return Err(PresentationError::StaleEpoch {
                expected: clock.epoch,
                actual: frame_epoch,
            });
        }
        let late_drop = u64::from(self.late_drop_90khz);
        if frame_pts_90khz >= clock.pts_90khz {
            let ahead = frame_pts_90khz - clock.pts_90khz;
            let drop_after_ns = monotonic_after(
                clock.monotonic_ns,
                ahead
                    .checked_add(late_drop)
                    .ok_or(PresentationError::TimelineOverflow)?,
            )?;
            if ahead <= u64::from(self.early_tolerance_90khz) {
                return Ok(VideoDecision::Present { drop_after_ns });
            }
            let deadline_ns = monotonic_after(
                clock.monotonic_ns,
                ahead - u64::from(self.early_tolerance_90khz),
            )?;
            return Ok(VideoDecision::WaitUntil {
                deadline_ns,
                drop_after_ns,
            });
        }

        let late = clock.pts_90khz - frame_pts_90khz;
        if late >= late_drop {
            Ok(VideoDecision::DropLate { late_90khz: late })
        } else {
            Ok(VideoDecision::Present {
                drop_after_ns: monotonic_after(clock.monotonic_ns, late_drop - late)?,
            })
        }
    }
}

/// Result of comparing one complete video frame with the audio master clock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoDecision {
    /// Sleep or arm a timer until this monotonic deadline, then present unless
    /// `drop_after_ns` has already passed.
    WaitUntil {
        deadline_ns: u64,
        drop_after_ns: u64,
    },
    /// Submit the complete frame at this presentation boundary unless
    /// `drop_after_ns` has already passed.
    Present { drop_after_ns: u64 },
    /// Return the frame's credit without submitting it to the display.
    DropLate { late_90khz: u64 },
}

fn pts_for_sample(
    anchor: AudioAnchor,
    sample: u64,
    sample_rate: u32,
) -> Result<u64, PresentationError> {
    let delta = sample
        .checked_sub(anchor.first_sample)
        .ok_or(PresentationError::ClockRegressed)?;
    let ticks = u128::from(delta)
        .checked_mul(u128::from(PTS_HZ))
        .ok_or(PresentationError::TimelineOverflow)?
        / u128::from(sample_rate);
    let ticks = u64::try_from(ticks).map_err(|_| PresentationError::TimelineOverflow)?;
    anchor
        .pts_90khz
        .checked_add(ticks)
        .ok_or(PresentationError::TimelineOverflow)
}

fn monotonic_after(monotonic_ns: u64, ticks: u64) -> Result<u64, PresentationError> {
    monotonic_ns
        .checked_add(ticks_to_ns(ticks)?)
        .ok_or(PresentationError::TimelineOverflow)
}

fn ticks_to_ns(ticks: u64) -> Result<u64, PresentationError> {
    let ns = u128::from(ticks)
        .checked_mul(1_000_000_000)
        .ok_or(PresentationError::TimelineOverflow)?
        / u128::from(PTS_HZ);
    u64::try_from(ns).map_err(|_| PresentationError::TimelineOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::SampleFormat;

    const AUDIO: AudioConfig = AudioConfig {
        epoch: 7,
        sample_rate: 48_000,
        channels: 2,
        format: SampleFormat::Signed16LittleEndian,
    };

    fn packet(first_sample: u64, frames: u32, pts_90khz: u64) -> AudioData<'static> {
        AudioData {
            epoch: 7,
            pts_90khz,
            first_sample,
            frames,
            samples_le: &[],
        }
    }

    fn clock(rendered_frames: u64, monotonic_ns: u64) -> Clock {
        Clock {
            epoch: 7,
            sample_rate: 48_000,
            rendered_frames,
            monotonic_ns,
            queued_frames: 0,
            underruns: 0,
        }
    }

    #[test]
    fn audio_tail_requires_explicit_end_and_drain_then_excludes_pause() {
        let config = AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: presentation::SampleFormat::Signed16LittleEndian,
        };
        let mut timeline = AudioTimeline::new(config);
        let packet = AudioData {
            epoch: 1,
            pts_90khz: 90_000,
            first_sample: 0,
            frames: 48_000,
            samples_le: &[],
        };
        timeline.accept_audio(&packet).unwrap();
        let mut clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 48_000,
            monotonic_ns: 1_000_000_000,
            queued_frames: 0,
            underruns: 1,
        };
        assert_eq!(
            timeline
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            180_000
        );
        clock.monotonic_ns = 2_000_000_000;
        assert_eq!(
            timeline
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            180_000
        );
        timeline.finish_audio();
        let saved = timeline;
        timeline.finish_audio();
        assert_eq!(timeline, saved);
        assert_eq!(
            timeline.accept_audio(&packet),
            Err(PresentationError::AudioEnded)
        );
        assert_eq!(
            timeline
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            180_000
        );
        for (seconds, paused_seconds, expected) in [
            (3, 0, 270_000),
            (5, 2, 270_000),
            (6, 3, 270_000),
            (7, 3, 360_000),
        ] {
            clock.monotonic_ns = seconds * 1_000_000_000;
            assert_eq!(
                timeline
                    .observe_presentation_clock(clock, paused_seconds * 1_000_000_000)
                    .unwrap()
                    .pts_90khz,
                expected
            );
        }
        let saved = timeline;
        for (invalid, pause) in [
            (Clock { epoch: 2, ..clock }, 3_000_000_000),
            (
                Clock {
                    rendered_frames: 48_001,
                    ..clock
                },
                3_000_000_000,
            ),
            (
                Clock {
                    queued_frames: 1,
                    ..clock
                },
                3_000_000_000,
            ),
            (clock, 2_000_000_000),
        ] {
            assert!(timeline.observe_presentation_clock(invalid, pause).is_err());
            assert_eq!(timeline, saved);
        }
        timeline = AudioTimeline::new(config);
        timeline.accept_audio(&packet).unwrap();
        assert_eq!(
            timeline
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            180_000
        );
    }

    #[test]
    fn declared_audio_end_waits_for_final_consumed_sample() {
        let mut timeline = AudioTimeline::new(AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: presentation::SampleFormat::Signed16LittleEndian,
        });
        timeline
            .accept_audio(&AudioData {
                epoch: 1,
                pts_90khz: 90_000,
                first_sample: 0,
                frames: 48_000,
                samples_le: &[],
            })
            .unwrap();
        timeline.finish_audio();
        let mut clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 24_000,
            monotonic_ns: 1_000_000_000,
            queued_frames: 24_000,
            underruns: 0,
        };
        assert_eq!(
            timeline
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            135_000
        );
        clock.monotonic_ns = 5_000_000_000;
        assert_eq!(
            timeline
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            135_000
        );
        clock.rendered_frames = 48_000;
        clock.queued_frames = 0;
        assert_eq!(
            timeline
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            180_000
        );
        clock.monotonic_ns = 6_000_000_000;
        assert_eq!(
            timeline
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            270_000
        );
    }

    #[test]
    fn credit_window_never_overcommits_or_double_releases() {
        let mut window = CreditWindow::new(3);
        assert_eq!(window.consume(2), Ok(()));
        assert_eq!(window.available(), 1);
        assert_eq!(window.in_use(), 2);
        assert_eq!(
            window.consume(2),
            Err(CreditError::Exceeded {
                requested: 2,
                available: 1
            })
        );
        assert_eq!(window.release(1), Ok(()));
        assert_eq!(
            window.release(2),
            Err(CreditError::OverReleased {
                released: 2,
                in_use: 1
            })
        );
        window.reset();
        assert_eq!(window.available(), 3);
    }

    #[test]
    fn audio_timeline_reports_lost_samples_but_rejects_regression_and_pts_drift() {
        let mut timeline = AudioTimeline::new(AUDIO);
        assert_eq!(timeline.accept_audio(&packet(0, 480, 90_000)), Ok(0));
        assert_eq!(timeline.accept_audio(&packet(480, 480, 90_900)), Ok(0));
        assert_eq!(timeline.accept_audio(&packet(1_440, 480, 92_700)), Ok(480));
        assert_eq!(
            timeline.accept_audio(&packet(1_919, 480, 93_598)),
            Err(PresentationError::NonContiguousAudio {
                expected: 1_920,
                actual: 1_919
            })
        );
        assert_eq!(
            timeline.accept_audio(&packet(1_920, 480, 93_691)),
            Err(PresentationError::InconsistentAudioPts {
                expected: 93_600,
                actual: 93_691
            })
        );
        assert_eq!(
            timeline.accept_audio(&packet(2_880, 480, 95_500)),
            Err(PresentationError::InconsistentAudioPts {
                expected: 95_400,
                actual: 95_500
            })
        );
    }

    #[test]
    fn rendered_audio_samples_define_the_master_pts() {
        let mut timeline = AudioTimeline::new(AUDIO);
        timeline.accept_audio(&packet(4_800, 480, 180_000)).unwrap();
        assert_eq!(
            timeline.observe_clock(clock(4_000, 1_500_000_000)),
            Ok(PresentationClock {
                epoch: 7,
                pts_90khz: 180_000,
                monotonic_ns: 1_500_000_000
            })
        );
        assert_eq!(
            timeline.observe_clock(clock(5_280, 2_000_000_000)),
            Ok(PresentationClock {
                epoch: 7,
                pts_90khz: 180_900,
                monotonic_ns: 2_000_000_000
            })
        );
        assert_eq!(
            timeline.observe_clock(clock(5_000, 2_100_000_000)),
            Err(PresentationError::ClockRegressed)
        );
    }

    #[test]
    fn video_wait_present_and_drop_are_audio_clock_relative() {
        let policy = PresentationPolicy::default();
        let observation = PresentationClock {
            epoch: 7,
            pts_90khz: 90_000,
            monotonic_ns: 1_000_000_000,
        };
        assert_eq!(
            policy.decide(7, 90_090, observation),
            Ok(VideoDecision::Present {
                drop_after_ns: 1_101_000_000
            })
        );
        assert_eq!(
            policy.decide(7, 99_090, observation),
            Ok(VideoDecision::WaitUntil {
                deadline_ns: 1_100_000_000,
                drop_after_ns: 1_201_000_000
            })
        );
        assert_eq!(
            policy.decide(7, 85_500, observation),
            Ok(VideoDecision::Present {
                drop_after_ns: 1_050_000_000
            })
        );
        assert_eq!(
            policy.decide(7, 81_000, observation),
            Ok(VideoDecision::DropLate { late_90khz: 9_000 })
        );
    }

    #[test]
    fn epochs_are_not_silently_mixed() {
        let policy = PresentationPolicy::default();
        let observation = PresentationClock {
            epoch: 8,
            pts_90khz: 0,
            monotonic_ns: 0,
        };
        assert_eq!(
            policy.decide(7, 0, observation),
            Err(PresentationError::StaleEpoch {
                expected: 8,
                actual: 7
            })
        );
    }

    #[test]
    fn video_timeline_infers_sparse_pts_and_accepts_wrap() {
        let mut timeline = VideoTimeline::new();
        assert_eq!(
            timeline.resolve(Some((1 << 33) - 3_003), 1_001, 30_000),
            Ok(VideoTimestamp {
                pts_90khz: (1 << 33) - 3_003,
                duration_90khz: 3_003,
            })
        );
        assert_eq!(
            timeline.resolve(None, 1_001, 30_000),
            Ok(VideoTimestamp {
                pts_90khz: 1 << 33,
                duration_90khz: 3_003,
            })
        );
        assert_eq!(
            timeline.resolve(Some(3_003), 1_001, 30_000),
            Ok(VideoTimestamp {
                pts_90khz: (1 << 33) + 3_003,
                duration_90khz: 3_003,
            })
        );
    }

    #[test]
    fn video_timeline_initial_hint_yields_to_explicit_pts_and_accepts_wrap() {
        let mut hinted = VideoTimeline::with_initial_pts(90_000).unwrap();
        assert_eq!(hinted.resolve(None, 1, 25).unwrap().pts_90khz, 90_000);
        assert_eq!(hinted.resolve(None, 1, 25).unwrap().pts_90khz, 93_600);
        assert_eq!(
            hinted.resolve(Some(97_201), 1, 25).unwrap().pts_90khz,
            97_201
        );
        let mut explicit = VideoTimeline::with_initial_pts(90_000).unwrap();
        assert_eq!(
            explicit.resolve(Some(45_000), 1, 25).unwrap().pts_90khz,
            45_000
        );
        let mut wrapping = VideoTimeline::with_initial_pts((1 << 33) - 3_003).unwrap();
        assert_eq!(
            wrapping.resolve(None, 1_001, 30_000).unwrap().pts_90khz,
            (1 << 33) - 3_003
        );
        assert_eq!(
            wrapping.resolve(Some(0), 1_001, 30_000).unwrap().pts_90khz,
            1 << 33
        );
        assert_eq!(
            VideoTimeline::with_initial_pts(1 << 33),
            Err(PresentationError::InvalidVideoPts)
        );
    }

    #[test]
    fn video_timeline_rejects_missing_anchor_and_regression() {
        let mut timeline = VideoTimeline::new();
        assert_eq!(
            timeline.resolve(None, 1, 25),
            Err(PresentationError::MissingVideoAnchor)
        );
        timeline.resolve(Some(9_000), 1, 25).unwrap();
        assert_eq!(
            timeline.resolve(Some(8_999), 1, 25),
            Err(PresentationError::InvalidVideoPts)
        );
        assert_eq!(
            timeline.resolve(Some(1 << 33), 1, 25),
            Err(PresentationError::InvalidVideoPts)
        );

        let mut after_wrap = VideoTimeline::new();
        after_wrap.resolve(Some(1_000), 1, 25).unwrap();
        assert_eq!(
            after_wrap.resolve(Some((1 << 33) - 1_000), 1, 25),
            Err(PresentationError::InvalidVideoPts)
        );
    }
}
