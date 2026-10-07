//! Bounded playback selection state, independent of input devices and wire framing.

use crate::presentation::{
    AudioConfig, AudioData, AudioSelectionResult, CaptionChannel, ChapterSelection, Clock,
    PauseState, PlayerCommand, SelectionResult, SubtitleSelectionResult,
};
use crate::{AudioTimeline, PresentationClock, PresentationError};

/// Immediate result of a device-independent player command.
/// Restarted selections are reported only after the new output epoch is ready.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandOutcome {
    RestartQueued,
    ChapterRejected(SelectionResult),
    AudioRejected(AudioSelectionResult),
    SubtitleRejected(SubtitleSelectionResult),
    Paused(PauseState),
    Captions(CaptionChannel),
    Subtitles(bool),
}

/// Request type whose restart acknowledgement is waiting for output setup.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RestartKind {
    #[default]
    Chapter,
    Audio,
    Seek,
    Subtitle,
}

/// Selection and playback position after one title restart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RestartTarget {
    pub selection: ChapterSelection,
    pub audio_track: u16,
    pub resume_tick: Option<u64>,
    pub kind: RestartKind,
}

/// Plans a chapter restart after platform route validation.
#[must_use]
pub fn plan_chapter_restart(
    current: ChapterSelection,
    audio_track: u16,
    requested: ChapterSelection,
    valid: impl FnOnce(ChapterSelection) -> bool,
) -> Option<RestartTarget> {
    (requested.title == current.title && requested.chapter != 0 && valid(requested)).then_some(
        RestartTarget {
            selection: requested,
            audio_track,
            resume_tick: None,
            kind: RestartKind::Chapter,
        },
    )
}

/// Plans an audio restart at the last observed presentation position.
#[must_use]
pub fn plan_audio_restart(
    selection: ChapterSelection,
    requested: u16,
    available: u8,
    played_tick: Option<u64>,
) -> Option<RestartTarget> {
    ((1..=8).contains(&requested) && available & (1 << (requested - 1)) != 0).then_some(
        RestartTarget {
            selection,
            audio_track: requested,
            resume_tick: played_tick,
            kind: RestartKind::Audio,
        },
    )
}

/// Plans a time restart on the current title and audio track.
#[must_use]
pub const fn plan_time_restart(
    selection: ChapterSelection,
    audio_track: u16,
    tick: u64,
) -> RestartTarget {
    RestartTarget {
        selection,
        audio_track,
        resume_tick: Some(tick),
        kind: RestartKind::Seek,
    }
}

/// Maximum number of validated chapters retained for one title.
pub const MAX_CHAPTERS: usize = 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlError {
    InvalidRoute,
    NotReady,
    Busy,
    EpochOverflow,
    InvalidEpoch,
}

/// A device-independent request token and desired chapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChapterRequest {
    pub token: u32,
    pub selection: ChapterSelection,
}

/// Presentation preferences survive chapter and audio restarts.
struct PresentationPreferences {
    captions: CaptionChannel,
    subtitles: bool,
}

/// P4-owned chapter state. The platform supplies a validated route map and
/// performs decoder cancellation. A request becomes visible to the caller
/// only after both output sinks accept its new epoch.
pub struct PlaybackControl {
    selection: ChapterSelection,
    valid_chapters: [bool; MAX_CHAPTERS],
    chapters: u16,
    navigation_audio: Option<bool>,
    epoch: u32,
    ready: bool,
    paused: bool,
    preferences: PresentationPreferences,
    pending: Option<(ChapterRequest, RestartTarget)>,
    acknowledgement: u32,
    audio: u16,
    available_audio: u8,
    pending_audio: Option<(u32, RestartTarget)>,
    pending_time: Option<(u32, RestartTarget)>,
    subtitle: u16,
    available_subtitles: u32,
    pending_subtitle: Option<(u32, u16, Option<u64>)>,
    resume_tick: Option<u64>,
    audio_timeline: Option<AudioTimeline>,
    played_tick: Option<u64>,
    video_clock: Option<PresentationClock>,
    restart_kind: RestartKind,
}

impl PlaybackControl {
    #[must_use]
    pub const fn new(selection: ChapterSelection) -> Self {
        Self {
            selection,
            valid_chapters: [false; MAX_CHAPTERS],
            chapters: 0,
            navigation_audio: None,
            epoch: 0,
            ready: false,
            paused: false,
            preferences: PresentationPreferences {
                captions: CaptionChannel::OFF,
                subtitles: true,
            },
            pending: None,
            acknowledgement: 0,
            audio: 1,
            available_audio: 1,
            pending_audio: None,
            pending_time: None,
            subtitle: 0,
            available_subtitles: 0,
            pending_subtitle: None,
            resume_tick: None,
            audio_timeline: None,
            played_tick: None,
            video_clock: None,
            restart_kind: RestartKind::Chapter,
        }
    }

