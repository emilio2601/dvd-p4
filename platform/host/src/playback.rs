//! Validated state machine for the multiplexed version-2 companion session.

use std::{error::Error, fmt};

use dvd_p4_companion_protocol::{
    AudioConfig, AudioData, Capabilities, Clock, Credit, CreditStream, EndStream, ErrorCode,
    FLAG_END, Frame, FrameKind, MmcWireError, ProtocolError, VideoConfig, VideoFrame,
    WireMmcRequest, decode_audio_data, decode_error, decode_mmc_data,
};
use dvd_p4_mmc::DataDirection;
use dvd_p4_player_core::{
    AudioTimeline, CreditError, CreditWindow, PresentationClock, PresentationError,
};

/// Fatal v2 framing or session-state failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaybackProtocolError {
    /// A version-2 frame or payload was malformed.
    Wire(ProtocolError),
    /// An embedded frozen MMC payload was malformed.
    MmcWire(MmcWireError),
    /// A well-formed message violated session ordering.
    InvalidState(&'static str),
    /// The peer cannot meet all mandatory M3 capabilities.
    UnsupportedCapabilities,
    /// Receiver-owned capacity was exceeded or returned twice.
    Credit(CreditError),
    /// Audio continuity, epoch, or clock correlation was invalid.
    Presentation(PresentationError),
    /// A bounded host allocation failed.
    Allocation,
}

impl fmt::Display for PlaybackProtocolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl Error for PlaybackProtocolError {}

impl From<ProtocolError> for PlaybackProtocolError {
    fn from(error: ProtocolError) -> Self {
        Self::Wire(error)
    }
}

impl From<MmcWireError> for PlaybackProtocolError {
    fn from(error: MmcWireError) -> Self {
        Self::MmcWire(error)
    }
}

impl From<CreditError> for PlaybackProtocolError {
    fn from(error: CreditError) -> Self {
        Self::Credit(error)
    }
}

impl From<PresentationError> for PlaybackProtocolError {
    fn from(error: PresentationError) -> Self {
        Self::Presentation(error)
    }
}

