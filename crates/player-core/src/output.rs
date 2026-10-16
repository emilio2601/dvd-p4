//! Device contracts. Platforms own storage, waits, and device access.

use crate::presentation::{AudioConfig, AudioData, Clock, VideoConfig, VideoFrame};

/// Audio device boundary shared by local and companion output.
pub trait AudioSink {
    /// Sink-specific failure.
    type Error: core::error::Error + Send + Sync + 'static;

    /// Discards the previous epoch and configures a fresh sample sequence.
    /// The user pause state is retained across this discontinuity.
    /// # Errors
    /// Returns an error if the format or device cannot be configured.
    fn start_epoch(&self, config: AudioConfig) -> Result<(), Self::Error>;

    /// Holds queued media and the media sample clock, or resumes both.
    /// # Errors
    /// Returns an error if the device cannot change its pause state.
    fn set_paused(&self, paused: bool) -> Result<(), Self::Error>;

    /// Sample frames that can be accepted without blocking. This observation
    /// does not reserve capacity. `enqueue` remains the final capacity check.
    fn available_frames(&self) -> u32;

    /// Starts the last buffered samples even below the normal prefill level.
    /// Completion is observed when `clock().queued_frames` reaches zero.
    /// A paused sink keeps its pause state. Platforms own the wait.
    /// # Errors
    /// Returns an error if the device cannot start the pending samples.
    fn play_pending(&self) -> Result<(), Self::Error>;

    /// Adds a complete, already validated canonical PCM packet to the bounded
    /// callback queue. Sample positions skipped since the previous packet are
    /// queued as silence so the packet keeps its device position.
    ///
    /// # Errors
    ///
    /// Returns an error if the packet cannot be accepted atomically.
    fn enqueue(&self, packet: AudioData<'_>) -> Result<(), Self::Error>;

    /// Returns the audio-master rendered-sample observation.
    fn clock(&self) -> Clock;

    /// Takes sample-frame capacity released by the audio callback since the
    /// prior call.
    fn take_released_frames(&self) -> u32;

    /// Discards queued and pending clock state for a disconnected session.
    fn reset(&self);
}

/// Video device boundary shared by local and companion output.
pub trait VideoSink {
    /// Sink-specific failure.
    type Error: core::error::Error + Send + Sync + 'static;

    /// Replaces the format and invalidates frames from the previous epoch.
    /// # Errors
    /// Returns an error if the format or device cannot be configured.
    fn reconfigure(&mut self, config: VideoConfig) -> Result<(), Self::Error>;

    /// Sets a full-frame RGBA DVD overlay at native video coordinates.
    /// The caller owns composition; the device owns conversion and upload.
    /// # Errors
    /// Returns an error if the overlay shape or device operation is invalid.
    fn set_dvd_overlay(&mut self, pixels: &[u8]) -> Result<(), Self::Error>;

    /// Uploads and presents one complete decoded frame.
    ///
    /// # Errors
    ///
    /// Returns an error if metadata or pixels violate the active format, or if
    /// the platform cannot present the frame.
    fn present(&mut self, frame: VideoFrame, pixels: &[u8]) -> Result<(), Self::Error>;
}

/// Whether the next frame needs clock scheduling or can show a paused preview.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoPermit {
    Hold,
    Timed,
    Preview,
}

/// One paused preview per configured epoch. Platforms retain frame queues and
/// perform clock waits. Only a successful presentation consumes the preview.
#[derive(Clone, Copy, Debug)]
pub struct VideoGate {
    epoch: u32,
    shown: bool,
}
impl VideoGate {
    #[must_use]
    pub const fn new(epoch: u32) -> Self {
        Self {
            epoch,
            shown: false,
        }
    }

    /// # Errors
    /// Rejects a frame from another epoch without changing preview state.
    pub fn permit(
        &self,
        epoch: u32,
        paused: bool,
    ) -> Result<VideoPermit, crate::PresentationError> {
        self.check_epoch(epoch)?;
        Ok(if !paused {
            VideoPermit::Timed
        } else if self.shown {
            VideoPermit::Hold
        } else {
            VideoPermit::Preview
        })
    }

    /// Records a successful device presentation, including normal playback.
    /// # Errors
    /// Rejects a frame from another epoch without consuming the preview.
    pub fn presented(&mut self, epoch: u32) -> Result<(), crate::PresentationError> {
        self.check_epoch(epoch)?;
        self.shown = true;
        Ok(())
    }
    fn check_epoch(self, epoch: u32) -> Result<(), crate::PresentationError> {
        if epoch != self.epoch {
            return Err(crate::PresentationError::StaleEpoch {
                expected: self.epoch,
                actual: epoch,
            });
        }
        Ok(())
    }
}

/// Clock controls required by a queued video presenter.
/// The platform supplies these controls with or without an audio device.
pub trait VideoTiming: Send + Sync {
    /// Live media position when the platform has an audio-master mapping.
    /// None retains fixed deadlines for silent or unanchored presentation.
    fn presentation_clock(&self) -> Option<crate::PresentationClock> {
        None
    }

    fn is_paused(&self) -> bool;
    /// Holds all pictures during automatic startup buffering. An explicit
    /// user pause can still permit the usual single-picture preview.
    fn is_buffering(&self) -> bool {
        false
    }
    fn pause_offset_ns(&self) -> u64;
    /// Current time in the same monotonic domain as presentation deadlines.
    fn monotonic_now_ns(&self) -> u64;
    fn remaining_until(&self, monotonic_ns: u64) -> core::time::Duration;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_preview_is_consumed_only_by_successful_current_epoch_display() {
        let mut gate = VideoGate::new(2);
        assert_eq!(gate.permit(2, true), Ok(VideoPermit::Preview));
        assert!(gate.presented(1).is_err());
        assert!(gate.permit(1, true).is_err());
        // A dropped frame or failed device operation does not consume it.
        assert_eq!(gate.permit(2, true), Ok(VideoPermit::Preview));
        gate.presented(2).unwrap();
        assert_eq!(gate.permit(2, true), Ok(VideoPermit::Hold));
        assert_eq!(gate.permit(2, false), Ok(VideoPermit::Timed));
        assert_eq!(VideoGate::new(3).permit(3, true), Ok(VideoPermit::Preview));
    }

    #[test]
    fn pausing_existing_playback_does_not_advance_an_extra_frame() {
        let mut gate = VideoGate::new(7);
        assert_eq!(gate.permit(7, false), Ok(VideoPermit::Timed));
        gate.presented(7).unwrap();
        assert_eq!(gate.permit(7, true), Ok(VideoPermit::Hold));
    }
}