    /// Applies a command from any input adapter. The token identifies a
    /// restart acknowledgement; transport framing and replay checks are external.
    /// # Errors
    /// Rejects commands before output configuration or while a restart is pending.
    pub fn request(
        &mut self,
        token: u32,
        command: PlayerCommand,
    ) -> Result<CommandOutcome, ControlError> {
        if self.restart_pending() {
            return Err(ControlError::Busy);
        }
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        match command {
            PlayerCommand::Chapter(selection) => {
                if self.request_chapter(ChapterRequest { token, selection })? {
                    Ok(CommandOutcome::RestartQueued)
                } else {
                    Ok(CommandOutcome::ChapterRejected(self.result(false)?))
                }
            }
            PlayerCommand::Audio(selection) => {
                if self.request_audio(token, selection.track)? {
                    Ok(CommandOutcome::RestartQueued)
                } else {
                    Ok(CommandOutcome::AudioRejected(self.audio_result(false)?))
                }
            }
            PlayerCommand::Subtitle(selection) => {
                if self.request_subtitle(token, selection.track)? {
                    Ok(CommandOutcome::RestartQueued)
                } else {
                    Ok(CommandOutcome::SubtitleRejected(
                        self.subtitle_result(false)?,
                    ))
                }
            }
            PlayerCommand::Seek(tick) => {
                self.request_time(token, tick)?;
                Ok(CommandOutcome::RestartQueued)
            }
            PlayerCommand::Pause(paused) => {
                self.set_paused(paused)?;
                Ok(CommandOutcome::Paused(PauseState {
                    epoch: self.epoch,
                    paused,
                }))
            }
            PlayerCommand::Captions(channel) => {
                self.preferences.captions = channel;
                Ok(CommandOutcome::Captions(channel))
            }
            PlayerCommand::Subtitles(enabled) => {
                self.preferences.subtitles = enabled;
                Ok(CommandOutcome::Subtitles(enabled))
            }
        }
    }

    #[must_use]
    pub const fn caption_channel(&self) -> CaptionChannel {
        self.preferences.captions
    }

    #[must_use]
    pub const fn subtitles_enabled(&self) -> bool {
        self.preferences.subtitles
    }

    /// Creates control state for an initial logical audio track.
    /// # Errors
    /// Rejects audio track numbers outside the DVD range of 1 through 8.
    pub fn with_audio(selection: ChapterSelection, track: u16) -> Result<Self, ControlError> {
        if !(1..=8).contains(&track) {
            return Err(ControlError::InvalidRoute);
        }
        let mut control = Self::new(selection);
        control.audio = track;
        control.available_audio = 1 << (track - 1);
        Ok(control)
    }

    #[must_use]
    pub const fn selection(&self) -> ChapterSelection {
        self.selection
    }

    #[must_use]
    pub const fn paused(&self) -> bool {
        self.paused
    }

    /// Holds or resumes presentation without changing the epoch or selection.
    /// # Errors
    /// Rejects a request before configuration or during a chapter restart.
    pub fn set_paused(&mut self, paused: bool) -> Result<(), ControlError> {
        if self.restart_pending() {
            return Err(ControlError::Busy);
        }
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        self.paused = paused;
        Ok(())
    }

    #[must_use]
    pub const fn audio_track(&self) -> u16 {
        self.audio
    }

    /// # Errors
    /// Zero means this route has no audio. Other maps must contain the selected track.
    /// Rejects a nonempty map that does not include the selected logical track.
    pub fn install_audio(&mut self, available: u8) -> Result<(), ControlError> {
        if available != 0 && available & (1 << (self.audio - 1)) == 0 {
            return Err(ControlError::InvalidRoute);
        }
        self.available_audio = available;
        Ok(())
    }

    /// # Errors
    /// Rejects requests before configuration or while another restart is pending.
    pub fn request_audio(&mut self, token: u32, track: u16) -> Result<bool, ControlError> {
        if self.restart_pending() {
            return Err(ControlError::Busy);
        }
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        let Some(target) = plan_audio_restart(
            self.selection,
            track,
            self.available_audio,
            self.played_tick,
        ) else {
            return Ok(false);
        };
        self.pending_audio = Some((token, target));
        Ok(true)
    }

    /// Installs mapped subtitle tracks for a route. Keep the selected track
    /// when available; otherwise select its first supported track, or zero.
    pub fn install_subtitles(&mut self, available: u32) {
        self.available_subtitles = available;
        if self.subtitle == 0 || available & (1 << (self.subtitle - 1)) == 0 {
            self.subtitle = (1..=32)
                .find(|&track| available & (1 << (track - 1)) != 0)
                .unwrap_or(0);
        }
    }

    #[must_use]
    pub const fn subtitle_track(&self) -> u16 {
        self.subtitle
    }

    /// # Errors
    /// Rejects requests before configuration or while another restart is pending.
    pub fn request_subtitle(&mut self, token: u32, track: u16) -> Result<bool, ControlError> {
        if self.restart_pending() {
            return Err(ControlError::Busy);
        }
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        if !(1..=32).contains(&track) || self.available_subtitles & (1 << (track - 1)) == 0 {
            return Ok(false);
        }
        self.pending_subtitle = Some((token, track, self.played_tick));
        Ok(true)
    }

    /// # Errors
    /// Rejects a result before output configuration.
    pub fn subtitle_result(&self, applied: bool) -> Result<SubtitleSelectionResult, ControlError> {
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        Ok(SubtitleSelectionResult {
            epoch: self.epoch,
            track: self.subtitle,
            available: self.available_subtitles,
            applied,
        })
    }

    /// Whether this route has any supported audio tracks.
    #[must_use]
    pub const fn has_audio(&self) -> bool {
        match self.navigation_audio {
            Some(present) => present,
            None => self.available_audio != 0,
        }
    }