/// Complete semantic action yielded by one accepted wire frame.
#[derive(Debug, Eq, PartialEq)]
pub enum SessionAction<'a> {
    /// No external operation is ready yet.
    None,
    /// The handshake completed and the host should return its capabilities.
    Hello(Capabilities),
    /// A complete MMC request and optional outbound data phase is ready.
    MmcReady {
        /// Nonzero request identifier.
        id: u32,
        /// Validated request metadata.
        request: WireMmcRequest,
        /// Complete data-to-drive phase, empty for other directions.
        data: Vec<u8>,
    },
    /// Configure or replace the audio sink for an epoch.
    AudioConfig(AudioConfig),
    /// Submit one complete canonical PCM packet.
    AudioData(AudioData<'a>),
    /// Configure or replace the video sink for an epoch.
    VideoConfig(VideoConfig),
    /// Submit one completely assembled visible YUV420 frame.
    VideoReady { frame: VideoFrame, pixels: Vec<u8> },
    /// Clean or error stream termination requested by the peer.
    End(EndStream),
    /// Structured peer error.
    PeerError {
        code: ErrorCode,
        diagnostic: Vec<u8>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    AwaitHello,
    Active,
    Ended,
}

#[derive(Debug)]
struct AudioState {
    timeline: AudioTimeline,
    credit: CreditWindow,
    last_id: u32,
}

#[derive(Debug)]
struct VideoState {
    config: VideoConfig,
    credit: CreditWindow,
    last_id: u32,
    pending: Option<PendingVideo>,
}

#[derive(Debug)]
struct PendingVideo {
    id: u32,
    frame: VideoFrame,
    pixels: Vec<u8>,
}

#[derive(Debug)]
enum MmcState {
    Receiving {
        id: u32,
        request: WireMmcRequest,
        data: Vec<u8>,
    },
    Executing {
        id: u32,
    },
}

/// Receiver-side protocol state, bounded credits, and frame assembly.
#[derive(Debug)]
pub struct PlaybackSession {
    phase: Phase,
    audio: Option<AudioState>,
    video: Option<VideoState>,
    mmc: Option<MmcState>,
}

impl Default for PlaybackSession {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackSession {
    /// Creates a session awaiting a version-2 HELLO.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: Phase::AwaitHello,
            audio: None,
            video: None,
            mmc: None,
        }
    }

    /// Validates and applies one complete wire frame.
    ///
    /// # Errors
    ///
    /// Returns a fatal error for malformed payloads, invalid ordering, stale
    /// epochs, noncontiguous transfers, allocation failure, or exceeded credit.
    pub fn accept<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        if self.phase == Phase::Ended {
            return Err(PlaybackProtocolError::InvalidState("session already ended"));
        }
        if self.phase == Phase::AwaitHello {
            return self.accept_hello(frame);
        }

        match frame.header.kind {
            FrameKind::Hello | FrameKind::Capabilities => Err(PlaybackProtocolError::InvalidState(
                "handshake message after HELLO",
            )),
            FrameKind::MmcRequest => self.accept_mmc_request(frame),
            FrameKind::MmcData => self.accept_mmc_data(frame),
            FrameKind::MmcComplete => Err(PlaybackProtocolError::InvalidState(
                "host received MMC completion",
            )),
            FrameKind::AudioConfig => self.accept_audio_config(frame),
            FrameKind::AudioData => self.accept_audio_data(frame),
            FrameKind::VideoConfig => self.accept_video_config(frame),
            FrameKind::VideoFrame => self.accept_video_frame(frame),
            FrameKind::VideoData => self.accept_video_data(frame),
            FrameKind::Credit | FrameKind::Clock => Err(PlaybackProtocolError::InvalidState(
                "host received receiver telemetry",
            )),
            FrameKind::EndStream => self.accept_end(frame),
            FrameKind::Error => self.accept_peer_error(frame),
        }
    }

    /// Marks a dispatched MMC command complete so the next request may start.
    ///
    /// # Errors
    ///
    /// Returns an error unless `id` names the executing command.
    pub fn complete_mmc(&mut self, id: u32) -> Result<(), PlaybackProtocolError> {
        match self.mmc {
            Some(MmcState::Executing { id: active }) if active == id => {
                self.mmc = None;
                Ok(())
            }
            _ => Err(PlaybackProtocolError::InvalidState(
                "completion does not match live MMC request",
            )),
        }
    }

    /// Returns audio capacity only after backend storage becomes reusable.
    ///
    /// # Errors
    ///
    /// Returns an error before audio configuration or for a double release.
    pub fn release_audio(&mut self, frames: u32) -> Result<Credit, PlaybackProtocolError> {
        let audio = self
            .audio
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "audio release before configuration",
            ))?;
        audio.credit.release(frames)?;
        Ok(Credit {
            stream: CreditStream::Audio,
            epoch: audio.timeline.epoch(),
            units: frames,
        })
    }

    /// Returns video capacity after a frame is presented or deliberately
    /// dropped at the presentation boundary.
    ///
    /// # Errors
    ///
    /// Returns an error before video configuration or for a double release.
    pub fn release_video(&mut self, frames: u32) -> Result<Credit, PlaybackProtocolError> {
        let video = self
            .video
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "video release before configuration",
            ))?;
        video.credit.release(frames)?;
        Ok(Credit {
            stream: CreditStream::Video,
            epoch: video.config.epoch,
            units: frames,
        })
    }

    /// Correlates a backend rendered-sample observation with the active audio
    /// timeline.
    ///
    /// # Errors
    ///
    /// Returns an error before audio configuration or for an invalid clock.
    pub fn observe_audio_clock(
        &mut self,
        clock: Clock,
    ) -> Result<PresentationClock, PlaybackProtocolError> {
        self.audio
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "clock before audio configuration",
            ))?
            .timeline
            .observe_clock(clock)
            .map_err(Into::into)
    }

    /// Initial audio credit for the current configuration.
    #[must_use]
    pub fn initial_audio_credit(&self) -> Option<Credit> {
        self.audio.as_ref().map(|audio| Credit {
            stream: CreditStream::Audio,
            epoch: audio.timeline.epoch(),
            units: audio.credit.capacity(),
        })
    }

    /// Initial video credit for the current configuration.
    #[must_use]
    pub fn initial_video_credit(&self) -> Option<Credit> {
        self.video.as_ref().map(|video| Credit {
            stream: CreditStream::Video,
            epoch: video.config.epoch,
            units: video.credit.capacity(),
        })
    }

    /// Active video discontinuity epoch, if configured.
    #[must_use]
    pub fn video_epoch(&self) -> Option<u32> {
        self.video.as_ref().map(|video| video.config.epoch)
    }

    fn accept_hello<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_fixed(&frame, FrameKind::Hello, Capabilities::LEN)?;
        let capabilities = Capabilities::decode(frame.payload)?;
        if capabilities.features & dvd_p4_companion_protocol::features::M3
            != dvd_p4_companion_protocol::features::M3
            || capabilities.max_frame_payload < Capabilities::M3.max_frame_payload
            || capabilities.max_mmc_transfer < Capabilities::M3.max_mmc_transfer
            || capabilities.audio_credit_frames == 0
            || capabilities.video_credit_frames == 0
            || capabilities.max_video_width < 720
            || capabilities.max_video_height < 576
        {
            return Err(PlaybackProtocolError::UnsupportedCapabilities);
        }
        self.phase = Phase::Active;
        Ok(SessionAction::Hello(capabilities))
    }

    fn accept_mmc_request<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::MmcRequest)?;
        if self.mmc.is_some() {
            return Err(PlaybackProtocolError::InvalidState(
                "more than one MMC request is live",
            ));
        }
        let request = WireMmcRequest::decode(frame.payload)?;
        if request.request.direction == DataDirection::ToDrive && request.request.transfer_len != 0
        {
            let length = usize::try_from(request.request.transfer_len)
                .map_err(|_| PlaybackProtocolError::Allocation)?;
            let mut data = Vec::new();
            data.try_reserve_exact(length)
                .map_err(|_| PlaybackProtocolError::Allocation)?;
            self.mmc = Some(MmcState::Receiving {
                id: frame.header.id,
                request,
                data,
            });
            Ok(SessionAction::None)
        } else {
            self.mmc = Some(MmcState::Executing {
                id: frame.header.id,
            });
            Ok(SessionAction::MmcReady {
                id: frame.header.id,
                request,
                data: Vec::new(),
            })
        }
    }

    fn accept_mmc_data<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        let chunk = decode_mmc_data(frame.payload)?;
        let Some(MmcState::Receiving { id, request, data }) = self.mmc.as_mut() else {
            return Err(PlaybackProtocolError::InvalidState(
                "MMC data without receiving request",
            ));
        };
        if *id != frame.header.id || usize::try_from(chunk.offset).ok() != Some(data.len()) {
            return Err(PlaybackProtocolError::InvalidState(
                "MMC data identifier or offset is not contiguous",
            ));
        }
        let transfer_len = usize::try_from(request.request.transfer_len)
            .map_err(|_| PlaybackProtocolError::Allocation)?;
        if chunk.data.is_empty() || chunk.data.len() > transfer_len - data.len() {
            return Err(PlaybackProtocolError::InvalidState(
                "invalid MMC data chunk length",
            ));
        }
        data.extend_from_slice(chunk.data);
        let complete = data.len() == transfer_len;
        if (frame.header.flags == FLAG_END) != complete {
            return Err(PlaybackProtocolError::InvalidState(
                "MMC data END does not mark the final byte",
            ));
        }
        if !complete {
            return Ok(SessionAction::None);
        }
        let Some(MmcState::Receiving { id, request, data }) = self.mmc.take() else {
            return Err(PlaybackProtocolError::InvalidState("lost MMC request"));
        };
        self.mmc = Some(MmcState::Executing { id });
        Ok(SessionAction::MmcReady { id, request, data })
    }

    fn accept_audio_config<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_fixed(&frame, FrameKind::AudioConfig, AudioConfig::LEN)?;
        let config = AudioConfig::decode(frame.payload)?;
        require_new_epoch(
            self.audio.as_ref().map(|state| state.timeline.epoch()),
            config.epoch,
        )?;
        self.audio = Some(AudioState {
            timeline: AudioTimeline::new(config),
            credit: CreditWindow::new(Capabilities::M3.audio_credit_frames),
            last_id: 0,
        });
        Ok(SessionAction::AudioConfig(config))
    }

    fn accept_audio_data<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::AudioData)?;
        let packet = decode_audio_data(frame.payload)?;
        let audio = self
            .audio
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "audio data before configuration",
            ))?;
        require_next_id(audio.last_id, frame.header.id)?;
        audio.credit.consume(packet.frames)?;
        if let Err(error) = audio.timeline.accept_audio(&packet) {
            audio.credit.release(packet.frames)?;
            return Err(error.into());
        }
        audio.last_id = frame.header.id;
        Ok(SessionAction::AudioData(packet))
    }

    fn accept_video_config<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_fixed(&frame, FrameKind::VideoConfig, VideoConfig::LEN)?;
        let config = VideoConfig::decode(frame.payload)?;
        require_new_epoch(
            self.video.as_ref().map(|state| state.config.epoch),
            config.epoch,
        )?;
        self.video = Some(VideoState {
            config,
            credit: CreditWindow::new(u32::from(Capabilities::M3.video_credit_frames)),
            last_id: 0,
            pending: None,
        });
        Ok(SessionAction::VideoConfig(config))
    }

    fn accept_video_frame<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_flags(&frame, FrameKind::VideoFrame, 0)?;
        let metadata = VideoFrame::decode(frame.payload)?;
        let video = self
            .video
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "video frame before configuration",
            ))?;
        if video.pending.is_some() {
            return Err(PlaybackProtocolError::InvalidState(
                "new video frame before prior frame completed",
            ));
        }
        if metadata.epoch != video.config.epoch {
            return Err(PresentationError::StaleEpoch {
                expected: video.config.epoch,
                actual: metadata.epoch,
            }
            .into());
        }
        require_next_id(video.last_id, frame.header.id)?;
        let expected = video.config.frame_bytes()?;
        if metadata.data_len != expected {
            return Err(PlaybackProtocolError::InvalidState(
                "video frame length does not match configuration",
            ));
        }
        video.credit.consume(1)?;
        let length =
            usize::try_from(metadata.data_len).map_err(|_| PlaybackProtocolError::Allocation)?;
        let mut pixels = Vec::new();
        if pixels.try_reserve_exact(length).is_err() {
            video.credit.release(1)?;
            return Err(PlaybackProtocolError::Allocation);
        }
        video.pending = Some(PendingVideo {
            id: frame.header.id,
            frame: metadata,
            pixels,
        });
        Ok(SessionAction::None)
    }

    fn accept_video_data<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        let chunk = decode_mmc_data(frame.payload)?;
        let video = self
            .video
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "video data before configuration",
            ))?;
        let pending = video
            .pending
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "video data without frame metadata",
            ))?;
        if pending.id != frame.header.id
            || usize::try_from(chunk.offset).ok() != Some(pending.pixels.len())
        {
            return Err(PlaybackProtocolError::InvalidState(
                "video data identifier or offset is not contiguous",
            ));
        }
        let data_len = usize::try_from(pending.frame.data_len)
            .map_err(|_| PlaybackProtocolError::Allocation)?;
        if chunk.data.is_empty() || chunk.data.len() > data_len - pending.pixels.len() {
            return Err(PlaybackProtocolError::InvalidState(
                "invalid video data chunk length",
            ));
        }
        pending.pixels.extend_from_slice(chunk.data);
        let complete = pending.pixels.len() == data_len;
        if (frame.header.flags == FLAG_END) != complete {
            return Err(PlaybackProtocolError::InvalidState(
                "video data END does not mark the final byte",
            ));
        }
        if !complete {
            return Ok(SessionAction::None);
        }
        let Some(pending) = video.pending.take() else {
            return Err(PlaybackProtocolError::InvalidState("lost video frame"));
        };
        video.last_id = pending.id;
        Ok(SessionAction::VideoReady {
            frame: pending.frame,
            pixels: pending.pixels,
        })
    }

    fn accept_end<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_fixed(&frame, FrameKind::EndStream, EndStream::LEN)?;
        let end = EndStream::decode(frame.payload)?;
        if self.mmc.is_some() {
            return Err(PlaybackProtocolError::InvalidState(
                "end stream while MMC request is live",
            ));
        }
        if self
            .video
            .as_ref()
            .is_some_and(|video| video.pending.is_some())
        {
            return Err(PlaybackProtocolError::InvalidState(
                "end stream during video frame",
            ));
        }
        let active_epoch = self
            .audio
            .as_ref()
            .map(|audio| audio.timeline.epoch())
            .or_else(|| self.video.as_ref().map(|video| video.config.epoch));
        if active_epoch.is_some_and(|epoch| epoch != end.epoch) {
            return Err(PresentationError::StaleEpoch {
                expected: active_epoch.unwrap_or(0),
                actual: end.epoch,
            }
            .into());
        }
        self.phase = Phase::Ended;
        Ok(SessionAction::End(end))
    }

    fn accept_peer_error<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::Error)?;
        let (code, diagnostic) = decode_error(frame.payload)?;
        self.phase = Phase::Ended;
        Ok(SessionAction::PeerError {
            code,
            diagnostic: diagnostic.to_vec(),
        })
    }
}