    /// Starts position tracking for output with no audio device.
    pub fn configure_silent_clock(&mut self) {
        self.audio_timeline = None;
        self.video_clock = None;
        self.played_tick = self.resume_tick;
    }

    /// Starts audio-master position tracking for a freshly configured sink.
    pub fn configure_output_clock(&mut self, config: AudioConfig) {
        self.audio_timeline = Some(AudioTimeline::new(config));
        self.video_clock = None;
        self.played_tick = self.resume_tick;
    }

    /// Records PCM accepted by the sink. Queued PCM does not advance playback.
    /// # Errors
    /// Rejects missing configuration, epoch mismatch, or inconsistent PCM timing.
    pub fn record_output_audio(&mut self, packet: &AudioData<'_>) -> Result<(), PresentationError> {
        self.audio_timeline
            .as_mut()
            .ok_or(PresentationError::MissingAudioAnchor)?
            .accept_audio(packet)?;
        Ok(())
    }

    /// Closes output audio after the final PCM packet has been sent.
    /// # Errors
    /// Rejects missing configuration, a stale epoch, or a mismatched final sample.
    pub fn finish_output_audio(
        &mut self,
        end: crate::presentation::AudioEnd,
    ) -> Result<(), PresentationError> {
        self.audio_timeline
            .as_mut()
            .ok_or(PresentationError::MissingAudioAnchor)?
            .finish_audio_at(end)
    }

    /// Updates the playhead from consumed samples. Before the first audio
    /// anchor, clock reports do not define a new presentation position.
    /// # Errors
    /// Rejects stale epochs, sample-rate mismatch, clock regression, or overflow.
    pub fn observe_output_clock(&mut self, clock: Clock) -> Result<(), PresentationError> {
        let timeline = self
            .audio_timeline
            .as_mut()
            .ok_or(PresentationError::MissingAudioAnchor)?;
        let position = match timeline.observe_clock(clock) {
            Ok(position) => position,
            Err(PresentationError::MissingAudioAnchor) => return Ok(()),
            Err(error) => return Err(error),
        };
        if timeline.is_finished_and_drained() && self.video_clock.is_some() {
            return Ok(());
        }
        let tick = position
            .pts_90khz
            .checked_mul(8)
            .ok_or(PresentationError::TimelineOverflow)?;
        // A provisional video clock can run during an empty PCM interval.
        // Returning audio must catch up before it can move this playhead.
        self.played_tick = Some(if self.video_clock.is_some() {
            tick.max(self.played_tick.unwrap_or(tick))
        } else {
            tick
        });
        Ok(())
    }

    /// Updates silent or empty-PCM position from the output's pause-aware clock.
    /// Queued audio takes precedence. An empty interval does not declare EOF.
    /// # Errors
    /// Rejects stale epochs, regressing observations, and position overflow.
    pub fn observe_video_clock(
        &mut self,
        clock: PresentationClock,
    ) -> Result<(), PresentationError> {
        if clock.epoch != self.epoch {
            return Err(PresentationError::StaleEpoch {
                expected: self.epoch,
                actual: clock.epoch,
            });
        }
        if self.audio_timeline.as_ref().is_some_and(|timeline| {
            timeline.has_anchor()
                && timeline
                    .last_clock
                    .is_none_or(|clock| clock.queued_frames != 0)
        }) {
            return Ok(());
        }
        if self.video_clock.is_some_and(|previous| {
            clock.monotonic_ns < previous.monotonic_ns || clock.pts_90khz < previous.pts_90khz
        }) {
            return Err(PresentationError::ClockRegressed);
        }
        let tick = clock
            .pts_90khz
            .checked_mul(8)
            .ok_or(PresentationError::TimelineOverflow)?;
        self.video_clock = Some(clock);
        self.played_tick = Some(tick.max(self.played_tick.unwrap_or(tick)));
        Ok(())
    }

    /// Queues a full-pre-roll restart on the active route. The platform must
    /// resolve the 720 kHz target against route metadata before output setup.
    /// # Errors
    /// Rejects a request before output is ready or during another restart.
    pub fn request_time(&mut self, token: u32, tick: u64) -> Result<(), ControlError> {
        if self.restart_pending() {
            return Err(ControlError::Busy);
        }
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        if self.navigation_audio.is_some() {
            return Err(ControlError::InvalidRoute);
        }
        self.pending_time = Some((token, plan_time_restart(self.selection, self.audio, tick)));
        Ok(())
    }

    #[must_use]
    pub const fn resume_tick(&self) -> Option<u64> {
        self.resume_tick
    }

    /// Replaces a requested target with a route-validated target before output
    /// configuration. This is not a new command or an acknowledgement.
    /// # Errors
    /// Rejects calls outside a time restart or after output becomes ready.
    pub fn resolve_time(&mut self, tick: u64) -> Result<(), ControlError> {
        if self.ready || self.restart_pending() || self.resume_tick.is_none() {
            return Err(ControlError::InvalidEpoch);
        }
        self.resume_tick = Some(tick);
        Ok(())
    }

    pub fn take_restart_kind(&mut self) -> RestartKind {
        core::mem::take(&mut self.restart_kind)
    }