fn require_fixed(
    frame: &Frame<'_>,
    kind: FrameKind,
    length: usize,
) -> Result<(), PlaybackProtocolError> {
    require_flags(frame, kind, FLAG_END)?;
    if frame.payload.len() == length {
        Ok(())
    } else {
        Err(ProtocolError::InvalidPayloadLength {
            expected: length,
            actual: frame.payload.len(),
        }
        .into())
    }
}

fn require_end(frame: &Frame<'_>, kind: FrameKind) -> Result<(), PlaybackProtocolError> {
    require_flags(frame, kind, FLAG_END)
}

fn require_flags(
    frame: &Frame<'_>,
    kind: FrameKind,
    flags: u16,
) -> Result<(), PlaybackProtocolError> {
    if frame.header.kind == kind && frame.header.flags == flags {
        Ok(())
    } else {
        Err(PlaybackProtocolError::InvalidState(
            "message kind or flags do not match payload",
        ))
    }
}

fn require_new_epoch(previous: Option<u32>, next: u32) -> Result<(), PlaybackProtocolError> {
    if previous.is_none_or(|epoch| next > epoch) {
        Ok(())
    } else {
        Err(PlaybackProtocolError::InvalidState(
            "configuration epoch did not advance",
        ))
    }
}

fn require_next_id(previous: u32, next: u32) -> Result<(), PlaybackProtocolError> {
    if next > previous {
        Ok(())
    } else {
        Err(PlaybackProtocolError::InvalidState(
            "stream identifier did not increase",
        ))
    }
}

#[cfg(target_os = "linux")]
mod linux_runtime {
    use std::{
        io::{self, Write},
        path::Path,
        sync::{Arc, Mutex, PoisonError, mpsc},
        thread,
        time::{Duration, Instant},
    };

    use dvd_p4_companion_protocol::{
        DecodeStatus, FrameDecoder, FrameHeader, HEADER_LEN, MAGIC, MAX_FRAME_PAYLOAD,
        MAX_MMC_DATA_BYTES, encode_error, encode_mmc_completion, encode_mmc_data,
    };
    use dvd_p4_linux_scsi::LinuxScsiTransport;
    use dvd_p4_mmc::{MAX_SENSE_LEN, MmcCompletion, MmcRequest, MmcTransport};
    use dvd_p4_player_core::{PresentationPolicy, VideoDecision};
    use serial2::SerialPort;

    use super::{
        Capabilities, Credit, DataDirection, Error, ErrorCode, FLAG_END, FrameKind,
        PlaybackProtocolError, PlaybackSession, PresentationError, SessionAction, fmt,
    };
    use crate::{
        audio::{AudioSink, AudioSinkError, CpalAudioSink},
        video::{VideoCommand, VideoFeedback},
    };

    const LINK_READ_TIMEOUT: Duration = Duration::from_millis(10);
    /// Stale bytes tolerated before the first frame of a session; an abandoned
    /// session leaves at most the P4's in-flight endpoint buffer behind.
    const MAX_PREAMBLE_BYTES: usize = 64 * 1024;
    const CLOCK_INTERVAL: Duration = Duration::from_millis(50);
    const CONFIGURE_TIMEOUT: Duration = Duration::from_secs(5);
    const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
    const LINK_READ_CHUNK_BYTES: usize = 64 * 1024;
    const LINK_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    struct VideoClockFallback {
        anchor: Option<super::PresentationClock>,
    }

    impl VideoClockFallback {
        fn observe(
            &mut self,
            epoch: u32,
            pts_90khz: u64,
            monotonic_ns: u64,
        ) -> super::PresentationClock {
            *self.anchor.get_or_insert(super::PresentationClock {
                epoch,
                pts_90khz,
                monotonic_ns,
            })
        }

        fn reset(&mut self) {
            self.anchor = None;
        }
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    struct RecentLinkBytes {
        bytes: [u8; 32],
        used: usize,
    }

    impl RecentLinkBytes {
        fn observe(&mut self, input: &[u8]) {
            let capacity = self.bytes.len();
            if input.len() >= capacity {
                self.bytes.copy_from_slice(&input[input.len() - capacity..]);
                self.used = capacity;
                return;
            }
            let retained = self.used.min(capacity - input.len());
            self.bytes.copy_within(self.used - retained..self.used, 0);
            self.bytes[retained..retained + input.len()].copy_from_slice(input);
            self.used = retained + input.len();
        }

        fn as_slice(&self) -> &[u8] {
            &self.bytes[..self.used]
        }
    }

    /// Fatal platform playback-session failure.
    #[derive(Debug)]
    pub enum PlaybackRunError {
        /// Serial link or local channel I/O failed.
        Io(io::Error),
        /// Peer input violated the version-2 protocol.
        Protocol(PlaybackProtocolError),
        /// CPAL configuration or queue submission failed.
        Audio(AudioSinkError),
        /// SCSI execution failed.
        Scsi(String),
        /// Video event loop failed or disconnected.
        Video(String),
        /// The peer explicitly terminated with a structured error.
        Peer { code: ErrorCode, diagnostic: String },
        /// A worker failed to return a required result.
        WorkerStopped,
        /// A bounded drain or configuration wait expired.
        Timeout(&'static str),
    }

    impl fmt::Display for PlaybackRunError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            match self {
                Self::Io(error) => write!(formatter, "P4 link I/O failed: {error}"),
                Self::Protocol(error) => write!(formatter, "P4 protocol failed: {error}"),
                Self::Audio(error) => write!(formatter, "audio sink failed: {error}"),
                Self::Scsi(error) => write!(formatter, "SCSI backend failed: {error}"),
                Self::Video(error) => write!(formatter, "video sink failed: {error}"),
                Self::Peer { code, diagnostic } => {
                    write!(formatter, "P4 ended session ({code:?}): {diagnostic}")
                }
                Self::WorkerStopped => formatter.write_str("playback worker stopped unexpectedly"),
                Self::Timeout(operation) => write!(formatter, "timed out waiting for {operation}"),
            }
        }
    }