    /// # Errors
    /// Rejects a result before output configuration.
    pub fn audio_result(&self, applied: bool) -> Result<AudioSelectionResult, ControlError> {
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        Ok(AudioSelectionResult {
            epoch: self.epoch,
            track: if self.available_audio == 0 {
                0
            } else {
                self.audio
            },
            available: self.available_audio,
            applied,
        })
    }

    /// Installs one navigator-owned route without title selection maps.
    /// The navigator selects streams and handles route completion. Title seek
    /// and track requests remain disabled for this route.
    /// # Errors
    /// Rejects installation while an input restart is pending.
    pub fn install_navigation_route(&mut self, has_audio: bool) -> Result<(), ControlError> {
        if self.restart_pending() {
            return Err(ControlError::Busy);
        }
        self.navigation_audio = Some(has_audio);
        self.chapters = 0;
        self.valid_chapters.fill(false);
        self.available_audio = 0;
        self.available_subtitles = 0;
        self.resume_tick = None;
        self.ready = false;
        Ok(())
    }

    /// Installs the route validation results for the selected title.
    /// # Errors
    /// Rejects empty, oversized, or invalid selected routes without mutation.
    pub fn install_route(&mut self, valid: &[bool]) -> Result<(), ControlError> {
        if self.selection.title == 0
            || self.selection.chapter == 0
            || valid.is_empty()
            || valid.len() > MAX_CHAPTERS
            || valid.get(usize::from(self.selection.chapter - 1)) != Some(&true)
        {
            return Err(ControlError::InvalidRoute);
        }
        self.navigation_audio = None;
        self.valid_chapters.fill(false);
        self.valid_chapters[..valid.len()].copy_from_slice(valid);
        self.chapters = u16::try_from(valid.len()).map_err(|_| ControlError::InvalidRoute)?;
        Ok(())
    }

    /// Queues a supported request. `false` rejects the request and leaves the
    /// current route, output epoch, and pending state unchanged.
    /// # Errors
    /// Rejects requests before output configuration or while a restart is pending.
    pub fn request_chapter(&mut self, request: ChapterRequest) -> Result<bool, ControlError> {
        if self.restart_pending() {
            return Err(ControlError::Busy);
        }
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        let target =
            plan_chapter_restart(self.selection, self.audio, request.selection, |selection| {
                selection.chapter <= self.chapters
                    && self.valid_chapters[usize::from(selection.chapter - 1)]
            });
        if let Some(target) = target {
            self.pending = Some((request, target));
            Ok(true)
        } else {
            Ok(false)
        }
    }

    #[must_use]
    pub const fn restart_pending(&self) -> bool {
        self.pending.is_some()
            || self.pending_audio.is_some()
            || self.pending_time.is_some()
            || self.pending_subtitle.is_some()
    }
    /// Latest host-rendered position on the 720 kHz playback clock.
    #[must_use]
    pub const fn played_tick(&self) -> Option<u64> {
        self.played_tick
    }

    /// Takes a request after the platform has stopped and joined the old
    /// decoder. This does not acknowledge the request or advance the epoch.
    pub fn take_restart(&mut self) -> Option<ChapterRequest> {
        let (request, target) = if let Some((token, track, tick)) = self.pending_subtitle.take() {
            self.subtitle = track;
            (
                ChapterRequest {
                    token,
                    selection: self.selection,
                },
                RestartTarget {
                    selection: self.selection,
                    audio_track: self.audio,
                    resume_tick: tick,
                    kind: RestartKind::Subtitle,
                },
            )
        } else if let Some((token, target)) = self.pending_time.take() {
            (
                ChapterRequest {
                    token,
                    selection: target.selection,
                },
                target,
            )
        } else if let Some((token, target)) = self.pending_audio.take() {
            (
                ChapterRequest {
                    token,
                    selection: target.selection,
                },
                target,
            )
        } else {
            self.pending.take()?
        };
        self.selection = target.selection;
        self.audio = target.audio_track;
        self.resume_tick = target.resume_tick;
        self.restart_kind = target.kind;
        self.acknowledgement = request.token;
        self.ready = false;
        Some(request)
    }

    /// # Errors
    /// Returns an error when the epoch counter is exhausted.
    pub fn next_epoch(&self) -> Result<u32, ControlError> {
        self.epoch.checked_add(1).ok_or(ControlError::EpochOverflow)
    }

    /// Marks the epoch ready only after audio and video configuration succeed.
    /// # Errors
    /// Rejects missing routes, pending cancellation, and non-sequential epochs.
    pub fn commit_epoch(&mut self, epoch: u32) -> Result<(), ControlError> {
        if (self.chapters == 0 && self.navigation_audio.is_none())
            || self.restart_pending()
            || epoch != self.next_epoch()?
        {
            return Err(ControlError::InvalidEpoch);
        }
        self.epoch = epoch;
        self.ready = true;
        Ok(())
    }

    /// Takes the token to acknowledge after output configuration. Zero is an
    /// unsolicited initial or media-recovery state report.
    pub fn take_acknowledgement(&mut self) -> u32 {
        core::mem::take(&mut self.acknowledgement)
    }