    impl Error for PlaybackRunError {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            match self {
                Self::Io(error) => Some(error),
                Self::Protocol(error) => Some(error),
                Self::Audio(error) => Some(error),
                Self::Scsi(_)
                | Self::Video(_)
                | Self::Peer { .. }
                | Self::WorkerStopped
                | Self::Timeout(_) => None,
            }
        }
    }

    impl From<io::Error> for PlaybackRunError {
        fn from(error: io::Error) -> Self {
            Self::Io(error)
        }
    }

    impl From<PlaybackProtocolError> for PlaybackRunError {
        fn from(error: PlaybackProtocolError) -> Self {
            Self::Protocol(error)
        }
    }

    impl From<AudioSinkError> for PlaybackRunError {
        fn from(error: AudioSinkError) -> Self {
            Self::Audio(error)
        }
    }

    struct ScsiJob {
        id: u32,
        request: MmcRequest,
        data: Vec<u8>,
    }

    struct ScsiDone {
        id: u32,
        request: MmcRequest,
        data: Vec<u8>,
        completion: MmcCompletion,
    }

    type ScsiResult = Result<ScsiDone, String>;

    /// One CDC ACM port shared by the sole reader and sole writer.
    struct CdcLink {
        port: SerialPort,
    }

    impl CdcLink {
        fn open(path: &Path) -> io::Result<Self> {
            let mut port = SerialPort::open(path, 115_200)?;
            port.set_read_timeout(LINK_READ_TIMEOUT)?;
            port.set_write_timeout(LINK_WRITE_TIMEOUT)?;
            port.discard_buffers()?;
            port.set_dtr(true)?;
            Ok(Self { port })
        }
    }

    impl Drop for CdcLink {
        fn drop(&mut self) {
            let _ = self.port.set_dtr(false);
        }
    }

    impl Write for &CdcLink {
        fn write(&mut self, source: &[u8]) -> io::Result<usize> {
            self.port.write(source)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.port.flush()
        }
    }

    /// Sole serializer of outgoing link frames.
    ///
    /// Frames are handed to a dedicated thread so the session loop never
    /// blocks on the link while it should be reading; the protocol bounds what
    /// can be outstanding (one MMC response plus credit and clock frames), so
    /// the queue needs no separate cap.
    struct LinkWriter {
        frames: Option<mpsc::Sender<Vec<u8>>>,
        failure: Arc<Mutex<Option<io::Error>>>,
        worker: Option<thread::JoinHandle<()>>,
    }

    impl LinkWriter {
        fn spawn(link: Arc<CdcLink>) -> Self {
            let (frames, queue) = mpsc::channel::<Vec<u8>>();
            let failure = Arc::new(Mutex::new(None));
            let worker_failure = Arc::clone(&failure);
            let worker = thread::spawn(move || {
                let mut sink: &CdcLink = &link;
                for frame in queue {
                    if let Err(error) = sink.write_all(&frame).and_then(|()| sink.flush()) {
                        *worker_failure
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(error);
                        return;
                    }
                }
            });
            Self {
                frames: Some(frames),
                failure,
                worker: Some(worker),
            }
        }

        fn send(&self, frame: Vec<u8>) -> Result<(), PlaybackRunError> {
            match &self.frames {
                Some(frames) if frames.send(frame).is_ok() => Ok(()),
                _ => Err(self.take_failure()),
            }
        }

        /// Flushes every queued frame and reports a link write failure.
        fn finish(mut self) -> Result<(), PlaybackRunError> {
            drop(self.frames.take());
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
            match self
                .failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                Some(error) => Err(PlaybackRunError::Io(error)),
                None => Ok(()),
            }
        }

        fn take_failure(&self) -> PlaybackRunError {
            self.failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .map_or(PlaybackRunError::WorkerStopped, PlaybackRunError::Io)
        }
    }

    /// Sole reader for the CDC ACM byte stream.
    struct LinkReader {
        link: Arc<CdcLink>,
    }

    impl LinkReader {
        fn spawn(link: Arc<CdcLink>) -> Self {
            Self { link }
        }

        fn receive(&self) -> Result<Option<Vec<u8>>, PlaybackRunError> {
            let mut bytes = vec![0_u8; LINK_READ_CHUNK_BYTES];
            match self.link.port.read(&mut bytes) {
                Ok(0) => Ok(None),
                Ok(count) => {
                    bytes.truncate(count);
                    Ok(Some(bytes))
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    Ok(None)
                }
                Err(error) => Err(PlaybackRunError::Io(error)),
            }
        }

        fn finish(self) {}
    }

    /// Runs a complete Linux v2 link session while the caller owns the
    /// main-thread Winit presentation loop.
    ///
    /// Dedicated reader and writer threads drain both link directions while
    /// the calling worker owns protocol and playback state.
    ///
    /// # Errors
    ///
    /// Returns on link, protocol, SCSI, audio, video, worker, or timeout
    /// failure. A best-effort ERROR is sent before protocol teardown.
    pub fn run_linux_session(
        link_path: &Path,
        drive_path: &Path,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        let result =
            run_linux_session_on_link(link_path, drive_path, video_commands, video_feedback);
        if result.is_err() {
            let _ = video_commands.send(VideoCommand::End { drain: false });
        }
        result
    }

    fn run_linux_session_on_link(
        link_path: &Path,
        drive_path: &Path,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        let link = Arc::new(CdcLink::open(link_path)?);
        let reader = LinkReader::spawn(Arc::clone(&link));
        let writer = LinkWriter::spawn(Arc::clone(&link));
        let result =
            run_linux_session_inner(&reader, &writer, drive_path, video_commands, video_feedback);
        reader.finish();
        let flushed = writer.finish();
        result.and(flushed)
    }

    #[allow(clippy::too_many_lines)]
    fn run_linux_session_inner(
        reader: &LinkReader,
        writer: &LinkWriter,
        drive_path: &Path,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        let drive = LinuxScsiTransport::open(drive_path)
            .map_err(|error| PlaybackRunError::Scsi(error.to_string()))?;
        let (scsi_jobs, job_receiver) = mpsc::sync_channel::<ScsiJob>(1);
        let (result_sender, scsi_results) = mpsc::sync_channel::<ScsiResult>(1);
        thread::spawn(move || scsi_worker(drive, job_receiver, result_sender));

        let mut session = PlaybackSession::new();
        let mut audio: Option<Arc<CpalAudioSink>> = None;
        let mut scratch = vec![0_u8; MAX_FRAME_PAYLOAD as usize];
        let mut decoder = FrameDecoder::new(&mut scratch);
        let mut fallback_video_clock = VideoClockFallback::default();
        let mut recent_link_bytes = RecentLinkBytes::default();
        let mut last_link_frame = None;
        let mut next_clock = Instant::now() + CLOCK_INTERVAL;
        let mut next_audio_diagnostics = Instant::now() + Duration::from_secs(5);
        let mut preamble = Some(Vec::new());

        loop {
            poll_scsi(writer, &mut session, &scsi_results)?;
            poll_audio(
                writer,
                &mut session,
                audio.as_deref(),
                &mut next_clock,
                &mut next_audio_diagnostics,
            )?;
            poll_video(writer, &mut session, video_feedback)?;

            let Some(mut input) = reader.receive()? else {
                continue;
            };
            let mut count = input.len();
            let mut offset = 0;
            if let Some(pending) = preamble.as_mut() {
                pending.extend_from_slice(&input[..count]);
                let Some(start) = find_session_start(pending) else {
                    if pending.len() > MAX_PREAMBLE_BYTES {
                        send_error_frame(writer, 0, ErrorCode::Malformed, "no session start")?;
                        return Err(PlaybackProtocolError::InvalidState(
                            "no HELLO within the session preamble",
                        )
                        .into());
                    }
                    let keep = pending.len().saturating_sub(HEADER_LEN - 1);
                    pending.drain(..keep);
                    continue;
                };
                if start != 0 {
                    eprintln!("discarded {start} stale bytes before the session start");
                }
                input = pending.split_off(start);
                count = input.len();
                preamble = None;
            }
            while offset < count {
                let chunk_start = offset;
                let progress = decoder.push(&input[offset..count]);
                offset += progress.consumed;
                recent_link_bytes.observe(&input[chunk_start..offset]);
                let frame = match progress.status {
                    DecodeStatus::NeedInput => continue,
                    DecodeStatus::Error(error) => {
                        let unread_end = count.min(offset.saturating_add(32));
                        eprintln!(
                            "invalid link frame error={error:?} last={last_link_frame:?} recent={:02x?} unread={:02x?}",
                            recent_link_bytes.as_slice(),
                            &input[offset..unread_end],
                        );
                        send_error_frame(writer, 0, ErrorCode::Malformed, "invalid v2 frame")?;
                        return Err(PlaybackProtocolError::Wire(error).into());
                    }
                    DecodeStatus::Frame(frame) => frame,
                };
                let prefix_len = frame.payload.len().min(8);
                let mut payload_prefix = [0; 8];
                payload_prefix[..prefix_len].copy_from_slice(&frame.payload[..prefix_len]);
                last_link_frame = Some((frame.header, payload_prefix, prefix_len));
                let action = match session.accept(frame) {
                    Ok(action) => action,
                    Err(error) => {
                        eprintln!(
                            "rejected frame kind={:?} id={} flags=0x{:04x} payload_len={} error={error}",
                            frame.header.kind,
                            frame.header.id,
                            frame.header.flags,
                            frame.header.payload_len,
                        );
                        let code = protocol_error_code(&error);
                        send_error_frame(writer, frame.header.id, code, "invalid v2 session")?;
                        return Err(error.into());
                    }
                };
                let ended = handle_action(
                    writer,
                    &mut session,
                    action,
                    &mut audio,
                    &scsi_jobs,
                    video_commands,
                    video_feedback,
                    &mut fallback_video_clock,
                )?;
                if ended {
                    drain_session(
                        writer,
                        &mut session,
                        audio.as_deref(),
                        video_commands,
                        video_feedback,
                    )?;
                    return Ok(());
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_action(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        action: SessionAction<'_>,
        audio: &mut Option<Arc<CpalAudioSink>>,
        scsi_jobs: &mpsc::SyncSender<ScsiJob>,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
        fallback_video_clock: &mut VideoClockFallback,
    ) -> Result<bool, PlaybackRunError> {
        match action {
            SessionAction::None => {}
            SessionAction::Hello(_) => send_payload(
                writer,
                FrameKind::Capabilities,
                FLAG_END,
                0,
                &Capabilities::M3.encode(),
            )?,
            SessionAction::MmcReady { id, request, data } => scsi_jobs
                .send(ScsiJob {
                    id,
                    request: request.request,
                    data,
                })
                .map_err(|_| PlaybackRunError::WorkerStopped)?,
            SessionAction::AudioConfig(config) => {
                fallback_video_clock.reset();
                if let Some(sink) = audio.as_ref() {
                    video_commands
                        .send(VideoCommand::Flush(config.epoch))
                        .map_err(|_| PlaybackRunError::WorkerStopped)?;
                    wait_video_flush(config.epoch, video_feedback)?;
                    sink.start_epoch(config)?;
                } else {
                    let sink = Arc::new(CpalAudioSink::open_default(
                        config,
                        Capabilities::M3.audio_credit_frames,
                    )?);
                    eprintln!("audio device: {}", sink.device_description());
                    *audio = Some(sink);
                }
                let credit =
                    session
                        .initial_audio_credit()
                        .ok_or(PlaybackProtocolError::InvalidState(
                            "audio configuration did not stick",
                        ))?;
                send_credit(writer, credit)?;
            }
            SessionAction::AudioData(packet) => {
                let sink = audio.as_ref().ok_or(PlaybackProtocolError::InvalidState(
                    "audio sink missing after configuration",
                ))?;
                sink.enqueue(packet)?;
            }
            SessionAction::VideoConfig(config) => {
                fallback_video_clock.reset();
                video_commands
                    .send(VideoCommand::Configure(config))
                    .map_err(|_| PlaybackRunError::WorkerStopped)?;
                wait_video_configuration(session, config.epoch, writer, video_feedback)?;
                let credit =
                    session
                        .initial_video_credit()
                        .ok_or(PlaybackProtocolError::InvalidState(
                            "video configuration did not stick",
                        ))?;
                send_credit(writer, credit)?;
            }
            SessionAction::VideoReady { frame, pixels } => {
                let sink = Arc::clone(audio.as_ref().ok_or(
                    PlaybackProtocolError::InvalidState("video arrived before audio clock"),
                )?);
                let clock = sink.clock();
                let observation = select_video_clock(
                    fallback_video_clock,
                    session.observe_audio_clock(clock),
                    frame.epoch,
                    frame.pts_90khz,
                    clock.monotonic_ns,
                )?;
                dispatch_video(video_commands, sink, frame, pixels, observation)?;
            }
            SessionAction::End(_) => return Ok(true),
            SessionAction::PeerError { code, diagnostic } => {
                return Err(PlaybackRunError::Peer {
                    code,
                    diagnostic: String::from_utf8_lossy(&diagnostic).into_owned(),
                });
            }
        }
        Ok(false)
    }

    fn select_video_clock(
        fallback: &mut VideoClockFallback,
        audio_observation: Result<super::PresentationClock, PlaybackProtocolError>,
        frame_epoch: u32,
        frame_pts_90khz: u64,
        monotonic_ns: u64,
    ) -> Result<super::PresentationClock, PlaybackProtocolError> {
        match audio_observation {
            Ok(observation) => {
                fallback.reset();
                Ok(observation)
            }
            Err(PlaybackProtocolError::Presentation(PresentationError::MissingAudioAnchor)) => {
                Ok(fallback.observe(frame_epoch, frame_pts_90khz, monotonic_ns))
            }
            Err(error) => Err(error),
        }
    }

    fn dispatch_video(
        video_commands: &mpsc::SyncSender<VideoCommand>,
        audio: Arc<CpalAudioSink>,
        frame: dvd_p4_companion_protocol::VideoFrame,
        pixels: Vec<u8>,
        observation: dvd_p4_player_core::PresentationClock,
    ) -> Result<(), PlaybackRunError> {
        let (deadline_ns, drop_after_ns) = match PresentationPolicy::default()
            .decide(frame.epoch, frame.pts_90khz, observation)
            .map_err(PlaybackProtocolError::Presentation)?
        {
            // Route even an already-late frame through the presentation loop
            // so one place owns and reports every presented/dropped outcome.
            VideoDecision::DropLate { .. } => (None, 0),
            VideoDecision::Present { drop_after_ns } => (None, drop_after_ns),
            VideoDecision::WaitUntil {
                deadline_ns,
                drop_after_ns,
            } => (Some(deadline_ns), drop_after_ns),
        };
        video_commands
            .send(VideoCommand::Frame {
                frame,
                pixels,
                deadline_ns,
                drop_after_ns,
                audio,
            })
            .map_err(|_| PlaybackRunError::WorkerStopped)
    }

    #[allow(clippy::needless_pass_by_value)]
    fn scsi_worker(
        mut drive: LinuxScsiTransport,
        jobs: mpsc::Receiver<ScsiJob>,
        results: mpsc::SyncSender<ScsiResult>,
    ) {
        while let Ok(job) = jobs.recv() {
            let mut data = job.data;
            let length = usize::try_from(job.request.transfer_len).unwrap_or(usize::MAX);
            if job.request.direction != DataDirection::ToDrive {
                if data.try_reserve_exact(length).is_err() {
                    let _ = results.send(Err("MMC transfer allocation failed".into()));
                    continue;
                }
                data.resize(length, 0);
            }
            let result = drive
                .execute(job.request, &mut data)
                .map(|completion| ScsiDone {
                    id: job.id,
                    request: job.request,
                    data,
                    completion,
                })
                .map_err(|error| error.to_string());
            if results.send(result).is_err() {
                break;
            }
        }
    }

    fn poll_scsi(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        results: &mpsc::Receiver<ScsiResult>,
    ) -> Result<(), PlaybackRunError> {
        loop {
            match results.try_recv() {
                Ok(Ok(done)) => {
                    if done.completion.residual > done.request.transfer_len {
                        return Err(PlaybackProtocolError::InvalidState(
                            "SCSI residual exceeds requested transfer",
                        )
                        .into());
                    }
                    if done.request.direction == DataDirection::FromDrive {
                        let valid =
                            usize::try_from(done.request.transfer_len - done.completion.residual)
                                .map_err(|_| PlaybackProtocolError::Allocation)?;
                        send_chunked_data(
                            writer,
                            FrameKind::MmcData,
                            done.id,
                            &done.data[..valid],
                        )?;
                    }
                    send_completion(writer, done.id, &done.completion)?;
                    session.complete_mmc(done.id)?;
                }
                Ok(Err(error)) => {
                    send_error_frame(writer, 0, ErrorCode::LocalIo, "SCSI backend failure")?;
                    return Err(PlaybackRunError::Scsi(error));
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(PlaybackRunError::WorkerStopped);
                }
            }
        }
    }

    fn poll_audio(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        audio: Option<&CpalAudioSink>,
        next_clock: &mut Instant,
        next_diagnostics: &mut Instant,
    ) -> Result<(), PlaybackRunError> {
        let Some(audio) = audio else {
            return Ok(());
        };
        let released = audio.take_released_frames();
        if released != 0 {
            send_credit(writer, session.release_audio(released)?)?;
        }
        if Instant::now() >= *next_clock {
            let clock = audio.clock();
            match session.observe_audio_clock(clock) {
                Ok(_) => send_payload(writer, FrameKind::Clock, FLAG_END, 0, &clock.encode())?,
                Err(PlaybackProtocolError::Presentation(PresentationError::MissingAudioAnchor)) => {
                }
                Err(error) => return Err(error.into()),
            }
            *next_clock = Instant::now() + CLOCK_INTERVAL;
        }
        if Instant::now() >= *next_diagnostics {
            let diagnostics = audio.diagnostics();
            eprintln!(
                "audio outcomes media={} late={} silence={}",
                diagnostics.media_frames, diagnostics.late_frames, diagnostics.silence_frames
            );
            *next_diagnostics = Instant::now() + Duration::from_secs(5);
        }
        Ok(())
    }

    fn poll_video(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        loop {
            match feedback.try_recv() {
                Ok(VideoFeedback::Released { epoch, frames }) => {
                    if session.video_epoch() == Some(epoch) {
                        send_credit(writer, session.release_video(frames)?)?;
                    }
                }
                Ok(VideoFeedback::Failed(error)) => return Err(PlaybackRunError::Video(error)),
                Ok(
                    VideoFeedback::Configured(_)
                    | VideoFeedback::Flushed(_)
                    | VideoFeedback::Drained,
                ) => {
                    return Err(
                        PlaybackProtocolError::InvalidState("unexpected video feedback").into(),
                    );
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(PlaybackRunError::WorkerStopped);
                }
            }
        }
    }

    fn wait_video_configuration(
        session: &mut PlaybackSession,
        epoch: u32,
        writer: &LinkWriter,
        feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        let deadline = Instant::now() + CONFIGURE_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PlaybackRunError::Timeout("video configuration"));
            }
            match feedback.recv_timeout(remaining) {
                Ok(VideoFeedback::Configured(actual)) if actual == epoch => return Ok(()),
                Ok(VideoFeedback::Released {
                    epoch: actual,
                    frames,
                }) if session.video_epoch() == Some(actual) => {
                    send_credit(writer, session.release_video(frames)?)?;
                }
                Ok(VideoFeedback::Released { .. }) => {}
                Ok(VideoFeedback::Failed(error)) => return Err(PlaybackRunError::Video(error)),
                Ok(
                    VideoFeedback::Configured(_)
                    | VideoFeedback::Flushed(_)
                    | VideoFeedback::Drained,
                ) => {
                    return Err(PlaybackProtocolError::InvalidState(
                        "video feedback epoch or state mismatch",
                    )
                    .into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(PlaybackRunError::Timeout("video configuration"));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(PlaybackRunError::WorkerStopped);
                }
            }
        }
    }

    fn wait_video_flush(
        epoch: u32,
        feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        let deadline = Instant::now() + CONFIGURE_TIMEOUT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(PlaybackRunError::Timeout("video flush"));
            }
            match feedback.recv_timeout(remaining) {
                Ok(VideoFeedback::Flushed(actual)) if actual == epoch => return Ok(()),
                Ok(VideoFeedback::Released { .. }) => {}
                Ok(VideoFeedback::Failed(error)) => return Err(PlaybackRunError::Video(error)),
                Ok(
                    VideoFeedback::Configured(_)
                    | VideoFeedback::Flushed(_)
                    | VideoFeedback::Drained,
                ) => {
                    return Err(PlaybackProtocolError::InvalidState(
                        "video feedback epoch or state mismatch",
                    )
                    .into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    return Err(PlaybackRunError::Timeout("video flush"));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(PlaybackRunError::WorkerStopped);
                }
            }
        }
    }

    fn drain_session(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        audio: Option<&CpalAudioSink>,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        video_commands
            .send(VideoCommand::End { drain: true })
            .map_err(|_| PlaybackRunError::WorkerStopped)?;
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        let mut video_drained = session.video_epoch().is_none();
        loop {
            if let Some(audio) = audio {
                let released = audio.take_released_frames();
                if released != 0 {
                    send_credit(writer, session.release_audio(released)?)?;
                }
            }
            match video_feedback.try_recv() {
                Ok(VideoFeedback::Released { epoch, frames }) => {
                    if session.video_epoch() == Some(epoch) {
                        send_credit(writer, session.release_video(frames)?)?;
                    }
                }
                Ok(VideoFeedback::Drained) => video_drained = true,
                Ok(VideoFeedback::Failed(error)) => return Err(PlaybackRunError::Video(error)),
                Ok(VideoFeedback::Configured(_) | VideoFeedback::Flushed(_))
                | Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) if video_drained => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(PlaybackRunError::WorkerStopped);
                }
            }
            let audio_drained = audio.is_none_or(|sink| sink.clock().queued_frames == 0);
            if audio_drained && video_drained {
                if let Some(audio) = audio {
                    let clock = audio.clock();
                    if session.observe_audio_clock(clock).is_ok() {
                        send_payload(writer, FrameKind::Clock, FLAG_END, 0, &clock.encode())?;
                    }
                }
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(PlaybackRunError::Timeout("A/V drain"));
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn send_credit(writer: &LinkWriter, credit: Credit) -> Result<(), PlaybackRunError> {
        send_payload(writer, FrameKind::Credit, FLAG_END, 0, &credit.encode())
    }

    fn send_completion(
        writer: &LinkWriter,
        id: u32,
        completion: &MmcCompletion,
    ) -> Result<(), PlaybackRunError> {
        let mut payload = [0_u8; 16 + MAX_SENSE_LEN];
        let length = encode_mmc_completion(completion, &mut payload).map_err(|_| {
            PlaybackProtocolError::InvalidState("MMC completion output buffer is too short")
        })?;
        send_payload(
            writer,
            FrameKind::MmcComplete,
            FLAG_END,
            id,
            &payload[..length],
        )
    }

    fn send_chunked_data(
        writer: &LinkWriter,
        kind: FrameKind,
        id: u32,
        data: &[u8],
    ) -> Result<(), PlaybackRunError> {
        for (index, chunk) in data.chunks(MAX_MMC_DATA_BYTES).enumerate() {
            let offset = index
                .checked_mul(MAX_MMC_DATA_BYTES)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or(PlaybackProtocolError::Allocation)?;
            let mut payload = vec![0_u8; chunk.len() + 4];
            let length = encode_mmc_data(offset, chunk, &mut payload).map_err(|_| {
                PlaybackProtocolError::InvalidState("MMC data output buffer is too short")
            })?;
            let final_chunk = usize::try_from(offset)
                .ok()
                .and_then(|value| value.checked_add(chunk.len()))
                == Some(data.len());
            send_payload(
                writer,
                kind,
                if final_chunk { FLAG_END } else { 0 },
                id,
                &payload[..length],
            )?;
        }
        Ok(())
    }

    fn send_error_frame(
        writer: &LinkWriter,
        id: u32,
        code: ErrorCode,
        diagnostic: &str,
    ) -> Result<(), PlaybackRunError> {
        let mut payload = [0_u8; 128];
        let length = encode_error(code, diagnostic, &mut payload)
            .map_err(|_| PlaybackProtocolError::InvalidState("ERROR output buffer is too short"))?;
        send_payload(writer, FrameKind::Error, FLAG_END, id, &payload[..length])
    }

    fn send_payload(
        writer: &LinkWriter,
        kind: FrameKind,
        flags: u16,
        id: u32,
        payload: &[u8],
    ) -> Result<(), PlaybackRunError> {
        let payload_len =
            u32::try_from(payload.len()).map_err(|_| PlaybackProtocolError::Allocation)?;
        let header = FrameHeader {
            kind,
            flags,
            id,
            payload_len,
        };
        let mut frame = Vec::with_capacity(HEADER_LEN + payload.len());
        frame.extend_from_slice(&header.encode());
        frame.extend_from_slice(payload);
        writer.send(frame)
    }

    /// Locates the first complete HELLO header. A magic inside the tail of an
    /// abandoned frame is skipped; a magic without a whole header yet is left
    /// for the next read.
    fn find_session_start(bytes: &[u8]) -> Option<usize> {
        let mut from = 0;
        while let Some(found) = bytes[from..]
            .windows(MAGIC.len())
            .position(|window| window == MAGIC)
        {
            let start = from + found;
            let header: [u8; HEADER_LEN] = bytes.get(start..start + HEADER_LEN)?.try_into().ok()?;
            match FrameHeader::decode(&header) {
                Ok(header) if header.kind == FrameKind::Hello && header.id == 0 => {
                    return Some(start);
                }
                _ => from = start + 1,
            }
        }
        None
    }

    const fn protocol_error_code(error: &PlaybackProtocolError) -> ErrorCode {
        match error {
            PlaybackProtocolError::UnsupportedCapabilities => ErrorCode::UnsupportedCapability,
            PlaybackProtocolError::InvalidState(_)
            | PlaybackProtocolError::Credit(_)
            | PlaybackProtocolError::Presentation(_) => ErrorCode::InvalidState,
            PlaybackProtocolError::Wire(_)
            | PlaybackProtocolError::MmcWire(_)
            | PlaybackProtocolError::Allocation => ErrorCode::Malformed,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn missing_anchor() -> Result<super::super::PresentationClock, PlaybackProtocolError> {
            Err(PlaybackProtocolError::Presentation(
                PresentationError::MissingAudioAnchor,
            ))
        }

        #[test]
        fn video_fallback_paces_from_first_frame_without_audio_anchor() {
            let mut fallback = VideoClockFallback::default();
            let first = select_video_clock(&mut fallback, missing_anchor(), 7, 90_000, 1_000)
                .expect("missing audio anchor should select video fallback");
            assert_eq!(
                first,
                super::super::PresentationClock {
                    epoch: 7,
                    pts_90khz: 90_000,
                    monotonic_ns: 1_000,
                }
            );

            let later = select_video_clock(&mut fallback, missing_anchor(), 7, 93_003, 4_000)
                .expect("later video should retain the bounded fallback anchor");
            assert_eq!(later, first);
        }

        #[test]
        fn audio_clock_handoff_releases_and_rebases_fallback() {
            let mut fallback = VideoClockFallback::default();
            select_video_clock(&mut fallback, missing_anchor(), 7, 90_000, 1_000).unwrap();
            let audio = super::super::PresentationClock {
                epoch: 7,
                pts_90khz: 91_800,
                monotonic_ns: 21_000_000,
            };
            assert_eq!(
                select_video_clock(&mut fallback, Ok(audio), 7, 93_003, 22_000_000),
                Ok(audio)
            );

            let next = select_video_clock(&mut fallback, missing_anchor(), 8, 180_000, 30_000_000)
                .expect("a later epoch should establish a fresh fallback");
            assert_eq!(
                next,
                super::super::PresentationClock {
                    epoch: 8,
                    pts_90khz: 180_000,
                    monotonic_ns: 30_000_000,
                }
            );
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux_runtime::{PlaybackRunError, run_linux_session};

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_companion_protocol::{
        ColourMatrix, FrameHeader, PixelFormat, SampleFormat, VideoRange, encode_audio_data,
        encode_mmc_data,
    };

    fn frame(kind: FrameKind, flags: u16, id: u32, payload: &[u8]) -> Frame<'_> {
        Frame {
            header: FrameHeader {
                kind,
                flags,
                id,
                payload_len: u32::try_from(payload.len()).unwrap(),
            },
            payload,
        }
    }

    fn active_session() -> PlaybackSession {
        let mut session = PlaybackSession::new();
        assert_eq!(
            session.accept(frame(
                FrameKind::Hello,
                FLAG_END,
                0,
                &Capabilities::M3.encode()
            )),
            Ok(SessionAction::Hello(Capabilities::M3))
        );
        session
    }

    #[test]
    fn audio_consumes_and_returns_exact_sample_frame_credit() {
        let mut session = active_session();
        let config = AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        };
        assert_eq!(
            session.accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &config.encode())),
            Ok(SessionAction::AudioConfig(config))
        );
        assert_eq!(
            session.initial_audio_credit().unwrap().units,
            Capabilities::M3.audio_credit_frames
        );
        let mut payload = [0_u8; 32];
        encode_audio_data(1, 0, 0, 2, &[0; 8], &mut payload).unwrap();
        assert!(matches!(
            session.accept(frame(FrameKind::AudioData, FLAG_END, 1, &payload)),
            Ok(SessionAction::AudioData(AudioData { frames: 2, .. }))
        ));
        assert_eq!(
            session.release_audio(2),
            Ok(Credit {
                stream: CreditStream::Audio,
                epoch: 1,
                units: 2
            })
        );
        assert!(matches!(
            session.release_audio(1),
            Err(PlaybackProtocolError::Credit(
                CreditError::OverReleased { .. }
            ))
        ));
    }

    #[test]
    fn video_is_not_yielded_until_contiguous_final_chunk() {
        let mut session = active_session();
        let config = VideoConfig {
            epoch: 2,
            width: 2,
            height: 2,
            pixel_format: PixelFormat::Yuv420Planar,
            range: VideoRange::Limited,
            matrix: ColourMatrix::Bt601,
            frame_rate_num: 25,
            frame_rate_den: 1,
            display_aspect_num: 4,
            display_aspect_den: 3,
        };
        session
            .accept(frame(FrameKind::VideoConfig, FLAG_END, 0, &config.encode()))
            .unwrap();
        let metadata = VideoFrame {
            epoch: 2,
            pts_90khz: 9_000,
            duration_90khz: 3_600,
            data_len: 6,
            picture_flags: 0,
        };
        assert_eq!(
            session.accept(frame(FrameKind::VideoFrame, 0, 1, &metadata.encode())),
            Ok(SessionAction::None)
        );
        let mut first = [0_u8; 7];
        encode_mmc_data(0, &[1, 2, 3], &mut first).unwrap();
        assert_eq!(
            session.accept(frame(FrameKind::VideoData, 0, 1, &first)),
            Ok(SessionAction::None)
        );
        let mut second = [0_u8; 7];
        encode_mmc_data(3, &[4, 5, 6], &mut second).unwrap();
        assert_eq!(
            session.accept(frame(FrameKind::VideoData, FLAG_END, 1, &second)),
            Ok(SessionAction::VideoReady {
                frame: metadata,
                pixels: vec![1, 2, 3, 4, 5, 6]
            })
        );
    }

    #[test]
    fn handshake_and_epoch_order_are_strict() {
        let mut session = PlaybackSession::new();
        assert!(matches!(
            session.accept(frame(FrameKind::EndStream, FLAG_END, 0, &[0; 8])),
            Err(PlaybackProtocolError::InvalidState(_))
        ));
        let mut session = active_session();
        let config = AudioConfig {
            epoch: 3,
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        };
        session
            .accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &config.encode()))
            .unwrap();
        assert!(matches!(
            session.accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &config.encode())),
            Err(PlaybackProtocolError::InvalidState(_))
        ));
    }
}