    /// # Errors
    /// Returns an error while the selected route has no configured output.
    pub fn result(&self, applied: bool) -> Result<SelectionResult, ControlError> {
        if !self.ready {
            return Err(ControlError::NotReady);
        }
        Ok(SelectionResult {
            epoch: self.epoch,
            selection: self.selection,
            chapters: self.chapters,
            applied,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_restarts_keep_the_shared_target() {
        let selection = ChapterSelection::BEGINNING;
        let mut control = PlaybackControl::new(selection);
        control.install_route(&[true, true]).unwrap();
        control.install_audio(0b0000_0101).unwrap();
        control.commit_epoch(1).unwrap();

        let chapter = ChapterSelection {
            title: 1,
            chapter: 2,
        };
        let expected = plan_chapter_restart(selection, 1, chapter, |_| true).unwrap();
        control
            .request_chapter(ChapterRequest {
                token: 1,
                selection: chapter,
            })
            .unwrap();
        control.take_restart().unwrap();
        assert_eq!(control.selection(), expected.selection);
        assert_eq!(control.audio_track(), expected.audio_track);
        assert_eq!(control.resume_tick(), expected.resume_tick);
        assert_eq!(control.take_restart_kind(), expected.kind);
        control.commit_epoch(2).unwrap();

        control.played_tick = Some(9_000_000);
        let expected = plan_audio_restart(chapter, 3, 0b0000_0101, control.played_tick).unwrap();
        control.request_audio(2, 3).unwrap();
        control.take_restart().unwrap();
        assert_eq!(control.selection(), expected.selection);
        assert_eq!(control.audio_track(), expected.audio_track);
        assert_eq!(control.resume_tick(), expected.resume_tick);
        assert_eq!(control.take_restart_kind(), expected.kind);
        control.commit_epoch(3).unwrap();

        let expected = plan_time_restart(chapter, 3, 12_345_678);
        control.request_time(3, 12_345_678).unwrap();
        control.take_restart().unwrap();
        assert_eq!(control.selection(), expected.selection);
        assert_eq!(control.audio_track(), expected.audio_track);
        assert_eq!(control.resume_tick(), expected.resume_tick);
        assert_eq!(control.take_restart_kind(), expected.kind);
    }

    #[test]
    fn navigation_routes_configure_without_title_maps() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true, true]).unwrap();
        control.install_subtitles(1);
        control.commit_epoch(1).unwrap();
        control.install_navigation_route(true).unwrap();
        assert_eq!(control.set_paused(true), Err(ControlError::NotReady));
        control.commit_epoch(2).unwrap();
        assert!(control.has_audio());
        assert_eq!(control.result(true).unwrap().chapters, 0);
        assert!(
            !control
                .request_chapter(ChapterRequest {
                    token: 1,
                    selection: ChapterSelection::BEGINNING
                })
                .unwrap()
        );
        assert!(!control.request_audio(2, 1).unwrap());
        assert!(!control.request_subtitle(3, 1).unwrap());
        assert_eq!(control.request_time(4, 0), Err(ControlError::InvalidRoute));
        control.set_paused(true).unwrap();
        control.install_navigation_route(false).unwrap();
        control.commit_epoch(3).unwrap();
        assert!(!control.has_audio());
        assert!(control.paused());
        control.install_route(&[true]).unwrap();
        control.install_audio(1).unwrap();
        control.commit_epoch(4).unwrap();
        assert!(control.has_audio());
        control.request_time(5, 0).unwrap();
        assert_eq!(
            control.install_navigation_route(false),
            Err(ControlError::Busy)
        );
        assert!(control.has_audio());
        assert!(control.restart_pending());
    }

    #[test]
    fn device_commands_preserve_preferences_across_restart() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        assert_eq!(
            control.request(1, PlayerCommand::Pause(true)),
            Err(ControlError::NotReady)
        );
        control.install_route(&[true, true]).unwrap();
        control.commit_epoch(1).unwrap();
        let channel = CaptionChannel::from_number(3).unwrap();
        assert_eq!(
            control.request(2, PlayerCommand::Captions(channel)),
            Ok(CommandOutcome::Captions(channel))
        );
        assert_eq!(
            control.request(3, PlayerCommand::Subtitles(false)),
            Ok(CommandOutcome::Subtitles(false))
        );
        assert_eq!(
            control.request(4, PlayerCommand::Pause(true)),
            Ok(CommandOutcome::Paused(PauseState {
                epoch: 1,
                paused: true
            }))
        );
        let selection = ChapterSelection {
            title: 1,
            chapter: 2,
        };
        assert_eq!(
            control.request(5, PlayerCommand::Chapter(selection)),
            Ok(CommandOutcome::RestartQueued)
        );
        assert_eq!(
            control.request(6, PlayerCommand::Captions(CaptionChannel::OFF)),
            Err(ControlError::Busy)
        );
        assert_eq!(
            control.request(7, PlayerCommand::Subtitles(true)),
            Err(ControlError::Busy)
        );
        assert_eq!(
            control.take_restart(),
            Some(ChapterRequest {
                token: 5,
                selection
            })
        );
        control.commit_epoch(2).unwrap();
        assert_eq!(control.take_acknowledgement(), 5);
        assert_eq!(control.caption_channel(), channel);
        assert!(!control.subtitles_enabled());
        assert!(control.paused());
        assert_eq!(
            control.request(8, PlayerCommand::Pause(false)),
            Ok(CommandOutcome::Paused(PauseState {
                epoch: 2,
                paused: false
            }))
        );
    }

    #[test]
    fn device_command_rejections_report_current_selection_without_restart() {
        use crate::presentation::AudioSelection;
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true, false]).unwrap();
        control.commit_epoch(1).unwrap();
        let before = control.result(true).unwrap();
        assert_eq!(
            control.request(
                1,
                PlayerCommand::Chapter(ChapterSelection {
                    title: 1,
                    chapter: 2
                })
            ),
            Ok(CommandOutcome::ChapterRejected(SelectionResult {
                applied: false,
                ..before
            }))
        );
        assert_eq!(
            control.request(2, PlayerCommand::Audio(AudioSelection { track: 2 })),
            Ok(CommandOutcome::AudioRejected(AudioSelectionResult {
                epoch: 1,
                track: 1,
                available: 1,
                applied: false
            }))
        );
        assert!(!control.restart_pending());
        assert_eq!(control.result(true).unwrap(), before);
        assert_eq!(
            control.request(3, PlayerCommand::Audio(AudioSelection { track: 1 })),
            Ok(CommandOutcome::RestartQueued)
        );
        assert_eq!(
            control.request(4, PlayerCommand::Pause(true)),
            Err(ControlError::Busy)
        );
        assert!(!control.paused());
    }

    #[test]
    fn time_restart_retains_route_pause_and_target_until_chapter_change() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        assert_eq!(
            control.request_time(1, 720_001),
            Err(ControlError::NotReady)
        );
        control.install_route(&[true, true]).unwrap();
        control.commit_epoch(1).unwrap();
        control.set_paused(true).unwrap();
        control.request_time(2, 720_001).unwrap();
        assert!(control.restart_pending());
        assert_eq!(control.resume_tick(), None);
        assert_eq!(control.request_time(3, 0), Err(ControlError::Busy));
        let restart = control.take_restart().unwrap();
        assert_eq!(restart.selection, ChapterSelection::BEGINNING);
        assert_eq!(control.resume_tick(), Some(720_001));
        control.resolve_time(720_000).unwrap();
        assert_eq!(control.resume_tick(), Some(720_000));
        assert_eq!(control.result(true), Err(ControlError::NotReady));
        control.commit_epoch(2).unwrap();
        assert_eq!(control.take_acknowledgement(), 2);
        assert_eq!(control.resolve_time(0), Err(ControlError::InvalidEpoch));
        assert!(control.paused());
        control.request_chapter(request(2)).unwrap();
        control.take_restart().unwrap();
        assert_eq!(control.resume_tick(), None);
    }

    #[test]
    fn silent_route_reports_no_audio_and_retains_track_preference() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        control.install_audio(0).unwrap();
        control.commit_epoch(1).unwrap();
        let status = control.audio_result(true).unwrap();
        assert_eq!((status.track, status.available), (0, 0));
        assert!(!control.request_audio(1, 1).unwrap());
        assert!(!control.restart_pending());
        control.install_audio(1).unwrap();
        assert_eq!(control.audio_result(true).unwrap().track, 1);
    }

    #[test]
    fn drained_audio_allows_video_position_without_later_audio_rewinding_it() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        control.install_audio(5).unwrap();
        control.configure_output_clock(AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: crate::presentation::SampleFormat::Signed16LittleEndian,
        });
        control.commit_epoch(1).unwrap();
        control
            .record_output_audio(&AudioData {
                epoch: 1,
                pts_90khz: 90_000,
                first_sample: 0,
                frames: 48_000,
                samples_le: &[],
            })
            .unwrap();
        control
            .finish_output_audio(crate::presentation::AudioEnd {
                epoch: 1,
                end_sample: 48_000,
            })
            .unwrap();
        let video = PresentationClock {
            epoch: 1,
            pts_90khz: 225_000,
            monotonic_ns: 3_000_000_000,
        };
        control.observe_video_clock(video).unwrap();
        assert_eq!(control.played_tick, None);
        let clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 48_000,
            monotonic_ns: 2_000_000_000,
            queued_frames: 0,
            underruns: 0,
        };
        control.observe_output_clock(clock).unwrap();
        control.observe_video_clock(video).unwrap();
        control
            .observe_output_clock(Clock {
                monotonic_ns: 4_000_000_000,
                ..clock
            })
            .unwrap();
        assert_eq!(control.played_tick, Some(1_800_000));
        control.request_audio(1, 3).unwrap();
        control
            .observe_video_clock(PresentationClock {
                pts_90khz: 270_000,
                monotonic_ns: 5_000_000_000,
                ..video
            })
            .unwrap();
        control.take_restart().unwrap();
        assert_eq!(control.resume_tick(), Some(1_800_000));
    }

    #[test]
    fn silent_clock_validates_epoch_regression_overflow_and_audio_handoff() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        let config = AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: crate::presentation::SampleFormat::Signed16LittleEndian,
        };
        control.configure_output_clock(config);
        control.commit_epoch(1).unwrap();
        let clock = PresentationClock {
            epoch: 1,
            pts_90khz: 90_000,
            monotonic_ns: 100,
        };
        control.observe_video_clock(clock).unwrap();
        assert_eq!(control.played_tick, Some(720_000));
        for invalid in [
            PresentationClock { epoch: 2, ..clock },
            PresentationClock {
                monotonic_ns: 99,
                ..clock
            },
            PresentationClock {
                pts_90khz: 89_999,
                ..clock
            },
            PresentationClock {
                pts_90khz: u64::MAX,
                ..clock
            },
        ] {
            assert!(control.observe_video_clock(invalid).is_err());
            assert_eq!(control.played_tick, Some(720_000));
        }
        control
            .record_output_audio(&AudioData {
                epoch: 1,
                pts_90khz: 90_000,
                first_sample: 0,
                frames: 1,
                samples_le: &[0; 4],
            })
            .unwrap();
        control
            .observe_video_clock(PresentationClock {
                pts_90khz: 180_000,
                monotonic_ns: 200,
                ..clock
            })
            .unwrap();
        assert_eq!(control.played_tick, Some(720_000));
    }

    #[test]
    fn audio_switch_uses_consumed_samples_and_freezes_request_position() {
        use crate::presentation::SampleFormat;
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        control.install_audio(5).unwrap();
        let config = AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        };
        control.configure_output_clock(config);
        control.commit_epoch(1).unwrap();
        let mut clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 0,
            monotonic_ns: 1,
            queued_frames: 48_000,
            underruns: 0,
        };
        control.observe_output_clock(clock).unwrap();
        assert_eq!(control.played_tick, None);
        let samples = std::vec![0; 48_000 * 4];
        control
            .record_output_audio(&AudioData {
                epoch: 1,
                pts_90khz: 90_000,
                first_sample: 0,
                frames: 48_000,
                samples_le: &samples,
            })
            .unwrap();
        assert_eq!(control.played_tick, None);
        clock.rendered_frames = 12_000;
        clock.queued_frames = 36_000;
        control.observe_output_clock(clock).unwrap();
        assert_eq!(control.played_tick, Some(900_000));
        control.set_paused(true).unwrap();
        assert!(!control.request_audio(1, 2).unwrap());
        assert!(control.request_audio(2, 3).unwrap());
        // Later clock telemetry cannot move the already requested restart point.
        clock.rendered_frames = 24_000;
        clock.monotonic_ns = 2;
        control.observe_output_clock(clock).unwrap();
        control.take_restart().unwrap();
        assert_eq!(control.audio_track(), 3);
        assert_eq!(control.resume_tick(), Some(900_000));
        assert!(control.paused());
        control.configure_output_clock(AudioConfig { epoch: 2, ..config });
        control.commit_epoch(2).unwrap();
        assert_eq!(control.played_tick, Some(900_000));
        assert!(matches!(
            control.observe_output_clock(clock),
            Err(PresentationError::StaleEpoch { .. })
        ));
        clock.epoch = 2;
        clock.rendered_frames = 0;
        control.observe_output_clock(clock).unwrap();
        assert_eq!(control.played_tick, Some(900_000));
    }

    #[test]
    fn regressing_output_clock_does_not_rewind_audio_switch_target() {
        use crate::presentation::SampleFormat;
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        control.commit_epoch(1).unwrap();
        control.configure_output_clock(AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        });
        control
            .record_output_audio(&AudioData {
                epoch: 1,
                pts_90khz: 90_000,
                first_sample: 0,
                frames: 4,
                samples_le: &[0; 16],
            })
            .unwrap();
        let clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 4,
            monotonic_ns: 10,
            queued_frames: 0,
            underruns: 0,
        };
        control.observe_output_clock(clock).unwrap();
        let before = control.played_tick;
        assert_eq!(
            control.observe_output_clock(Clock {
                rendered_frames: 3,
                ..clock
            }),
            Err(PresentationError::ClockRegressed)
        );
        control.request_audio(1, 1).unwrap();
        control.take_restart().unwrap();
        assert_eq!(control.resume_tick(), before);
    }

    #[test]
    fn subtitle_tracks_preserve_position_and_visibility_and_reject_unmapped_tracks() {
        use crate::presentation::SubtitleSelection;
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        control.install_subtitles(0x8000_0001);
        control.commit_epoch(1).unwrap();
        control.request(1, PlayerCommand::Subtitles(false)).unwrap();
        control.set_paused(true).unwrap();
        control.played_tick = Some(720_001);
        assert_eq!(control.subtitle_track(), 1);
        let rejected = control
            .request(2, PlayerCommand::Subtitle(SubtitleSelection { track: 2 }))
            .unwrap();
        assert_eq!(
            rejected,
            CommandOutcome::SubtitleRejected(SubtitleSelectionResult {
                epoch: 1,
                track: 1,
                available: 0x8000_0001,
                applied: false
            })
        );
        assert!(!control.restart_pending());
        assert_eq!(
            control.request(3, PlayerCommand::Subtitle(SubtitleSelection { track: 32 })),
            Ok(CommandOutcome::RestartQueued)
        );
        assert_eq!(control.request_audio(4, 1), Err(ControlError::Busy));
        assert_eq!(control.take_restart().unwrap().token, 3);
        assert_eq!(control.subtitle_track(), 32);
        assert_eq!(control.resume_tick(), Some(720_001));
        assert!(!control.subtitles_enabled());
        assert!(control.paused());
        control.commit_epoch(2).unwrap();
        assert_eq!(control.take_restart_kind(), RestartKind::Subtitle);
        assert_eq!(control.subtitle_result(true).unwrap().track, 32);
        control.install_subtitles(4);
        assert_eq!(control.subtitle_track(), 3);
        control.install_subtitles(0);
        assert_eq!(control.subtitle_track(), 0);
        assert_eq!(control.subtitle_result(true).unwrap().available, 0);
    }

    fn request(chapter: u16) -> ChapterRequest {
        ChapterRequest {
            token: 42,
            selection: ChapterSelection { title: 1, chapter },
        }
    }

    #[test]
    fn audio_rejection_is_non_destructive_and_switch_requires_new_epoch() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        control.install_audio(5).unwrap();
        control.commit_epoch(1).unwrap();
        control.set_paused(true).unwrap();
        for track in [0, 2, 9, u16::MAX] {
            assert!(!control.request_audio(1, track).unwrap());
        }
        assert_eq!(control.audio_result(false).unwrap().track, 1);
        assert!(!control.restart_pending());
        assert!(control.request_audio(2, 3).unwrap());
        assert_eq!(control.request_chapter(request(1)), Err(ControlError::Busy));
        assert_eq!(control.audio_track(), 1);
        let restart = control.take_restart().unwrap();
        assert_eq!(restart.token, 2);
        assert_eq!(control.audio_track(), 3);
        assert_eq!(control.audio_result(true), Err(ControlError::NotReady));
        control.commit_epoch(2).unwrap();
        assert_eq!(control.take_restart_kind(), RestartKind::Audio);
        assert_eq!(control.take_restart_kind(), RestartKind::Chapter);
        assert_eq!(control.audio_result(true).unwrap().epoch, 2);
        assert!(control.paused());
    }

    #[test]
    fn pause_survives_chapter_restart_without_changing_its_epoch() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        assert_eq!(control.set_paused(true), Err(ControlError::NotReady));
        control.install_route(&[true, true]).unwrap();
        control.commit_epoch(1).unwrap();
        control.set_paused(true).unwrap();
        assert_eq!(control.result(true).unwrap().epoch, 1);
        assert!(control.paused());
        control.request_chapter(request(2)).unwrap();
        assert_eq!(control.set_paused(false), Err(ControlError::Busy));
        control.take_restart();
        control.commit_epoch(2).unwrap();
        assert!(control.paused());
        control.set_paused(false).unwrap();
        assert!(!control.paused());
        assert_eq!(control.result(true).unwrap().epoch, 2);
    }

    #[test]
    fn restart_acknowledgement_requires_a_new_configured_epoch() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        assert_eq!(
            control.request_chapter(request(2)),
            Err(ControlError::NotReady)
        );
        control.install_route(&[true, true]).unwrap();
        control.commit_epoch(1).unwrap();
        assert!(control.request_chapter(request(2)).unwrap());
        assert_eq!(control.request_chapter(request(1)), Err(ControlError::Busy));
        assert_eq!(control.result(true).unwrap().selection.chapter, 1);
        assert_eq!(control.commit_epoch(2), Err(ControlError::InvalidEpoch));
        assert_eq!(control.take_restart(), Some(request(2)));
        assert_eq!(control.result(true), Err(ControlError::NotReady));
        assert_eq!(control.commit_epoch(1), Err(ControlError::InvalidEpoch));
        control.install_route(&[true, true]).unwrap();
        control.commit_epoch(2).unwrap();
        assert_eq!(control.take_acknowledgement(), 42);
        assert_eq!(control.take_acknowledgement(), 0);
        assert_eq!(control.result(true).unwrap().epoch, 2);
        assert_eq!(control.result(true).unwrap().selection.chapter, 2);
    }

    #[test]
    fn rejected_requests_and_routes_preserve_active_state() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true, false, true]).unwrap();
        control.commit_epoch(1).unwrap();
        let previous = control.result(false).unwrap();
        for chapter in [0, 2, 4, u16::MAX] {
            assert!(!control.request_chapter(request(chapter)).unwrap());
            assert_eq!(control.result(false).unwrap(), previous);
            assert!(!control.restart_pending());
        }
        let mut other_title = request(1);
        other_title.selection.title = 2;
        assert!(!control.request_chapter(other_title).unwrap());
        for invalid in [&[][..], &[false][..], &[true; MAX_CHAPTERS + 1][..]] {
            assert_eq!(
                control.install_route(invalid),
                Err(ControlError::InvalidRoute)
            );
            assert_eq!(control.result(false).unwrap(), previous);
        }
        assert!(control.request_chapter(request(3)).unwrap());
    }

    #[test]
    fn recovery_advances_epoch_without_changing_selection() {
        let mut control = PlaybackControl::new(ChapterSelection::BEGINNING);
        control.install_route(&[true]).unwrap();
        control.commit_epoch(1).unwrap();
        control.commit_epoch(2).unwrap();
        assert_eq!(control.take_acknowledgement(), 0);
        assert_eq!(
            control.result(true).unwrap().selection,
            ChapterSelection::BEGINNING
        );
        control.epoch = u32::MAX;
        assert_eq!(control.next_epoch(), Err(ControlError::EpochOverflow));
    }
    #[test]
    fn initial_audio_does_not_require_track_one() {
        let mut control = PlaybackControl::with_audio(ChapterSelection::BEGINNING, 3).unwrap();
        assert_eq!(control.audio_track(), 3);
        control.install_audio(4).unwrap();
        assert_eq!(control.install_audio(1), Err(ControlError::InvalidRoute));
        assert!(PlaybackControl::with_audio(ChapterSelection::BEGINNING, 0).is_err());
        assert!(PlaybackControl::with_audio(ChapterSelection::BEGINNING, 9).is_err());
    }
}
