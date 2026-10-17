//! Validated state machine for the multiplexed companion session.
use dvd_p4_companion_protocol::PayloadCodec;
use dvd_p4_companion_protocol::overlay::OverlayRect;
use dvd_p4_playback::captions::CaptionScreens;

use std::{
    error::Error,
    fmt,
    time::{Duration, Instant},
};

use dvd_p4_companion_protocol::{
    AudioConfig, AudioData, Capabilities, ChapterSelection, Clock, Credit, CreditStream, EndStream,
    ErrorCode, FLAG_END, Frame, FrameHeader, FrameKind, HEADER_LEN, MAGIC, MenuState, MmcWireError,
    NavAction, NavInput, ProtocolError, SelectionResult, VideoConfig, VideoFrame, WireMmcRequest,
    decode_audio_data, decode_error, decode_mmc_data,
};
use dvd_p4_mmc::DataDirection;
use dvd_p4_player_core::presentation::{
    AudioSelection, AudioSelectionResult, CaptionChannel, OverlayState, PauseState, PlayerCommand,
    SeekPosition, SubtitleSelection, SubtitleSelectionResult,
};
use dvd_p4_player_core::{
    AudioTimeline, CreditError, CreditWindow, PresentationClock, PresentationError,
};

/// Proxy receive storage: fewer than 1.5 seconds at 24 pictures/s and
/// 1.5 seconds of PCM at 48 kHz (0.75 seconds at 96 kHz).
pub const PROXY_CAPABILITIES: Capabilities = Capabilities {
    audio_credit_frames: 72_000,
    video_credit_frames: 35,
    ..Capabilities::M3
};

/// Host-window input resolved against acknowledged proxy playback state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProxyControl {
    Direct(PlayerCommand),
    Nav(NavAction),
    TogglePause,
    SeekBySeconds(i64),
    ChapterBy(i8),
    FirstChapter,
    RestartChapter,
    NextAudio,
    NextSubtitle,
}

impl From<PlayerCommand> for ProxyControl {
    fn from(command: PlayerCommand) -> Self {
        Self::Direct(command)
    }
}

/// Fatal framing or session-state failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaybackProtocolError {
    /// A frame or payload was malformed.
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

impl PlaybackProtocolError {
    /// Reports whether this failure is the signature of an isolated link byte
    /// drop rather than a genuine fault. Framing (`Wire`) and continuity
    /// (`InvalidState`) failures are realignable; a peer error, capability
    /// mismatch, allocation failure, or clock/credit fault is not.
    const fn is_recoverable_drop(&self) -> bool {
        matches!(self, Self::Wire(_) | Self::InvalidState(_))
    }
}

/// Mid-session frame kinds that begin a new logical unit, so realigning onto
/// one lets the session resume. Continuation chunks (`MmcData`, `VideoData`)
/// and handshake or host-originated kinds are skipped.
const fn is_resync_target(kind: FrameKind) -> bool {
    matches!(
        kind,
        FrameKind::MmcRequest
            | FrameKind::AudioConfig
            | FrameKind::AudioData
            | FrameKind::AudioEnd
            | FrameKind::VideoConfig
            | FrameKind::VideoFrame
            | FrameKind::EndStream
            | FrameKind::Error
    )
}

/// Scans `bytes` from `from` for the first offset whose 16 header bytes decode
/// and satisfy `accept`. A magic sequence embedded in payload bytes fails the
/// header decode and is skipped; a magic without a whole header yet returns
/// `None` so the caller can carry the tail to the next read.
fn scan_frame_header(
    bytes: &[u8],
    from: usize,
    accept: impl Fn(&FrameHeader) -> bool,
) -> Option<usize> {
    let mut cursor = from;
    while let Some(found) = bytes
        .get(cursor..)?
        .windows(MAGIC.len())
        .position(|window| window == MAGIC)
    {
        let start = cursor + found;
        let header: [u8; HEADER_LEN] = bytes.get(start..start + HEADER_LEN)?.try_into().ok()?;
        match FrameHeader::decode(&header) {
            Ok(header) if accept(&header) => return Some(start),
            _ => cursor = start + 1,
        }
    }
    None
}

/// Locates the next mid-session frame boundary at or after `from`.
fn scan_next_frame(bytes: &[u8], from: usize) -> Option<usize> {
    scan_frame_header(bytes, from, |header| is_resync_target(header.kind))
}

/// A handful of isolated drops are tolerated; more than this many resyncs
/// inside `RESYNC_STORM_WINDOW` is a real link fault, not a rare drop.
const RESYNC_STORM_LIMIT: u32 = 8;
const RESYNC_STORM_WINDOW: Duration = Duration::from_secs(2);

/// Sliding-window guard that distinguishes rare isolated resyncs from a drop
/// storm that indicates a real link fault.
#[derive(Clone, Copy, Debug)]
struct ResyncBudget {
    limit: u32,
    window: Duration,
    count: u32,
    window_start: Option<Instant>,
}

impl ResyncBudget {
    const fn new(limit: u32, window: Duration) -> Self {
        Self {
            limit,
            window,
            count: 0,
            window_start: None,
        }
    }

    /// Records one resync and reports whether the count within the trailing
    /// window now exceeds the limit.
    fn record(&mut self, now: Instant) -> bool {
        match self.window_start {
            Some(start) if now.duration_since(start) <= self.window => self.count += 1,
            _ => {
                self.window_start = Some(now);
                self.count = 1;
            }
        }
        self.count > self.limit
    }
}

/// Complete semantic action yielded by one accepted wire frame.
#[derive(Debug, Eq, PartialEq)]
pub enum SessionAction<'a> {
    /// No external operation is ready yet.
    None,
    /// The handshake completed and the host should return its capabilities.
    Hello(Capabilities),
    /// An acknowledged chapter request or initial route.
    Selection {
        id: u32,
        result: SelectionResult,
    },
    Seek {
        id: u32,
        position: SeekPosition,
    },
    SubtitleSelection {
        id: u32,
        result: SubtitleSelectionResult,
    },
    AudioSelection {
        id: u32,
        result: AudioSelectionResult,
    },
    Overlay {
        id: u32,
        state: OverlayState,
    },
    Pause {
        id: u32,
        state: PauseState,
    },
    /// A complete MMC request and optional outbound data phase is ready.
    MmcReady {
        /// Nonzero request identifier.
        id: u32,
        /// Validated request metadata.
        request: WireMmcRequest,
        /// Complete data-to-drive phase, empty for other directions.
        data: Vec<u8>,
    },
    /// The P4 is holding an indefinite menu still for user input.
    MenuState(MenuState),
    MenuOverlay {
        epoch: u32,
        pixels: Vec<u8>,
        forced: bool,
    },
    /// Configure or replace the audio sink for an epoch.
    AudioConfig(AudioConfig),
    SilentConfig(u32),
    /// Start draining the declared final PCM samples.
    AudioEnd(u64),
    /// Submit one complete canonical PCM packet.
    AudioData(AudioData<'a>),
    /// Configure or replace the video sink for an epoch.
    VideoConfig(VideoConfig),
    /// Submit one completely assembled visible YUV420 frame.
    VideoReady {
        frame: VideoFrame,
        pixels: Vec<u8>,
        captions: Option<CaptionScreens>,
        overlay: Vec<u8>,
    },
    /// Return the credit of pictures the peer sent but a link drop destroyed
    /// before this frame, so the peer's window matches the receiver's.
    LostCredit(Credit),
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
    config: AudioConfig,
    timeline: AudioTimeline,
    credit: CreditWindow,
    last_id: u32,
}

#[derive(Debug)]
struct VideoState {
    config: VideoConfig,
    overlay_reuse_enabled: bool,
    credit: CreditWindow,
    last_id: u32,
    /// Highest picture identifier whose peer credit spend the receiver has
    /// matched, by consuming it or by refunding it after a drop.
    accounted_id: u32,
    pending: Option<PendingVideo>,
    overlay_reference: Option<(u32, OverlayRect, Vec<u8>)>,
    overlay_refresh_outstanding: bool,
    overlay_refresh_pending: bool,
    discarded_id: Option<u32>,
}

impl VideoState {
    fn request_overlay_refresh(&mut self) {
        if self.overlay_reuse_enabled && !self.overlay_refresh_outstanding {
            self.overlay_refresh_outstanding = true;
            self.overlay_refresh_pending = true;
        }
    }
}

fn decode_video_captions(bytes: &[u8]) -> Result<Option<CaptionScreens>, PlaybackProtocolError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let mut screens = Vec::new();
    screens
        .try_reserve_exact(4)
        .map_err(|_| PlaybackProtocolError::Allocation)?;
    screens.resize_with(4, || [dvd_p4_cea608::Cell::EMPTY; 480]);
    dvd_p4_companion_protocol::captions::decode(bytes, &mut screens)?;
    Ok(Some(
        screens
            .into_boxed_slice()
            .try_into()
            .map_err(|_| PlaybackProtocolError::Allocation)?,
    ))
}

#[derive(Debug)]
struct PendingVideo {
    rectangle: Option<OverlayRect>,
    overlay: Vec<u8>,
    overlay_len: usize,
    captions: Option<CaptionScreens>,
    id: u32,
    frame: VideoFrame,
    pixels: Vec<u8>,
    discard: bool,
}

#[derive(Debug)]
struct PendingMenuOverlay {
    epoch: u32,
    rectangle: OverlayRect,
    forced: bool,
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
    audio_epoch: Option<u32>,
    video: Option<VideoState>,
    mmc: Option<MmcState>,
    host_capabilities: Capabilities,
    selection: Option<SelectionResult>,
    pending_selection: Option<(u32, ChapterSelection)>,
    pending_pause: Option<(u32, PauseState)>,
    pending_overlay: Option<(u32, OverlayState)>,
    overlay_state: Option<OverlayState>,
    pending_audio: Option<(u32, u16, u32)>,
    pending_subtitle: Option<(u32, u16, u32)>,
    subtitle_selection: Option<SubtitleSelectionResult>,
    pending_seek: Option<(u32, u32)>,
    audio_selection: Option<AudioSelectionResult>,
    menu_state: Option<MenuState>,
    pending_menu_overlay: Option<PendingMenuOverlay>,
    discard_menu_overlay: bool,
    overlay_reuse: bool,
    next_control_id: u32,
    video_handoff: dvd_p4_player_core::video_clock::Handoff,
    first_video_pts: Option<u64>,
    last_video_release: Option<std::time::Instant>,
}

impl Default for PlaybackSession {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaybackSession {
    /// Creates a session awaiting a HELLO that answers with the
    /// complete M3 capabilities.
    #[must_use]
    pub const fn new() -> Self {
        Self::announcing(Capabilities::M3)
    }

    /// Creates a session that answers HELLO with `capabilities`.
    #[must_use]
    pub const fn announcing(capabilities: Capabilities) -> Self {
        Self {
            phase: Phase::AwaitHello,
            audio: None,
            audio_epoch: None,
            video: None,
            mmc: None,
            host_capabilities: capabilities,
            selection: None,
            pending_selection: None,
            pending_pause: None,
            pending_overlay: None,
            overlay_state: None,
            pending_audio: None,
            pending_subtitle: None,
            subtitle_selection: None,
            pending_seek: None,
            audio_selection: None,
            menu_state: None,
            pending_menu_overlay: None,
            discard_menu_overlay: false,
            overlay_reuse: false,
            next_control_id: 1,
            video_handoff: dvd_p4_player_core::video_clock::Handoff::new(),
            first_video_pts: None,
            last_video_release: None,
        }
    }

    /// The capabilities this session answers HELLO with.
    #[must_use]
    pub const fn host_capabilities(&self) -> Capabilities {
        self.host_capabilities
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
        if self.pending_menu_overlay.is_some() && frame.header.kind != FrameKind::MenuOverlay {
            return Err(PlaybackProtocolError::InvalidState(
                "menu overlay chunk interrupted",
            ));
        }

        match frame.header.kind {
            FrameKind::Hello | FrameKind::Capabilities => Err(PlaybackProtocolError::InvalidState(
                "handshake message after HELLO",
            )),
            FrameKind::SelectChapter
            | FrameKind::SetPaused
            | FrameKind::SelectAudio
            | FrameKind::Seek
            | FrameKind::SetOverlayState
            | FrameKind::SelectSubtitle
            | FrameKind::NavInput
            | FrameKind::OverlayRefresh => Err(PlaybackProtocolError::InvalidState(
                "host received control command",
            )),
            FrameKind::SelectionResult => self.accept_selection(frame),
            FrameKind::MenuState => self.accept_menu_state(frame),
            FrameKind::MenuOverlay => self.accept_menu_overlay(frame),
            FrameKind::SeekResult => self.accept_seek(frame),
            FrameKind::SubtitleSelectionResult => self.accept_subtitle_selection(frame),
            FrameKind::PauseState => self.accept_pause(frame),
            FrameKind::OverlayState => self.accept_overlay(frame),
            FrameKind::AudioSelectionResult => self.accept_audio_selection(frame),
            FrameKind::MmcRequest => self.accept_mmc_request(frame),
            FrameKind::MmcData => self.accept_mmc_data(frame),
            FrameKind::MmcComplete => Err(PlaybackProtocolError::InvalidState(
                "host received MMC completion",
            )),
            FrameKind::AudioConfig => self.accept_audio_config(frame),
            FrameKind::AudioData => self.accept_audio_data(frame),
            FrameKind::AudioEnd => self.accept_audio_end(frame),
            FrameKind::VideoConfig => self.accept_video_config(frame),
            FrameKind::VideoFrame => self.accept_video_frame(frame),
            FrameKind::VideoData => self.accept_video_data(frame),
            FrameKind::OverlayData => self.accept_overlay_data(frame),
            FrameKind::OverlayReuse => self.accept_overlay_reuse(frame),
            FrameKind::Credit | FrameKind::Clock | FrameKind::VideoClock => Err(
                PlaybackProtocolError::InvalidState("host received receiver telemetry"),
            ),
            FrameKind::EndStream => self.accept_end(frame),
            FrameKind::Error => self.accept_peer_error(frame),
        }
    }

    /// Registers one semantic navigator input.
    /// # Errors
    /// Rejects an unavailable menu session, invalid button, or exhausted ID.
    pub fn request_nav_input(
        &mut self,
        action: NavAction,
    ) -> Result<(u32, NavInput), PlaybackProtocolError> {
        let valid = match action {
            NavAction::Select(button) => (1..=36).contains(&button),
            NavAction::Numeric(number) => (1..=291).contains(&number),
            NavAction::Point { x, y, .. } => self
                .video
                .as_ref()
                .is_some_and(|video| x < video.config.width && y < video.config.height),
            _ => true,
        };
        if self.host_capabilities.features & dvd_p4_companion_protocol::features::MENU_INPUT == 0
            || self.video.is_none()
            || self.phase != Phase::Active
            || !valid
            || (action != NavAction::RootMenu && !self.menu_state.is_some_and(|state| state.menu))
        {
            return Err(PlaybackProtocolError::InvalidState(
                "navigation input is not ready",
            ));
        }
        let id = self.next_control_id;
        self.next_control_id = id
            .checked_add(1)
            .ok_or(PlaybackProtocolError::InvalidState(
                "menu request ID overflow",
            ))?;
        let input = NavInput {
            epoch: self
                .video_epoch()
                .ok_or(PlaybackProtocolError::InvalidState("video epoch absent"))?,
            action,
        };
        Ok((id, input))
    }

    fn accept_menu_state(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        require_fixed(&frame, FrameKind::MenuState, MenuState::LEN)?;
        let state = MenuState::decode(frame.payload)?;
        if self.host_capabilities.features & dvd_p4_companion_protocol::features::MENU_INPUT == 0
            || self.video_epoch() != Some(state.epoch)
        {
            return Err(PlaybackProtocolError::InvalidState("invalid menu state"));
        }
        self.menu_state = Some(state);
        Ok(SessionAction::MenuState(state))
    }

    #[allow(clippy::too_many_lines)]
    fn accept_menu_overlay(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        let bytes = frame.payload;
        if self.discard_menu_overlay {
            if frame.header.flags == FLAG_END {
                self.discard_menu_overlay = false;
            }
            return Ok(SessionAction::None);
        }
        if self.host_capabilities.features & dvd_p4_companion_protocol::features::MENU_INPUT == 0
            || bytes.len() < 20
            || frame.header.id != 0
            || bytes[17..20] != [0; 3]
            || bytes[16] > 1
        {
            return Err(PlaybackProtocolError::InvalidState("menu overlay header"));
        }
        let epoch = u32::from_le_bytes(bytes[..4].try_into().expect("four bytes"));
        if !self
            .menu_state
            .is_some_and(|state| state.menu && state.epoch == epoch)
        {
            return Err(PlaybackProtocolError::InvalidState(
                "menu overlay outside menu",
            ));
        }
        let video = self
            .video
            .as_ref()
            .ok_or(PlaybackProtocolError::InvalidState(
                "menu overlay before video",
            ))?;
        if video.config.epoch != epoch || video.pending.is_some() {
            return Err(PlaybackProtocolError::InvalidState(
                "menu overlay epoch or picture",
            ));
        }
        let rectangle = if bytes[4..12] == [0; 8] {
            None
        } else {
            let rectangle = OverlayRect::decode(&bytes[4..12])?;
            if !rectangle.fits(video.config.width, video.config.height) {
                return Err(PlaybackProtocolError::InvalidState(
                    "menu overlay rectangle",
                ));
            }
            Some(rectangle)
        };
        let offset = u32::from_le_bytes(bytes[12..16].try_into().expect("four bytes")) as usize;
        let forced = bytes[16] != 0;
        if rectangle.is_none() {
            if offset != 0
                || bytes.len() != 20
                || frame.header.flags != FLAG_END
                || self.pending_menu_overlay.is_some()
                || forced
            {
                return Err(PlaybackProtocolError::InvalidState("empty menu overlay"));
            }
            return Ok(SessionAction::MenuOverlay {
                epoch,
                pixels: Vec::new(),
                forced: false,
            });
        }
        let rectangle = rectangle.expect("nonempty rectangle");
        if offset == 0 {
            if self.pending_menu_overlay.is_some() {
                return Err(PlaybackProtocolError::InvalidState(
                    "menu overlay already pending",
                ));
            }
            let mut pixels = Vec::new();
            pixels
                .try_reserve_exact(rectangle.byte_len())
                .map_err(|_| PlaybackProtocolError::Allocation)?;
            self.pending_menu_overlay = Some(PendingMenuOverlay {
                epoch,
                rectangle,
                forced,
                pixels,
            });
        }
        let pending =
            self.pending_menu_overlay
                .as_mut()
                .ok_or(PlaybackProtocolError::InvalidState(
                    "menu overlay continuation",
                ))?;
        let data = &bytes[20..];
        if pending.epoch != epoch
            || pending.rectangle != rectangle
            || pending.forced != forced
            || offset != pending.pixels.len()
            || data.is_empty()
            || data.len() > rectangle.byte_len().saturating_sub(offset)
        {
            return Err(PlaybackProtocolError::InvalidState("menu overlay chunk"));
        }
        let complete = offset + data.len() == rectangle.byte_len();
        if complete != (frame.header.flags == FLAG_END) {
            return Err(PlaybackProtocolError::InvalidState("menu overlay END"));
        }
        pending.pixels.extend_from_slice(data);
        if !complete {
            return Ok(SessionAction::None);
        }
        let pending = self.pending_menu_overlay.take().expect("complete overlay");
        let stride = usize::from(video.config.width) * 4;
        let mut canvas = Vec::new();
        canvas
            .try_reserve_exact(stride * usize::from(video.config.height))
            .map_err(|_| PlaybackProtocolError::Allocation)?;
        canvas.resize(stride * usize::from(video.config.height), 0);
        for (row, pixels) in pending
            .pixels
            .chunks_exact(usize::from(rectangle.width) * 4)
            .enumerate()
        {
            let at = (usize::from(rectangle.y) + row) * stride + usize::from(rectangle.x) * 4;
            canvas[at..at + pixels.len()].copy_from_slice(pixels);
        }
        Ok(SessionAction::MenuOverlay {
            epoch,
            pixels: canvas,
            forced,
        })
    }

    /// Registers one chapter command after the initial route is ready.
    /// # Errors
    /// Rejects a busy session or exhausted request identifiers.
    pub fn request_chapter(
        &mut self,
        selection: ChapterSelection,
    ) -> Result<u32, PlaybackProtocolError> {
        if self.selection.is_none()
            || self.pending_selection.is_some()
            || self.pending_pause.is_some()
            || self.pending_overlay.is_some()
            || self.pending_audio.is_some()
            || self.pending_seek.is_some()
            || self.pending_subtitle.is_some()
            || self.phase != Phase::Active
        {
            return Err(PlaybackProtocolError::InvalidState(
                "chapter control is not ready",
            ));
        }
        ChapterSelection::decode(&selection.encode())?;
        let id = self.next_control_id;
        self.next_control_id = id
            .checked_add(1)
            .ok_or(PlaybackProtocolError::InvalidState(
                "chapter request ID overflow",
            ))?;
        self.pending_selection = Some((id, selection));
        Ok(id)
    }

    /// Registers an absolute seek against the active epoch.
    /// # Errors
    /// Rejects commands while another control is pending or output is not ready.
    pub fn request_seek(
        &mut self,
        tick_720khz: u64,
    ) -> Result<(u32, SeekPosition), PlaybackProtocolError> {
        let selection = self
            .selection
            .ok_or(PlaybackProtocolError::InvalidState("seek before selection"))?;
        // Use the same control serialization and identifier allocation as chapter input.
        let id = self.request_chapter(selection.selection)?;
        self.pending_selection = None;
        self.pending_seek = Some((id, selection.epoch));
        Ok((
            id,
            SeekPosition {
                epoch: selection.epoch,
                tick_720khz,
            },
        ))
    }

    fn accept_seek(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::SeekResult)?;
        let position = SeekPosition::decode(frame.payload)?;
        let (id, previous_epoch) = self
            .pending_seek
            .ok_or(PlaybackProtocolError::InvalidState(
                "unsolicited seek result",
            ))?;
        if frame.header.id != id
            || position.epoch <= previous_epoch
            || self.audio_epoch != Some(position.epoch)
            || self.video.as_ref().map(|video| video.config.epoch) != Some(position.epoch)
            || self
                .selection
                .is_none_or(|selection| selection.epoch != position.epoch)
        {
            return Err(PlaybackProtocolError::InvalidState(
                "seek result does not match configured restart",
            ));
        }
        self.pending_seek = None;
        Ok(SessionAction::Seek { id, position })
    }

    /// Registers a pause command against the active output epoch.
    /// # Errors
    /// Rejects commands before configuration or while another control is pending.
    pub fn request_pause(
        &mut self,
        paused: bool,
    ) -> Result<(u32, PauseState), PlaybackProtocolError> {
        if self.phase != Phase::Active
            || self.pending_selection.is_some()
            || self.pending_pause.is_some()
            || self.pending_overlay.is_some()
            || self.pending_audio.is_some()
            || self.pending_seek.is_some()
            || self.pending_subtitle.is_some()
        {
            return Err(PlaybackProtocolError::InvalidState(
                "pause control is not ready",
            ));
        }
        let epoch = self
            .selection
            .ok_or(PlaybackProtocolError::InvalidState(
                "pause before selection",
            ))?
            .epoch;
        let id = self.next_control_id;
        self.next_control_id = id
            .checked_add(1)
            .ok_or(PlaybackProtocolError::InvalidState("control ID overflow"))?;
        let state = PauseState { epoch, paused };
        self.pending_pause = Some((id, state));
        Ok((id, state))
    }

    /// Requests presentation preferences while preserving the other preference.
    /// # Errors
    /// Rejects requests before the initial state or while another command is pending.
    pub fn request_overlay(
        &mut self,
        captions: Option<CaptionChannel>,
        subtitles: Option<bool>,
    ) -> Result<(u32, OverlayState), PlaybackProtocolError> {
        if self.phase != Phase::Active
            || self.pending_selection.is_some()
            || self.pending_pause.is_some()
            || self.pending_overlay.is_some()
            || self.pending_audio.is_some()
            || self.pending_seek.is_some()
            || self.pending_subtitle.is_some()
        {
            return Err(PlaybackProtocolError::InvalidState(
                "overlay control is not ready",
            ));
        }
        let mut state = self
            .overlay_state
            .ok_or(PlaybackProtocolError::InvalidState(
                "overlay state is absent",
            ))?;
        if self
            .selection
            .is_none_or(|selection| selection.epoch != state.epoch)
        {
            return Err(PlaybackProtocolError::InvalidState(
                "overlay epoch is not ready",
            ));
        }
        if let Some(channel) = captions {
            state.captions = channel;
        }
        if let Some(enabled) = subtitles {
            state.subtitles = enabled;
        }
        let id = self.next_control_id;
        self.next_control_id = id
            .checked_add(1)
            .ok_or(PlaybackProtocolError::InvalidState("control ID overflow"))?;
        self.pending_overlay = Some((id, state));
        Ok((id, state))
    }

    fn accept_overlay(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::OverlayState)?;
        let state = OverlayState::decode(frame.payload)?;
        if self
            .selection
            .is_none_or(|selection| selection.epoch != state.epoch)
        {
            return Err(PlaybackProtocolError::InvalidState(
                "overlay state epoch mismatch",
            ));
        }
        if frame.header.id != 0 {
            if self.pending_overlay != Some((frame.header.id, state)) {
                return Err(PlaybackProtocolError::InvalidState(
                    "unsolicited overlay result",
                ));
            }
            self.pending_overlay = None;
        } else if self.pending_overlay.is_some() {
            return Err(PlaybackProtocolError::InvalidState(
                "overlay announcement while pending",
            ));
        }
        self.overlay_state = Some(state);
        Ok(SessionAction::Overlay {
            id: frame.header.id,
            state,
        })
    }

    fn accept_pause(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::PauseState)?;
        let state = PauseState::decode(frame.payload)?;
        if self
            .selection
            .is_none_or(|selection| selection.epoch != state.epoch)
        {
            return Err(PlaybackProtocolError::InvalidState(
                "pause state epoch mismatch",
            ));
        }
        if frame.header.id != 0 {
            if self.pending_pause != Some((frame.header.id, state)) {
                return Err(PlaybackProtocolError::InvalidState(
                    "unsolicited pause result",
                ));
            }
            self.pending_pause = None;
        }
        Ok(SessionAction::Pause {
            id: frame.header.id,
            state,
        })
    }

    /// Registers an audio-track request for the active title.
    /// # Errors
    /// Rejects a busy session or a request before initial audio state.
    pub fn request_audio(
        &mut self,
        selection: AudioSelection,
    ) -> Result<u32, PlaybackProtocolError> {
        if self.phase != Phase::Active
            || self.pending_selection.is_some()
            || self.pending_pause.is_some()
            || self.pending_overlay.is_some()
            || self.pending_audio.is_some()
            || self.pending_seek.is_some()
            || self.pending_subtitle.is_some()
        {
            return Err(PlaybackProtocolError::InvalidState(
                "audio control not ready",
            ));
        }
        let previous = self
            .audio_selection
            .ok_or(PlaybackProtocolError::InvalidState(
                "audio selection before ready",
            ))?;
        let id = self.next_control_id;
        self.next_control_id = id
            .checked_add(1)
            .ok_or(PlaybackProtocolError::InvalidState("control ID overflow"))?;
        self.pending_audio = Some((id, selection.track, previous.epoch));
        Ok(id)
    }
    fn accept_audio_selection(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::AudioSelectionResult)?;
        let result = AudioSelectionResult::decode(frame.payload)?;
        if self.selection.is_none_or(|s| s.epoch != result.epoch) {
            return Err(PlaybackProtocolError::InvalidState(
                "audio result epoch mismatch",
            ));
        }
        if frame.header.id != 0 {
            let (id, track, epoch) =
                self.pending_audio
                    .ok_or(PlaybackProtocolError::InvalidState(
                        "unsolicited audio result",
                    ))?;
            if id != frame.header.id
                || (result.applied && (result.track != track || result.epoch <= epoch))
                || (!result.applied
                    && self.audio_selection.is_none_or(|old| {
                        old.track != result.track
                            || old.epoch != result.epoch
                            || old.available != result.available
                    }))
            {
                return Err(PlaybackProtocolError::InvalidState(
                    "audio result does not match request",
                ));
            }
            self.pending_audio = None;
        }
        self.audio_selection = Some(result);
        Ok(SessionAction::AudioSelection {
            id: frame.header.id,
            result,
        })
    }

    /// Registers an subtitle-track request for the active title.
    /// # Errors
    /// Rejects a busy session or a request before initial subtitle state.
    pub fn request_subtitle(
        &mut self,
        selection: SubtitleSelection,
    ) -> Result<u32, PlaybackProtocolError> {
        if self.phase != Phase::Active
            || self.pending_selection.is_some()
            || self.pending_pause.is_some()
            || self.pending_overlay.is_some()
            || self.pending_audio.is_some()
            || self.pending_seek.is_some()
            || self.pending_subtitle.is_some()
        {
            return Err(PlaybackProtocolError::InvalidState(
                "subtitle control not ready",
            ));
        }
        SubtitleSelection::decode(&selection.encode())?;
        let previous = self
            .subtitle_selection
            .ok_or(PlaybackProtocolError::InvalidState(
                "subtitle selection before ready",
            ))?;
        let id = self.next_control_id;
        self.next_control_id = id
            .checked_add(1)
            .ok_or(PlaybackProtocolError::InvalidState("control ID overflow"))?;
        self.pending_subtitle = Some((id, selection.track, previous.epoch));
        Ok(id)
    }
    fn accept_subtitle_selection(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::SubtitleSelectionResult)?;
        let result = SubtitleSelectionResult::decode(frame.payload)?;
        if self.selection.is_none_or(|s| s.epoch != result.epoch) {
            return Err(PlaybackProtocolError::InvalidState(
                "subtitle result epoch mismatch",
            ));
        }
        if frame.header.id != 0 {
            let (id, track, epoch) =
                self.pending_subtitle
                    .ok_or(PlaybackProtocolError::InvalidState(
                        "unsolicited subtitle result",
                    ))?;
            if id != frame.header.id
                || (result.applied && (result.track != track || result.epoch <= epoch))
                || (!result.applied
                    && self.subtitle_selection.is_none_or(|old| {
                        old.track != result.track
                            || old.epoch != result.epoch
                            || old.available != result.available
                    }))
            {
                return Err(PlaybackProtocolError::InvalidState(
                    "subtitle result does not match request",
                ));
            }
            self.pending_subtitle = None;
        }
        self.subtitle_selection = Some(result);
        Ok(SessionAction::SubtitleSelection {
            id: frame.header.id,
            result,
        })
    }

    fn accept_selection(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::SelectionResult)?;
        let result = SelectionResult::decode(frame.payload)?;
        if result.chapters == 0
            && self.host_capabilities.features & dvd_p4_companion_protocol::features::FIRST_PLAY
                == 0
        {
            return Err(PlaybackProtocolError::InvalidState(
                "menu route without first-play negotiation",
            ));
        }
        if self.audio_epoch != Some(result.epoch)
            || self.video.as_ref().map(|video| video.config.epoch) != Some(result.epoch)
        {
            return Err(PlaybackProtocolError::InvalidState(
                "selection epoch does not match A/V",
            ));
        }
        if frame.header.id != 0 {
            let (id, selected) =
                self.pending_selection
                    .ok_or(PlaybackProtocolError::InvalidState(
                        "unsolicited chapter result",
                    ))?;
            if id != frame.header.id || (result.applied && selected != result.selection) {
                return Err(PlaybackProtocolError::InvalidState(
                    "chapter result does not match request",
                ));
            }
            if result.applied && self.selection.is_none_or(|old| result.epoch <= old.epoch) {
                return Err(PlaybackProtocolError::InvalidState(
                    "chapter result did not advance epoch",
                ));
            }
            if !result.applied
                && self.selection.is_none_or(|old| {
                    old.selection != result.selection || old.epoch != result.epoch
                })
            {
                return Err(PlaybackProtocolError::InvalidState(
                    "rejection changed playback selection",
                ));
            }
            self.pending_selection = None;
        } else {
            let expected = self
                .selection
                .map_or(self.host_capabilities.selection, |old| old.selection);
            if !result.applied || result.selection != expected {
                return Err(PlaybackProtocolError::InvalidState(
                    "unsolicited selection change",
                ));
            }
        }
        self.selection = Some(result);
        Ok(SessionAction::Selection {
            id: frame.header.id,
            result,
        })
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
        if frames != 0 {
            self.last_video_release = Some(std::time::Instant::now());
        }
        Ok(Credit {
            stream: CreditStream::Video,
            epoch: video.config.epoch,
            units: frames,
        })
    }

    /// Abandons the picture and MMC transfer left half-received by a link byte
    /// drop, keeping the audio timeline and every stream epoch intact.
    ///
    /// Returns the one-frame video credit to hand back when a picture was in
    /// flight, so the receiver window and the peer both regain that slot. The
    /// abandoned picture never advanced `last_id`, so the next `VideoFrame`
    /// identifier is still strictly greater and will be accepted.
    pub fn recover_after_drop(&mut self) -> Option<Credit> {
        if self.pending_menu_overlay.take().is_some() {
            self.discard_menu_overlay = true;
        }
        if matches!(self.mmc, Some(MmcState::Receiving { .. })) {
            self.mmc = None;
        }
        let video = self.video.as_mut()?;
        let pending = video.pending.take()?;
        video.discarded_id = Some(pending.id);
        video.overlay_reference = None;
        video.request_overlay_refresh();
        video.credit.release(1).ok()?;
        Some(Credit {
            stream: CreditStream::Video,
            epoch: video.config.epoch,
            units: 1,
        })
    }

    /// Returns one request for a full overlay in the current video epoch.
    pub fn take_overlay_refresh_request(&mut self) -> Option<u32> {
        let video = self.video.as_mut()?;
        if !video.overlay_refresh_pending {
            return None;
        }
        video.overlay_refresh_pending = false;
        Some(video.config.epoch)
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

    /// Reports whether the peer owes this session a frame: the session is
    /// live and the P4 is not waiting on local I/O or queued output.
    #[must_use]
    pub fn expects_peer_frames(&self) -> bool {
        self.phase != Phase::Ended
            && !self.menu_state.is_some_and(|state| state.waiting)
            && !matches!(self.mmc, Some(MmcState::Executing { .. }))
            && self.video.as_ref().is_none_or(|video| {
                video.credit.capacity() - video.credit.available()
                    <= u32::from(video.pending.is_some())
            })
            && self
                .audio
                .as_ref()
                .is_none_or(|audio| audio.credit.available() == audio.credit.capacity())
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
        self.overlay_reuse = self.host_capabilities.features
            & capabilities.features
            & dvd_p4_companion_protocol::features::OVERLAY_REUSE
            != 0;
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
        let setup = dvd_p4_companion_protocol::AudioSetup::decode(frame.payload)?;
        require_new_epoch(self.audio_epoch, setup.epoch())?;
        self.audio_epoch = Some(setup.epoch());
        self.video_handoff = dvd_p4_player_core::video_clock::Handoff::new();
        self.first_video_pts = None;
        self.last_video_release = None;
        let dvd_p4_companion_protocol::AudioSetup::Pcm(config) = setup else {
            self.audio = None;
            return Ok(SessionAction::SilentConfig(setup.epoch()));
        };
        self.audio = Some(AudioState {
            config,
            timeline: AudioTimeline::new(config),
            credit: CreditWindow::new(self.host_capabilities.audio_credit_frames),
            last_id: 0,
        });
        Ok(SessionAction::AudioConfig(config))
    }

    fn accept_audio_end(
        &mut self,
        frame: Frame<'_>,
    ) -> Result<SessionAction<'static>, PlaybackProtocolError> {
        use dvd_p4_companion_protocol::AudioEnd;
        require_fixed(&frame, FrameKind::AudioEnd, AudioEnd::LEN)?;
        let end = AudioEnd::decode(frame.payload)?;
        self.audio
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "audio end without PCM configuration",
            ))?
            .timeline
            .finish_audio_at(end)?;
        Ok(SessionAction::AudioEnd(end.end_sample))
    }

    fn audio_is_drained(&self) -> bool {
        self.audio
            .as_ref()
            .is_some_and(|audio| audio.timeline.is_finished_and_drained())
    }

    // Let normal audio prefill build its reserve. Start a short reserve only
    // when video credit prevents the P4 from reaching more audio packets.
    fn video_credit_exhausted(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(|video| video.credit.available() == 0)
    }

    fn has_pending_video(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(|video| video.credit.available() < video.credit.capacity())
    }

    #[cfg(test)]
    fn observe_presentation_clock(
        &mut self,
        clock: Clock,
        paused_ns: u64,
    ) -> Result<PresentationClock, PlaybackProtocolError> {
        self.observe_presentation_reference(clock, paused_ns)
            .map(|reference| reference.position)
    }

    fn observe_presentation_reference(
        &mut self,
        clock: Clock,
        paused_ns: u64,
    ) -> Result<crate::presentation_clock::AudioPresentationReference, PlaybackProtocolError> {
        use dvd_p4_player_core::video_clock::{AudioState as ProgressAudio, Input};
        // The P4 frame pool can block before all host credits are used.
        let video_waiting = self.has_pending_video();
        let audio = self
            .audio
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "clock before audio configuration",
            ))?;
        let audio_pts = match audio.timeline.observe_presentation_clock(clock, paused_ns) {
            Ok(position) => Some(position.pts_90khz),
            Err(PresentationError::MissingAudioAnchor) => None,
            Err(error) => return Err(error.into()),
        };
        let position = self
            .video_handoff
            .observe(Input {
                now: std::time::Duration::from_nanos(clock.monotonic_ns.saturating_sub(paused_ns)),
                audio_pts,
                video_pts: self.first_video_pts,
                audio_empty: clock.queued_frames == 0,
                video_blocked: video_waiting || audio_pts.is_none(),
                audio: if audio.timeline.is_finished_and_drained() {
                    ProgressAudio::Ended
                } else {
                    ProgressAudio::Running
                },
            })
            .ok_or(PresentationError::MissingAudioAnchor)?;
        Ok(crate::presentation_clock::AudioPresentationReference {
            position: PresentationClock {
                epoch: clock.epoch,
                pts_90khz: position.pts,
                monotonic_ns: clock.monotonic_ns,
            },
            audio_pts,
            rendered_frames: clock.rendered_frames,
            paused_ns,
            video_clock: position.video_clock,
            last_pts: position.pts,
        })
    }

    fn accept_audio_data<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_end(&frame, FrameKind::AudioData)?;
        let audio = self
            .audio
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "audio data before configuration",
            ))?;
        let packet = decode_audio_data(audio.config, frame.payload)?;
        if frame.header.id <= audio.last_id {
            eprintln!(
                "audio continuity fault previous_id={} received_id={} epoch={} \
                 first_sample={} frames={} timeline={:?}",
                audio.last_id,
                frame.header.id,
                packet.epoch,
                packet.first_sample,
                packet.frames,
                audio.timeline,
            );
        }
        require_next_id(audio.last_id, frame.header.id)?;
        let missing = audio.timeline.accept_audio(&packet)?;
        let requested = u32::try_from(missing)
            .ok()
            .and_then(|missing| missing.checked_add(packet.frames))
            .ok_or(CreditError::Exceeded {
                requested: u32::MAX,
                available: audio.credit.available(),
            })?;
        audio.credit.consume(requested)?;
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
        self.video_handoff = dvd_p4_player_core::video_clock::Handoff::new();
        self.first_video_pts = None;
        self.last_video_release = None;
        self.video = Some(VideoState {
            config,
            overlay_reuse_enabled: self.overlay_reuse,
            credit: CreditWindow::new(u32::from(self.host_capabilities.video_credit_frames)),
            last_id: 0,
            accounted_id: 0,
            pending: None,
            overlay_reference: None,
            overlay_refresh_outstanding: false,
            overlay_refresh_pending: false,
            discarded_id: None,
        });
        self.menu_state = None;
        self.pending_menu_overlay = None;
        self.discard_menu_overlay = false;
        Ok(SessionAction::VideoConfig(config))
    }

    // Keep frame validation and its credit rollback in one transaction.
    #[allow(clippy::too_many_lines)]
    fn accept_video_frame<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        require_flags(&frame, FrameKind::VideoFrame, 0)?;
        let prefix = frame
            .payload
            .get(..VideoFrame::LEN)
            .ok_or(ProtocolError::InvalidValue("video metadata length"))?;
        let metadata = VideoFrame::decode(prefix)?;
        let rectangle = if metadata.picture_flags & VideoFrame::HAS_DVD_OVERLAY != 0 {
            Some(OverlayRect::decode(
                frame
                    .payload
                    .get(VideoFrame::LEN..VideoFrame::LEN + OverlayRect::LEN)
                    .ok_or(ProtocolError::InvalidValue("overlay rectangle length"))?,
            )?)
        } else {
            None
        };
        let prefix_len = VideoFrame::LEN + rectangle.map_or(0, |_| OverlayRect::LEN);
        let captions = decode_video_captions(&frame.payload[prefix_len..])?;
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
        let lost = frame
            .header
            .id
            .checked_sub(video.accounted_id)
            .and_then(|gap| gap.checked_sub(1))
            .ok_or(PlaybackProtocolError::InvalidState(
                "video frame identifier was already accounted",
            ))?;
        if lost >= video.credit.available() {
            return Err(CreditError::Exceeded {
                requested: lost.saturating_add(1),
                available: video.credit.available(),
            }
            .into());
        }
        if lost != 0 {
            video.overlay_reference = None;
            video.request_overlay_refresh();
        }
        video.credit.consume(1)?;
        let length =
            usize::try_from(metadata.data_len).map_err(|_| PlaybackProtocolError::Allocation)?;
        let mut pixels = Vec::new();
        if pixels.try_reserve_exact(length).is_err() {
            video.credit.release(1)?;
            return Err(PlaybackProtocolError::Allocation);
        }
        if rectangle.is_some_and(|r| !r.fits(video.config.width, video.config.height)) {
            video.credit.release(1)?;
            return Err(ProtocolError::InvalidValue("overlay rectangle bounds").into());
        }
        let overlay_len = rectangle.map_or(0, OverlayRect::byte_len);
        let mut overlay = Vec::new();
        if overlay.try_reserve_exact(overlay_len).is_err() {
            video.credit.release(1)?;
            return Err(PlaybackProtocolError::Allocation);
        }
        video.pending = Some(PendingVideo {
            rectangle,
            overlay,
            overlay_len,
            captions,
            id: frame.header.id,
            frame: metadata,
            pixels,
            discard: false,
        });
        video.discarded_id = None;
        video.accounted_id = frame.header.id;
        if lost == 0 {
            return Ok(SessionAction::None);
        }
        Ok(SessionAction::LostCredit(Credit {
            stream: CreditStream::Video,
            epoch: video.config.epoch,
            units: lost,
        }))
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
        if video.pending.is_none() && video.discarded_id == Some(frame.header.id) {
            return Ok(SessionAction::None);
        }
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
        if !complete || pending.overlay_len != 0 {
            return Ok(SessionAction::None);
        }
        Self::take_ready_video(video)
    }

    fn take_ready_video<'a>(
        video: &mut VideoState,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        let Some(pending) = video.pending.take() else {
            return Err(PlaybackProtocolError::InvalidState("lost video frame"));
        };
        if pending.discard {
            video.last_id = pending.id;
            video.overlay_reference = None;
            video.request_overlay_refresh();
            video.credit.release(1)?;
            return Ok(SessionAction::LostCredit(Credit {
                stream: CreditStream::Video,
                epoch: video.config.epoch,
                units: 1,
            }));
        }
        if video.overlay_reuse_enabled {
            video.overlay_reference = if let Some(rectangle) = pending.rectangle {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(pending.overlay.len())
                    .map_err(|_| PlaybackProtocolError::Allocation)?;
                bytes.extend_from_slice(&pending.overlay);
                Some((pending.id, rectangle, bytes))
            } else {
                None
            };
        }
        if pending.rectangle.is_none() {
            video.overlay_refresh_outstanding = false;
            video.overlay_refresh_pending = false;
        }
        let overlay = if let Some(rectangle) = pending.rectangle {
            let stride = usize::from(video.config.width) * 4;
            let length = stride * usize::from(video.config.height);
            let mut canvas = Vec::new();
            canvas
                .try_reserve_exact(length)
                .map_err(|_| PlaybackProtocolError::Allocation)?;
            canvas.resize(length, 0);
            for (row, pixels) in pending
                .overlay
                .chunks_exact(usize::from(rectangle.width) * 4)
                .enumerate()
            {
                let offset =
                    (usize::from(rectangle.y) + row) * stride + usize::from(rectangle.x) * 4;
                canvas[offset..offset + pixels.len()].copy_from_slice(pixels);
            }
            canvas
        } else {
            pending.overlay
        };
        video.last_id = pending.id;
        Ok(SessionAction::VideoReady {
            frame: pending.frame,
            pixels: pending.pixels,
            captions: pending.captions,
            overlay,
        })
    }

    fn accept_overlay_data<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        let chunk = decode_mmc_data(frame.payload)?;
        let video = self
            .video
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "overlay before configuration",
            ))?;
        if video.pending.is_none() && video.discarded_id == Some(frame.header.id) {
            return Ok(SessionAction::None);
        }
        let pending = video
            .pending
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState("overlay without frame"))?;
        if pending.overlay_len == 0
            || pending.pixels.len() != pending.frame.data_len as usize
            || pending.id != frame.header.id
            || usize::try_from(chunk.offset).ok() != Some(pending.overlay.len())
        {
            return Err(PlaybackProtocolError::InvalidState(
                "overlay identifier, order, or offset",
            ));
        }
        if chunk.data.is_empty() || chunk.data.len() > pending.overlay_len - pending.overlay.len() {
            return Err(PlaybackProtocolError::InvalidState("overlay chunk length"));
        }
        let complete = pending.overlay.len() + chunk.data.len() == pending.overlay_len;
        if (frame.header.flags == FLAG_END) != complete {
            return Err(PlaybackProtocolError::InvalidState(
                "overlay END does not mark final byte",
            ));
        }
        pending.overlay.extend_from_slice(chunk.data);
        if !complete {
            return Ok(SessionAction::None);
        }
        video.overlay_refresh_outstanding = false;
        video.overlay_refresh_pending = false;
        Self::take_ready_video(video)
    }

    fn accept_overlay_reuse<'a>(
        &mut self,
        frame: Frame<'a>,
    ) -> Result<SessionAction<'a>, PlaybackProtocolError> {
        if !self.overlay_reuse || frame.header.flags != FLAG_END || frame.payload.len() != 4 {
            return Err(PlaybackProtocolError::InvalidState(
                "unnegotiated or malformed overlay reuse",
            ));
        }
        let base_id = u32::from_le_bytes(frame.payload.try_into().expect("four bytes"));
        let video = self
            .video
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "overlay reuse before configuration",
            ))?;
        if video.pending.is_none() && video.discarded_id == Some(frame.header.id) {
            return Ok(SessionAction::None);
        }
        let pending = video
            .pending
            .as_mut()
            .ok_or(PlaybackProtocolError::InvalidState(
                "overlay reuse without frame",
            ))?;
        if pending.pixels.len() != pending.frame.data_len as usize
            || pending.overlay_len == 0
            || !pending.overlay.is_empty()
            || pending.id != frame.header.id
        {
            return Err(PlaybackProtocolError::InvalidState(
                "overlay reuse identifier or order",
            ));
        }
        let Some((id, rectangle, bytes)) = video.overlay_reference.as_ref() else {
            pending.discard = true;
            return Self::take_ready_video(video);
        };
        if *id != base_id
            || pending.rectangle != Some(*rectangle)
            || bytes.len() != pending.overlay_len
        {
            pending.discard = true;
            return Self::take_ready_video(video);
        }
        pending.overlay.extend_from_slice(bytes);
        Self::take_ready_video(video)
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
        if self.pending_menu_overlay.is_some() {
            return Err(PlaybackProtocolError::InvalidState(
                "end stream during menu overlay",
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
            .audio_epoch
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

mod runtime {
    use dvd_p4_companion_protocol::PayloadCodec;
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex, PoisonError, mpsc},
        thread,
        time::{Duration, Instant},
    };

    use dvd_p4_companion_protocol::{
        DecodeStatus, FrameDecoder, FrameHeader, HEADER_LEN, MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES,
        encode_error, encode_mmc_completion, encode_mmc_data,
    };
    use dvd_p4_mmc::{MAX_SENSE_LEN, MmcCompletion, MmcRequest, MmcTransport};
    use dvd_p4_player_core::{PresentationPolicy, VideoDecision};

    use super::{
        Capabilities, Credit, DataDirection, Error, ErrorCode, FLAG_END, FrameKind, NavAction,
        PlaybackProtocolError, PlaybackSession, PlayerCommand, PresentationClock,
        PresentationError, ProtocolError, ProxyControl, SessionAction, fmt,
    };
    use crate::{
        audio::{AudioSink, AudioSinkError, CpalAudioSink},
        drive::{DriveSpec, DriveTransport},
        link::{Link, LinkSpec},
        video::{VideoCommand, VideoFeedback},
    };

    const LINK_READ_TIMEOUT: Duration = Duration::from_millis(10);
    /// Stale bytes tolerated before the first frame of a session; an abandoned
    /// session leaves at most the P4's in-flight endpoint buffer behind.
    const MAX_PREAMBLE_BYTES: usize = 64 * 1024;
    /// Bytes walked while realigning after a drop. The scan cannot stop on a
    /// `VideoData` chunk, so it must span the rest of one picture (608 KiB at
    /// 720x576 4:2:0) plus a read chunk before the next `VideoFrame` header.
    const MAX_RESYNC_BYTES: usize = 1024 * 1024;
    const CLOCK_INTERVAL: Duration = Duration::from_millis(50);
    const CONFIGURE_TIMEOUT: Duration = Duration::from_secs(5);
    const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);
    const LINK_READ_CHUNK_BYTES: usize = 64 * 1024;
    const LINK_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
    /// Longest the P4 may send nothing while it owes the session a frame.
    const PEER_SILENCE_LIMIT: Duration = Duration::from_secs(10);
    /// Longest the presentation clock may stay paused on an empty audio queue.
    const AUDIO_STALL_LIMIT: Duration = Duration::from_secs(15);
    const LINK_DIAGNOSTICS_INTERVAL: Duration = Duration::from_secs(5);

    use dvd_p4_player_core::video_clock::SilentVideoClock as VideoClockFallback;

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
        /// Peer input violated the protocol.
        Protocol(PlaybackProtocolError),
        /// CPAL configuration or queue submission failed.
        Audio(AudioSinkError),
        /// SCSI execution failed.
        Scsi(String),
        /// Video event loop failed or disconnected.
        Video(String),
        /// The user closed the video window.
        Closed,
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
                Self::Closed => formatter.write_str("video window closed"),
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
                Self::Closed
                | Self::Scsi(_)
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
        fn spawn(link: &Arc<Link>) -> Self {
            let (frames, queue) = mpsc::channel::<Vec<u8>>();
            let failure = Arc::new(Mutex::new(None));
            let worker_failure = Arc::clone(&failure);
            let worker_link = Arc::clone(link);
            let worker = thread::spawn(move || {
                let mut sink: &Link = &worker_link;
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

    /// Sole reader for the link byte stream.
    struct LinkReader {
        link: Arc<Link>,
    }

    impl LinkReader {
        fn spawn(link: Arc<Link>) -> Self {
            Self { link }
        }

        fn receive(&self, timeout: Duration) -> Result<Option<Vec<u8>>, PlaybackRunError> {
            let mut bytes = vec![0_u8; LINK_READ_CHUNK_BYTES];
            match self.link.read_with_usb_timeout(&mut bytes, timeout) {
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
    }

    /// Runs a complete playback link session while the caller owns the main-thread
    /// Winit presentation loop.
    ///
    /// Dedicated reader and writer threads drain both link directions while
    /// the calling worker owns protocol and playback state.
    ///
    /// # Errors
    ///
    /// Returns on link, protocol, SCSI, audio, video, worker, or timeout
    /// failure. A best-effort ERROR is sent before protocol teardown.
    #[allow(clippy::too_many_arguments)]
    pub fn run_session(
        link: &LinkSpec,
        drive: &DriveSpec,
        start: dvd_p4_player_core::presentation::PlaybackStart,
        first_play: bool,
        output: crate::audio::OutputPreference,
        controls: &mpsc::Receiver<ProxyControl>,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        let result = run_session_on_link(
            link,
            drive,
            start,
            first_play,
            output,
            controls,
            video_commands,
            video_feedback,
        );
        if result.is_err() {
            let _ = video_commands.send(VideoCommand::End { drain: false });
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn run_session_on_link(
        link: &LinkSpec,
        drive: &DriveSpec,
        start: dvd_p4_player_core::presentation::PlaybackStart,
        first_play: bool,
        output: crate::audio::OutputPreference,
        controls: &mpsc::Receiver<ProxyControl>,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        let link = Arc::new(Link::open(link, LINK_READ_TIMEOUT, LINK_WRITE_TIMEOUT)?);
        eprintln!("link {}", link.description());
        let reader = LinkReader::spawn(Arc::clone(&link));
        let writer = LinkWriter::spawn(&link);
        let surround_formats = CpalAudioSink::surround_formats(output);
        eprintln!("audio capability surround_formats=0x{surround_formats:02x}");
        let capabilities = Capabilities {
            selection: start.selection,
            audio_track: start.audio.track,
            surround_formats,
            features: Capabilities::M3.features
                | dvd_p4_companion_protocol::features::OVERLAY_REUSE
                | if first_play {
                    dvd_p4_companion_protocol::features::FIRST_PLAY
                        | dvd_p4_companion_protocol::features::MENU_INPUT
                } else {
                    0
                },
            ..super::PROXY_CAPABILITIES
        };
        let result = run_session_inner(
            &reader,
            &writer,
            drive,
            capabilities,
            output,
            controls,
            video_commands,
            video_feedback,
        );
        drop(reader);
        let flushed = writer.finish();
        result.and(flushed)
    }

    /// Length of the longest block, up to one bulk transfer, that the bytes
    /// before a framing failure repeat verbatim. A duplicated inbound
    /// transfer shows here as its own length.
    fn duplicate_period(before: &[u8]) -> Option<usize> {
        (64..=2048)
            .rev()
            .filter(|&period| before.len() >= 2 * period)
            .find(|&period| {
                let end = before.len();
                before[end - period..] == before[end - 2 * period..end - period]
            })
    }

    /// Backpressure and throughput seen over one diagnostics interval.
    #[derive(Debug, Default)]
    struct StageTiming {
        rx_bytes: u64,
        loop_max: Duration,
        video_send_max: Duration,
        late_on_arrival: u64,
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn run_session_inner(
        reader: &LinkReader,
        writer: &LinkWriter,
        drive: &DriveSpec,
        capabilities: Capabilities,
        output: crate::audio::OutputPreference,
        controls: &mpsc::Receiver<ProxyControl>,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
    ) -> Result<(), PlaybackRunError> {
        let drive = drive
            .open()
            .map_err(|error| PlaybackRunError::Scsi(error.to_string()))?;
        eprintln!("drive {}", drive.description());
        let (scsi_jobs, job_receiver) = mpsc::sync_channel::<ScsiJob>(1);
        let (result_sender, scsi_results) = mpsc::sync_channel::<ScsiResult>(1);
        thread::spawn(move || scsi_worker(drive, job_receiver, result_sender));

        let mut session = PlaybackSession::announcing(capabilities);
        let mut audio: Option<Arc<CpalAudioSink>> = None;
        let silent_clock = Arc::new(crate::presentation_clock::HostVideoClock::new());
        let mut scratch = vec![0_u8; MAX_FRAME_PAYLOAD as usize];
        let mut decoder = FrameDecoder::new(&mut scratch);
        let mut fallback_video_clock = VideoClockFallback::default();
        let mut recent_link_bytes = RecentLinkBytes::default();
        let mut last_link_frame = None;
        let mut next_clock = Instant::now() + CLOCK_INTERVAL;
        let mut next_audio_diagnostics = Instant::now() + Duration::from_secs(5);
        let mut next_link_diagnostics = Instant::now() + LINK_DIAGNOSTICS_INTERVAL;
        let mut preamble = Some(Vec::new());
        let mut resync_budget =
            super::ResyncBudget::new(super::RESYNC_STORM_LIMIT, super::RESYNC_STORM_WINDOW);
        let mut total_resyncs: u64 = 0;
        let mut total_bytes_skipped: u64 = 0;
        let mut total_frames: u64 = 0;
        let mut resync_carry: Vec<u8> = Vec::new();
        let mut first_resync_header_pending: Option<u64> = None;
        let mut last_peer_frame = Instant::now();
        let mut timing = StageTiming::default();
        let mut total_link_bytes: u64 = 0;
        let mut loop_started = Instant::now();

        loop {
            timing.loop_max = timing.loop_max.max(loop_started.elapsed());
            loop_started = Instant::now();
            poll_scsi(writer, &mut session, &scsi_results)?;
            if session.selection.is_some()
                && session.pending_selection.is_none()
                && session.pending_pause.is_none()
                && session.pending_overlay.is_none()
                && session.overlay_state.is_some_and(|state| {
                    session
                        .selection
                        .is_some_and(|selection| selection.epoch == state.epoch)
                })
                && session.pending_audio.is_none()
                && session.pending_seek.is_none()
                && session.pending_subtitle.is_none()
                && session.subtitle_selection.is_some()
                && session.audio_selection.is_some()
                && let Ok(input) = controls.try_recv()
            {
                let input = if let ProxyControl::Nav(action) = input {
                    if session.menu_state.is_some_and(|state| state.menu)
                        || action == NavAction::RootMenu
                    {
                        if let Ok((id, nav)) = session.request_nav_input(action) {
                            send_payload(writer, FrameKind::NavInput, FLAG_END, id, &nav.encode())?;
                        }
                        continue;
                    }
                    match action {
                        NavAction::Left => ProxyControl::ChapterBy(-1),
                        NavAction::Right => ProxyControl::ChapterBy(1),
                        _ => continue,
                    }
                } else {
                    input
                };
                let command = resolve_proxy_control(
                    input,
                    &mut session,
                    audio.as_deref(),
                    &silent_clock,
                    &mut fallback_video_clock,
                )?;
                if let Some(command) = command {
                    match command {
                        PlayerCommand::Chapter(selection) => {
                            let id = session.request_chapter(selection)?;
                            send_payload(
                                writer,
                                FrameKind::SelectChapter,
                                FLAG_END,
                                id,
                                &selection.encode(),
                            )?;
                            eprintln!(
                                "chapter request id={id} title={} chapter={}",
                                selection.title, selection.chapter
                            );
                        }
                        PlayerCommand::Seek(tick) => {
                            let (id, position) = session.request_seek(tick)?;
                            send_payload(
                                writer,
                                FrameKind::Seek,
                                FLAG_END,
                                id,
                                &position.encode(),
                            )?;
                        }
                        PlayerCommand::Audio(selection) => {
                            send_output_clock(
                                writer,
                                &mut session,
                                audio.as_deref(),
                                &mut fallback_video_clock,
                                &silent_clock,
                            )?;
                            let id = session.request_audio(selection)?;
                            send_payload(
                                writer,
                                FrameKind::SelectAudio,
                                FLAG_END,
                                id,
                                &selection.encode(),
                            )?;
                        }
                        PlayerCommand::Subtitle(selection) => {
                            send_output_clock(
                                writer,
                                &mut session,
                                audio.as_deref(),
                                &mut fallback_video_clock,
                                &silent_clock,
                            )?;
                            let id = session.request_subtitle(selection)?;
                            send_payload(
                                writer,
                                FrameKind::SelectSubtitle,
                                FLAG_END,
                                id,
                                &selection.encode(),
                            )?;
                        }
                        PlayerCommand::Subtitles(enabled) => {
                            let (id, state) = session.request_overlay(None, Some(enabled))?;
                            send_payload(
                                writer,
                                FrameKind::SetOverlayState,
                                FLAG_END,
                                id,
                                &state.encode(),
                            )?;
                        }
                        PlayerCommand::Captions(channel) => {
                            let (id, state) = session.request_overlay(Some(channel), None)?;
                            send_payload(
                                writer,
                                FrameKind::SetOverlayState,
                                FLAG_END,
                                id,
                                &state.encode(),
                            )?;
                        }
                        PlayerCommand::Pause(paused) => {
                            let (id, state) = session.request_pause(paused)?;
                            send_payload(
                                writer,
                                FrameKind::SetPaused,
                                FLAG_END,
                                id,
                                &state.encode(),
                            )?;
                        }
                    }
                }
            }
            poll_audio(
                writer,
                &mut session,
                audio.as_deref(),
                &mut next_clock,
                &mut next_audio_diagnostics,
                &mut fallback_video_clock,
                &silent_clock,
            )?;
            poll_video(writer, &mut session, video_feedback)?;
            if Instant::now() >= next_link_diagnostics {
                eprintln!(
                    "link frames={total_frames} resyncs={total_resyncs} bytes_skipped={total_bytes_skipped} \
                     rx_kb={} loop_max_ms={} video_send_max_ms={} late_on_arrival={}",
                    timing.rx_bytes / 1024,
                    timing.loop_max.as_millis(),
                    timing.video_send_max.as_millis(),
                    timing.late_on_arrival,
                );
                timing = StageTiming::default();
                next_link_diagnostics = Instant::now() + LINK_DIAGNOSTICS_INTERVAL;
            }

            // The P4 can be waiting for this command's completion instead of
            // sending more link data. Check the result without a full idle wait.
            let read_timeout = if matches!(session.mmc, Some(super::MmcState::Executing { .. })) {
                Duration::from_millis(1)
            } else {
                LINK_READ_TIMEOUT
            };
            let Some(mut input) = reader.receive(read_timeout)? else {
                if !session.expects_peer_frames()
                    || output_is_paused(audio.as_deref(), &silent_clock)
                {
                    last_peer_frame = Instant::now();
                } else if last_peer_frame.elapsed() >= PEER_SILENCE_LIMIT {
                    send_error_frame(writer, 0, ErrorCode::Timeout, "peer silent")?;
                    return Err(PlaybackRunError::Timeout("P4 link frames"));
                }
                continue;
            };
            last_peer_frame = Instant::now();
            timing.rx_bytes += input.len() as u64;
            total_link_bytes += input.len() as u64;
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
            if !resync_carry.is_empty() {
                let mut combined = std::mem::take(&mut resync_carry);
                combined.extend_from_slice(&input[..count]);
                input = combined;
                count = input.len();
                if let Some(fault_offset) = first_resync_header_pending
                    && let Some(start) = super::scan_frame_header(&input, 0, |_| true)
                {
                    let absolute = total_link_bytes.saturating_sub(count as u64) + start as u64;
                    let header = FrameHeader::decode(
                        input[start..start + HEADER_LEN]
                            .try_into()
                            .expect("scan found a complete header"),
                    )
                    .expect("scan found a valid header");
                    eprintln!(
                        "link first_decodable_header rx_offset={absolute} delta_from_fault={} header={header:?}",
                        absolute.saturating_sub(fault_offset)
                    );
                    first_resync_header_pending = None;
                }
                let Some(start) = super::scan_next_frame(&input, 0) else {
                    if input.len() > MAX_RESYNC_BYTES {
                        send_error_frame(writer, 0, ErrorCode::Malformed, "resync overflow")?;
                        return Err(PlaybackProtocolError::InvalidState(
                            "no frame within the resync window",
                        )
                        .into());
                    }
                    resync_carry = input;
                    continue;
                };
                total_bytes_skipped += start as u64;
                offset = start;
            }
            while offset < count {
                let chunk_start = offset;
                let progress = decoder.push(&input[offset..count]);
                offset += progress.consumed;
                recent_link_bytes.observe(&input[chunk_start..offset]);
                // A drop is realigned after this match ends, so the borrow of
                // `decoder` held by the `DecodeStatus` scrutinee is released
                // before `perform_resync` needs `&mut decoder`.
                let mut drop_at: Option<(usize, DropReason)> = None;
                match progress.status {
                    DecodeStatus::NeedInput => continue,
                    DecodeStatus::Error(error) => {
                        drop_at = Some((chunk_start, DropReason::Framing(error)));
                    }
                    DecodeStatus::Frame(frame) => {
                        total_frames += 1;
                        let prefix_len = frame.payload.len().min(8);
                        let mut payload_prefix = [0; 8];
                        payload_prefix[..prefix_len].copy_from_slice(&frame.payload[..prefix_len]);
                        last_link_frame = Some((frame.header, payload_prefix, prefix_len));
                        match session.accept(frame) {
                            Ok(action) => {
                                let ended = handle_action(
                                    writer,
                                    &mut session,
                                    action,
                                    &mut audio,
                                    &silent_clock,
                                    &scsi_jobs,
                                    video_commands,
                                    video_feedback,
                                    &mut fallback_video_clock,
                                    &mut timing,
                                    output,
                                )?;
                                if ended {
                                    drain_session(
                                        writer,
                                        &mut session,
                                        audio.as_deref(),
                                        video_commands,
                                        video_feedback,
                                    )?;
                                    eprintln!(
                                        "link session ended frames={total_frames} resyncs={total_resyncs} bytes_skipped={total_bytes_skipped}"
                                    );
                                    return Ok(());
                                }
                            }
                            Err(error) if error.is_recoverable_drop() => {
                                drop_at = Some((offset, DropReason::Continuity(error)));
                            }
                            Err(error) => {
                                eprintln!(
                                    "rejected frame kind={:?} id={} flags=0x{:04x} payload_len={} error={error}",
                                    frame.header.kind,
                                    frame.header.id,
                                    frame.header.flags,
                                    frame.header.payload_len,
                                );
                                let code = protocol_error_code(&error);
                                send_error_frame(
                                    writer,
                                    frame.header.id,
                                    code,
                                    "invalid v3 session",
                                )?;
                                return Err(error.into());
                            }
                        }
                    }
                }
                if let Some((scan_from, reason)) = drop_at {
                    match perform_resync(
                        &mut decoder,
                        &mut session,
                        writer,
                        &input[..count],
                        scan_from,
                        &mut resync_budget,
                        &mut total_resyncs,
                        &mut total_bytes_skipped,
                        &mut resync_carry,
                        &mut first_resync_header_pending,
                        &recent_link_bytes,
                        reason.as_debug(),
                        last_link_frame,
                        total_link_bytes.saturating_sub(count as u64),
                    )? {
                        Some(start) => offset = start,
                        None => break,
                    }
                }
            }
        }
    }

    /// The two shapes of an isolated link byte drop, carried out of the decode
    /// match so realignment can borrow the decoder mutably.
    enum DropReason {
        Framing(ProtocolError),
        Continuity(PlaybackProtocolError),
    }

    impl DropReason {
        fn as_debug(&self) -> &dyn fmt::Debug {
            match self {
                Self::Framing(error) => error,
                Self::Continuity(error) => error,
            }
        }
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn handle_action(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        action: SessionAction<'_>,
        audio: &mut Option<Arc<CpalAudioSink>>,
        silent_clock: &Arc<crate::presentation_clock::HostVideoClock>,
        scsi_jobs: &mpsc::SyncSender<ScsiJob>,
        video_commands: &mpsc::SyncSender<VideoCommand>,
        video_feedback: &mpsc::Receiver<VideoFeedback>,
        fallback_video_clock: &mut VideoClockFallback,
        timing: &mut StageTiming,
        output: crate::audio::OutputPreference,
    ) -> Result<bool, PlaybackRunError> {
        if let Some(epoch) = session.take_overlay_refresh_request() {
            send_overlay_refresh(writer, epoch)?;
        }
        match action {
            SessionAction::None => {}
            SessionAction::MenuState(state) => {
                eprintln!(
                    "menu state: {} buttons, selected {}, waiting={}, unsupported={}",
                    state.count, state.selected, state.waiting, state.unsupported
                );
                video_commands
                    .send(VideoCommand::UnsupportedNotice(state.unsupported))
                    .map_err(|_| PlaybackRunError::WorkerStopped)?;
            }
            SessionAction::MenuOverlay {
                epoch,
                pixels,
                forced,
            } => {
                video_commands
                    .send(VideoCommand::MenuOverlay {
                        epoch,
                        pixels,
                        forced,
                    })
                    .map_err(|_| PlaybackRunError::WorkerStopped)?;
            }
            SessionAction::Seek { id, position } => eprintln!(
                "seek result id={id} epoch={} tick_720khz={}",
                position.epoch, position.tick_720khz
            ),
            SessionAction::SubtitleSelection { id, result } => eprintln!(
                "subtitle result id={id} applied={} epoch={} track={} available=0x{:08x}",
                result.applied, result.epoch, result.track, result.available
            ),
            SessionAction::AudioSelection { id, result } => eprintln!(
                "audio result id={id} applied={} epoch={} track={} available=0x{:02x}",
                result.applied, result.epoch, result.track, result.available
            ),
            SessionAction::Overlay { id, state } => {
                video_commands
                    .send(VideoCommand::Captions(state.captions))
                    .map_err(|_| PlaybackRunError::WorkerStopped)?;
                video_commands
                    .send(VideoCommand::Subtitles(state.subtitles))
                    .map_err(|_| PlaybackRunError::WorkerStopped)?;
                eprintln!(
                    "overlay result id={id} epoch={} captions={} subtitles={}",
                    state.epoch,
                    state.captions.number(),
                    state.subtitles
                );
            }
            SessionAction::Pause { id, state } => {
                silent_clock.set_paused(state.paused);
                if let Some(sink) = audio.as_ref() {
                    sink.set_paused(state.paused)?;
                }
                eprintln!(
                    "pause result id={id} epoch={} paused={}",
                    state.epoch, state.paused
                );
            }
            SessionAction::Selection { id, result } => eprintln!(
                "chapter result id={id} applied={} epoch={} title={} chapter={} chapters={}",
                result.applied,
                result.epoch,
                result.selection.title,
                result.selection.chapter,
                result.chapters
            ),
            SessionAction::Hello(capabilities) => {
                let navigation_features = dvd_p4_companion_protocol::features::FIRST_PLAY
                    | dvd_p4_companion_protocol::features::MENU_INPUT;
                let required = session.host_capabilities().features & navigation_features;
                if capabilities.features & required != required {
                    return Err(PlaybackProtocolError::UnsupportedCapabilities.into());
                }
                send_payload(
                    writer,
                    FrameKind::Capabilities,
                    FLAG_END,
                    0,
                    &session.host_capabilities().encode(),
                )?;
            }
            SessionAction::MmcReady { id, request, data } => scsi_jobs
                .send(ScsiJob {
                    id,
                    request: request.request,
                    data,
                })
                .map_err(|_| PlaybackRunError::WorkerStopped)?,
            SessionAction::SilentConfig(epoch) => {
                video_commands
                    .send(VideoCommand::Flush(epoch))
                    .map_err(|_| PlaybackRunError::WorkerStopped)?;
                wait_video_flush(epoch, video_feedback)?;
                if let Some(sink) = audio.take() {
                    sink.reset();
                }
                fallback_video_clock.reset();
            }
            SessionAction::AudioConfig(config) => {
                fallback_video_clock.reset();
                video_commands
                    .send(VideoCommand::Flush(config.epoch))
                    .map_err(|_| PlaybackRunError::WorkerStopped)?;
                wait_video_flush(config.epoch, video_feedback)?;
                if audio
                    .as_ref()
                    .is_some_and(|sink| sink.matches_format(config))
                {
                    audio
                        .as_ref()
                        .expect("matching audio sink")
                        .start_epoch(config)?;
                } else {
                    let paused = audio.as_ref().is_some_and(|sink| sink.is_paused());
                    let sink = Arc::new(CpalAudioSink::open_proxy(
                        config,
                        session.host_capabilities().audio_credit_frames,
                        output,
                    )?);
                    if paused {
                        sink.set_paused(true)?;
                    }
                    eprintln!(
                        "audio device: {} rate={} channels={} format={:?}",
                        sink.device_description(),
                        config.sample_rate,
                        config.channels,
                        config.format,
                    );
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
            SessionAction::AudioEnd(end_sample) => {
                let sink = audio.as_ref().ok_or(PlaybackProtocolError::InvalidState(
                    "audio end without sink",
                ))?;
                sink.finish_at(end_sample);
                sink.play_pending()?;
            }
            SessionAction::AudioData(packet) => {
                let sink = audio.as_ref().ok_or(PlaybackProtocolError::InvalidState(
                    "audio sink missing after configuration",
                ))?;
                sink.enqueue(packet)?;
            }
            SessionAction::LostCredit(credit) => send_credit(writer, credit)?,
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
            SessionAction::VideoReady {
                frame,
                pixels,
                captions,
                overlay,
            } => {
                session.first_video_pts.get_or_insert(frame.pts_90khz);
                if session.video_credit_exhausted()
                    && let Some(sink) = audio.as_ref()
                {
                    sink.play_pending()?;
                }
                let (sink, observation, audio_queue_frames) = if let Some(sink) = audio.as_ref() {
                    let (clock, paused_ns) = sink.clock_with_pause();
                    let observation = select_video_clock(
                        fallback_video_clock,
                        observe_audio_presentation(session, sink, clock, paused_ns),
                        frame.epoch,
                        frame.pts_90khz,
                        clock.monotonic_ns,
                        paused_ns,
                    )?;
                    (
                        Arc::clone(sink) as Arc<dyn dvd_p4_player_core::output::VideoTiming>,
                        observation,
                        Some(clock.queued_frames),
                    )
                } else {
                    let (now, paused) = silent_clock.snapshot();
                    let observation = fallback_video_clock
                        .observe(frame.epoch, frame.pts_90khz, now, paused)
                        .map_err(PlaybackProtocolError::Presentation)?;
                    (
                        Arc::clone(silent_clock)
                            as Arc<dyn dvd_p4_player_core::output::VideoTiming>,
                        observation,
                        None,
                    )
                };
                dispatch_video(
                    video_commands,
                    sink,
                    frame,
                    pixels,
                    captions,
                    overlay,
                    observation,
                    audio_queue_frames,
                    timing,
                )?;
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

    fn observe_audio_presentation(
        session: &mut PlaybackSession,
        sink: &CpalAudioSink,
        clock: dvd_p4_companion_protocol::Clock,
        paused: u64,
    ) -> Result<super::PresentationClock, PlaybackProtocolError> {
        let reference = session.observe_presentation_reference(clock, paused)?;
        sink.publish_presentation_clock(reference);
        Ok(reference.position)
    }

    fn select_video_clock(
        fallback: &mut VideoClockFallback,
        audio_observation: Result<super::PresentationClock, PlaybackProtocolError>,
        frame_epoch: u32,
        frame_pts_90khz: u64,
        monotonic_ns: u64,
        paused_ns: u64,
    ) -> Result<super::PresentationClock, PlaybackProtocolError> {
        match audio_observation {
            Ok(observation) => {
                fallback.reset();
                Ok(observation)
            }
            Err(PlaybackProtocolError::Presentation(PresentationError::MissingAudioAnchor)) => {
                fallback
                    .observe(frame_epoch, frame_pts_90khz, monotonic_ns, paused_ns)
                    .map_err(PlaybackProtocolError::Presentation)
            }
            Err(error) => Err(error),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_video(
        video_commands: &mpsc::SyncSender<VideoCommand>,
        clock: Arc<dyn dvd_p4_player_core::output::VideoTiming>,
        frame: dvd_p4_companion_protocol::VideoFrame,
        pixels: Vec<u8>,
        captions: Option<dvd_p4_playback::captions::CaptionScreens>,
        overlay: Vec<u8>,
        observation: dvd_p4_player_core::PresentationClock,
        audio_queue_frames: Option<u32>,
        timing: &mut StageTiming,
    ) -> Result<(), PlaybackRunError> {
        let target_ns = i128::from(observation.monotonic_ns)
            + (i128::from(frame.pts_90khz) - i128::from(observation.pts_90khz)) * 1_000_000_000
                / 90_000;
        let ready_headroom_us = (!clock.is_paused())
            .then(|| crate::video::signed_headroom_us(target_ns, clock.monotonic_now_ns()));
        let (deadline_ns, drop_after_ns) = match PresentationPolicy::default()
            .decide(frame.epoch, frame.pts_90khz, observation)
            .map_err(PlaybackProtocolError::Presentation)?
        {
            // Route even an already-late frame through the presentation loop
            // so one place owns and reports every presented/dropped outcome.
            VideoDecision::DropLate { .. } => {
                timing.late_on_arrival += 1;
                (None, 0)
            }
            VideoDecision::Present { drop_after_ns } => (None, drop_after_ns),
            VideoDecision::WaitUntil {
                deadline_ns,
                drop_after_ns,
            } => (Some(deadline_ns), drop_after_ns),
        };
        let started = Instant::now();
        let sent = video_commands.send(VideoCommand::Frame {
            overlay,
            captions,
            frame,
            pixels,
            deadline_ns,
            drop_after_ns,
            target_ns,
            ready_headroom_us,
            audio_queue_frames,
            pause_offset_ns: clock.pause_offset_ns(),
            clock,
        });
        timing.video_send_max = timing.video_send_max.max(started.elapsed());
        sent.map_err(|_| PlaybackRunError::WorkerStopped)
    }

    #[allow(clippy::needless_pass_by_value)]
    fn scsi_worker(
        mut drive: DriveTransport,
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
                .map(|completion| {
                    if completion.host_status != 0 {
                        eprintln!(
                            "drive transport fault id={} cdb={:02x?} host_status={:#x}",
                            job.id,
                            job.request.cdb.as_bytes(),
                            completion.host_status
                        );
                    }
                    ScsiDone {
                        id: job.id,
                        request: job.request,
                        data,
                        completion,
                    }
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
                        if valid > done.data.len() {
                            return Err(PlaybackProtocolError::InvalidState(
                                "SCSI result is shorter than valid length",
                            )
                            .into());
                        }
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

    fn resolve_proxy_control(
        input: ProxyControl,
        session: &mut PlaybackSession,
        audio: Option<&CpalAudioSink>,
        silent: &crate::presentation_clock::HostVideoClock,
        fallback: &mut VideoClockFallback,
    ) -> Result<Option<PlayerCommand>, PlaybackRunError> {
        use dvd_p4_player_core::presentation::{
            AudioSelection, ChapterSelection, SubtitleSelection,
        };

        let command = match input {
            ProxyControl::Nav(_) => None,
            ProxyControl::Direct(PlayerCommand::Seek(_))
                if session
                    .selection
                    .is_some_and(|selection| selection.chapters == 0) =>
            {
                eprintln!("P4 seek is unsupported on a navigation route; playback continues");
                None
            }
            ProxyControl::Direct(command) => Some(command),
            ProxyControl::TogglePause => {
                Some(PlayerCommand::Pause(!output_is_paused(audio, silent)))
            }
            ProxyControl::SeekBySeconds(seconds) => {
                if session
                    .selection
                    .is_some_and(|selection| selection.chapters == 0)
                {
                    None
                } else {
                    current_tick(session, audio, silent, fallback)?.map(|tick| {
                        PlayerCommand::Seek(
                            tick.saturating_add_signed(seconds.saturating_mul(720_000)),
                        )
                    })
                }
            }
            ProxyControl::ChapterBy(delta) => session.selection.and_then(|current| {
                let chapter = i32::from(current.selection.chapter) + i32::from(delta);
                if current.chapters == 0 || !(1..=i32::from(current.chapters)).contains(&chapter) {
                    return None;
                }
                Some(PlayerCommand::Chapter(ChapterSelection {
                    title: current.selection.title,
                    chapter: u16::try_from(chapter).ok()?,
                }))
            }),
            ProxyControl::FirstChapter | ProxyControl::RestartChapter => {
                session.selection.and_then(|current| {
                    (current.chapters != 0).then_some(PlayerCommand::Chapter(ChapterSelection {
                        title: current.selection.title,
                        chapter: if matches!(input, ProxyControl::FirstChapter) {
                            1
                        } else {
                            current.selection.chapter
                        },
                    }))
                })
            }
            ProxyControl::NextAudio => session.audio_selection.and_then(|current| {
                next_available_track(current.track, u32::from(current.available), 8)
                    .filter(|&track| track != current.track)
                    .map(|track| PlayerCommand::Audio(AudioSelection { track }))
            }),
            ProxyControl::NextSubtitle => session.subtitle_selection.and_then(|current| {
                next_available_track(current.track, current.available, 32)
                    .filter(|&track| track != current.track)
                    .map(|track| PlayerCommand::Subtitle(SubtitleSelection { track }))
            }),
        };
        Ok(command)
    }

    fn next_available_track(current: u16, available: u32, count: u16) -> Option<u16> {
        (1..=count).find_map(|step| {
            let track = (u32::from(current) + u32::from(step) - 1) % u32::from(count) + 1;
            if available & (1 << (track - 1)) != 0 {
                u16::try_from(track).ok()
            } else {
                None
            }
        })
    }

    fn current_tick(
        session: &mut PlaybackSession,
        audio: Option<&CpalAudioSink>,
        silent: &crate::presentation_clock::HostVideoClock,
        fallback: &mut VideoClockFallback,
    ) -> Result<Option<u64>, PlaybackRunError> {
        let fallback_position = |fallback: &mut VideoClockFallback,
                                 now,
                                 paused|
         -> Result<Option<PresentationClock>, PlaybackRunError> {
            match fallback.position(now, paused) {
                Ok(position) => Ok(Some(position)),
                Err(PresentationError::MissingVideoAnchor) => Ok(None),
                Err(error) => Err(PlaybackProtocolError::Presentation(error).into()),
            }
        };
        let position = if let Some(audio) = audio {
            let (clock, paused) = audio.clock_with_pause();
            match observe_audio_presentation(session, audio, clock, paused) {
                Ok(position) => Some(position),
                Err(PlaybackProtocolError::Presentation(PresentationError::MissingAudioAnchor)) => {
                    fallback_position(fallback, clock.monotonic_ns, paused)?
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            let (now, paused) = silent.snapshot();
            fallback_position(fallback, now, paused)?
        };
        Ok(position.map(|position| position.pts_90khz.saturating_mul(8)))
    }

    fn output_is_paused(
        audio: Option<&CpalAudioSink>,
        silent: &crate::presentation_clock::HostVideoClock,
    ) -> bool {
        use dvd_p4_player_core::output::VideoTiming;
        audio.map_or_else(|| silent.is_paused(), CpalAudioSink::is_paused)
    }

    fn send_output_clock(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        audio: Option<&CpalAudioSink>,
        fallback: &mut VideoClockFallback,
        silent: &crate::presentation_clock::HostVideoClock,
    ) -> Result<(), PlaybackRunError> {
        if let Some(audio) = audio {
            return send_audio_clock(writer, session, audio, fallback);
        }
        let (now, paused) = silent.snapshot();
        match fallback.position(now, paused) {
            Ok(position) => send_payload(
                writer,
                FrameKind::VideoClock,
                FLAG_END,
                0,
                &position.encode(),
            )?,
            Err(PresentationError::MissingVideoAnchor) => {}
            Err(error) => return Err(PlaybackProtocolError::Presentation(error).into()),
        }
        Ok(())
    }

    fn send_audio_clock(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        audio: &CpalAudioSink,
        fallback: &mut VideoClockFallback,
    ) -> Result<(), PlaybackRunError> {
        if session.video_credit_exhausted() {
            audio.play_pending()?;
        }
        let (clock, paused_ns) = audio.clock_with_pause();
        match observe_audio_presentation(session, audio, clock, paused_ns) {
            Ok(position) => {
                send_payload(writer, FrameKind::Clock, FLAG_END, 0, &clock.encode())?;
                if session.video_handoff.is_video_clock() {
                    send_payload(
                        writer,
                        FrameKind::VideoClock,
                        FLAG_END,
                        0,
                        &position.encode(),
                    )?;
                }
            }
            Err(PlaybackProtocolError::Presentation(PresentationError::MissingAudioAnchor)) => {
                match fallback.position(clock.monotonic_ns, paused_ns) {
                    Ok(position) => send_payload(
                        writer,
                        FrameKind::VideoClock,
                        FLAG_END,
                        0,
                        &position.encode(),
                    )?,
                    Err(PresentationError::MissingVideoAnchor) => {}
                    Err(error) => return Err(PlaybackProtocolError::Presentation(error).into()),
                }
            }
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn poll_audio(
        writer: &LinkWriter,
        session: &mut PlaybackSession,
        audio: Option<&CpalAudioSink>,
        next_clock: &mut Instant,
        next_diagnostics: &mut Instant,
        fallback: &mut VideoClockFallback,
        silent: &crate::presentation_clock::HostVideoClock,
    ) -> Result<(), PlaybackRunError> {
        if Instant::now() >= *next_clock {
            send_output_clock(writer, session, audio, fallback, silent)?;
            *next_clock = Instant::now() + CLOCK_INTERVAL;
        }
        let Some(audio) = audio else {
            return Ok(());
        };
        let released = audio.take_released_frames();
        if released != 0 {
            send_credit(writer, session.release_audio(released)?)?;
        }
        let video_progress = session.video_handoff.is_video_clock()
            && session
                .last_video_release
                .is_some_and(|last| last.elapsed() < AUDIO_STALL_LIMIT);
        if !audio.is_paused()
            && !session.audio_is_drained()
            && !video_progress
            && audio
                .stalled_for()
                .is_some_and(|stalled| stalled >= AUDIO_STALL_LIMIT)
        {
            send_error_frame(writer, 0, ErrorCode::Timeout, "audio starved")?;
            return Err(PlaybackRunError::Timeout("audio media"));
        }
        if Instant::now() >= *next_diagnostics {
            let diagnostics = audio.diagnostics();
            eprintln!(
                "audio outcomes media={} late={} silence={} stalls={} stalled_ms={}",
                diagnostics.media_frames,
                diagnostics.late_frames,
                diagnostics.silence_frames,
                diagnostics.stalls,
                diagnostics.stalled.as_millis()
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
                Ok(VideoFeedback::Closed) => return Err(PlaybackRunError::Closed),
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
                Ok(VideoFeedback::Closed) => return Err(PlaybackRunError::Closed),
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
                Ok(VideoFeedback::Closed) => return Err(PlaybackRunError::Closed),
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
                Ok(VideoFeedback::Closed) => return Err(PlaybackRunError::Closed),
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

    fn send_overlay_refresh(writer: &LinkWriter, epoch: u32) -> Result<(), PlaybackRunError> {
        send_payload(
            writer,
            FrameKind::OverlayRefresh,
            FLAG_END,
            0,
            &epoch.to_le_bytes(),
        )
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
        super::scan_frame_header(bytes, 0, |header| {
            header.kind == FrameKind::Hello && header.id == 0
        })
    }

    /// Recovers from one isolated link byte drop: abandons the half-received
    /// picture (returning its credit to the peer), realigns the faulted
    /// decoder, and scans for the next frame boundary at or after `scan_from`.
    ///
    /// Returns the offset to resume decoding from, `None` when no whole header
    /// is present yet (the tail is carried to the next read), or a fatal error
    /// when resyncs exceed the storm budget.
    #[allow(clippy::too_many_arguments)]
    fn perform_resync(
        decoder: &mut FrameDecoder<'_>,
        session: &mut PlaybackSession,
        writer: &LinkWriter,
        input: &[u8],
        scan_from: usize,
        budget: &mut super::ResyncBudget,
        total_resyncs: &mut u64,
        total_bytes_skipped: &mut u64,
        resync_carry: &mut Vec<u8>,
        first_resync_header_pending: &mut Option<u64>,
        recent: &RecentLinkBytes,
        error: &dyn fmt::Debug,
        last_link_frame: Option<(FrameHeader, [u8; 8], usize)>,
        input_rx_offset: u64,
    ) -> Result<Option<usize>, PlaybackRunError> {
        let unread_end = input.len().min(scan_from.saturating_add(32));
        let rx_offset = input_rx_offset.saturating_add(scan_from as u64);
        eprintln!(
            "link resync error={error:?} rx_offset={rx_offset} dup_period={:?} \
             last={last_link_frame:?} recent={:02x?} unread={:02x?}",
            duplicate_period(&input[..scan_from]),
            recent.as_slice(),
            &input[scan_from..unread_end],
        );
        if let Some(start) = super::scan_frame_header(input, scan_from, |_| true) {
            let absolute = input_rx_offset + start as u64;
            let header = FrameHeader::decode(
                input[start..start + HEADER_LEN]
                    .try_into()
                    .expect("scan found a complete header"),
            )
            .expect("scan found a valid header");
            eprintln!(
                "link first_decodable_header rx_offset={absolute} delta_from_fault={} header={header:?}",
                absolute.saturating_sub(rx_offset)
            );
            *first_resync_header_pending = None;
        } else {
            *first_resync_header_pending = Some(rx_offset);
        }
        let credit = session.recover_after_drop();
        if let Some(epoch) = session.take_overlay_refresh_request() {
            send_overlay_refresh(writer, epoch)?;
        }
        if let Some(credit) = credit {
            send_credit(writer, credit)?;
        }
        decoder.reset();
        *total_resyncs += 1;
        if budget.record(Instant::now()) {
            send_error_frame(writer, 0, ErrorCode::Malformed, "link resync storm")?;
            return Err(PlaybackProtocolError::InvalidState("link resync storm").into());
        }
        let resume = super::scan_next_frame(input, scan_from);
        let skipped = resume.unwrap_or(input.len()) - scan_from;
        *total_bytes_skipped += skipped as u64;
        eprintln!(
            "link resync recovered resyncs={total_resyncs} bytes_skipped={total_bytes_skipped} skipped_now={skipped}"
        );
        if resume.is_none() {
            resync_carry.clear();
            resync_carry.extend_from_slice(&input[scan_from..]);
        }
        Ok(resume)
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

        #[test]
        fn proxy_keys_use_acknowledged_selection_and_track_masks() {
            use dvd_p4_player_core::presentation::{
                AudioSelection, AudioSelectionResult, ChapterSelection, SelectionResult,
                SubtitleSelection, SubtitleSelectionResult,
            };

            let mut session = PlaybackSession::new();
            session.selection = Some(SelectionResult {
                epoch: 1,
                selection: ChapterSelection {
                    title: 2,
                    chapter: 3,
                },
                chapters: 5,
                applied: true,
            });
            session.audio_selection = Some(AudioSelectionResult {
                epoch: 1,
                track: 3,
                available: 0b0000_0101,
                applied: true,
            });
            session.subtitle_selection = Some(SubtitleSelectionResult {
                epoch: 1,
                track: 2,
                available: 0b0000_1010,
                applied: true,
            });
            let silent = crate::presentation_clock::HostVideoClock::new();
            let mut fallback = VideoClockFallback::default();
            let mut resolve = |input| {
                resolve_proxy_control(input, &mut session, None, &silent, &mut fallback).unwrap()
            };

            assert_eq!(
                resolve(ProxyControl::ChapterBy(1)),
                Some(PlayerCommand::Chapter(ChapterSelection {
                    title: 2,
                    chapter: 4
                }))
            );
            assert_eq!(
                resolve(ProxyControl::FirstChapter),
                Some(PlayerCommand::Chapter(ChapterSelection {
                    title: 2,
                    chapter: 1
                }))
            );
            assert_eq!(
                resolve(ProxyControl::NextAudio),
                Some(PlayerCommand::Audio(AudioSelection { track: 1 }))
            );
            assert_eq!(
                resolve(ProxyControl::NextSubtitle),
                Some(PlayerCommand::Subtitle(SubtitleSelection { track: 4 }))
            );
            assert_eq!(resolve(ProxyControl::SeekBySeconds(10)), None);
            let (now, paused) = silent.snapshot();
            fallback.observe(1, 90_000, now, paused).unwrap();
            let Some(PlayerCommand::Seek(tick)) = resolve_proxy_control(
                ProxyControl::SeekBySeconds(10),
                &mut session,
                None,
                &silent,
                &mut fallback,
            )
            .unwrap() else {
                panic!("a video clock anchor must resolve relative seeking");
            };
            assert!(tick >= 11 * 720_000);
            session.selection.as_mut().unwrap().chapters = 0;
            for input in [
                ProxyControl::Direct(PlayerCommand::Seek(720_000)),
                ProxyControl::ChapterBy(1),
                ProxyControl::SeekBySeconds(10),
            ] {
                assert_eq!(
                    resolve_proxy_control(input, &mut session, None, &silent, &mut fallback)
                        .unwrap(),
                    None
                );
            }
            assert!(session.pending_seek.is_none());
        }

        #[test]
        #[allow(clippy::too_many_lines)] // Exercise configuration, preferences, pause, frames, and drain in one session.
        fn silent_runtime_schedules_pauses_and_reports_position_without_audio_device() {
            use dvd_p4_player_core::output::VideoTiming;
            use dvd_p4_player_core::presentation::{CaptionChannel, OverlayState};
            let (frames, wire) = mpsc::channel();
            let writer = LinkWriter {
                frames: Some(frames),
                failure: Arc::new(Mutex::new(None)),
                worker: None,
            };
            let mut session = PlaybackSession::new();
            let mut audio = None;
            let silent = Arc::new(crate::presentation_clock::HostVideoClock::new());
            let (jobs, _job_receiver) = mpsc::sync_channel(1);
            let (commands, video) = mpsc::sync_channel(4);
            let (feedback, events) = mpsc::sync_channel(4);
            let mut fallback = VideoClockFallback::default();
            let mut timing = StageTiming::default();
            feedback.send(VideoFeedback::Flushed(7)).unwrap();
            handle_action(
                &writer,
                &mut session,
                SessionAction::SilentConfig(7),
                &mut audio,
                &silent,
                &jobs,
                &commands,
                &events,
                &mut fallback,
                &mut timing,
                crate::audio::OutputPreference::Auto,
            )
            .unwrap();
            assert!(audio.is_none());
            assert!(matches!(video.recv().unwrap(), VideoCommand::Flush(7)));
            assert!(wire.try_recv().is_err()); // Silent setup grants no PCM credit.
            handle_action(
                &writer,
                &mut session,
                SessionAction::Overlay {
                    id: 1,
                    state: OverlayState {
                        epoch: 7,
                        captions: CaptionChannel::from_number(4).unwrap(),
                        subtitles: false,
                    },
                },
                &mut audio,
                &silent,
                &jobs,
                &commands,
                &events,
                &mut fallback,
                &mut timing,
                crate::audio::OutputPreference::Auto,
            )
            .unwrap();
            assert!(
                matches!(video.recv().unwrap(), VideoCommand::Captions(channel) if channel.number() == 4)
            );
            assert!(matches!(
                video.recv().unwrap(),
                VideoCommand::Subtitles(false)
            ));
            handle_action(
                &writer,
                &mut session,
                SessionAction::Pause {
                    id: 1,
                    state: dvd_p4_player_core::presentation::PauseState {
                        epoch: 7,
                        paused: true,
                    },
                },
                &mut audio,
                &silent,
                &jobs,
                &commands,
                &events,
                &mut fallback,
                &mut timing,
                crate::audio::OutputPreference::Auto,
            )
            .unwrap();
            assert!(silent.is_paused());
            assert!(output_is_paused(None, &silent));
            let frame = dvd_p4_companion_protocol::VideoFrame {
                epoch: 7,
                pts_90khz: 90_000,
                duration_90khz: 3_600,
                data_len: 6,
                picture_flags: 0,
            };
            handle_action(
                &writer,
                &mut session,
                SessionAction::VideoReady {
                    frame,
                    pixels: vec![128; 6],
                    captions: None,
                    overlay: vec![],
                },
                &mut audio,
                &silent,
                &jobs,
                &commands,
                &events,
                &mut fallback,
                &mut timing,
                crate::audio::OutputPreference::Auto,
            )
            .unwrap();
            let VideoCommand::Frame { clock: timing, .. } = video.recv().unwrap() else {
                panic!("missing video");
            };
            assert!(timing.is_paused());
            for _ in 0..2 {
                send_output_clock(&writer, &mut session, None, &mut fallback, &silent).unwrap();
                let bytes = wire.recv().unwrap();
                assert_eq!(bytes[4], 0x43);
                let position =
                    dvd_p4_companion_protocol::PresentationClock::decode(&bytes[16..]).unwrap();
                assert_eq!((position.epoch, position.pts_90khz), (7, 90_000));
            }
            silent.set_paused(false);
            assert!(!timing.is_paused());
            assert!(!output_is_paused(None, &silent));
            feedback.send(VideoFeedback::Drained).unwrap();
            drain_session(&writer, &mut session, None, &commands, &events).unwrap();
            assert!(matches!(
                video.recv().unwrap(),
                VideoCommand::End { drain: true }
            ));
        }

        fn missing_anchor() -> Result<super::super::PresentationClock, PlaybackProtocolError> {
            Err(PlaybackProtocolError::Presentation(
                PresentationError::MissingAudioAnchor,
            ))
        }

        #[test]
        fn video_fallback_paces_from_first_frame_without_audio_anchor() {
            let mut fallback = VideoClockFallback::default();
            let first = select_video_clock(&mut fallback, missing_anchor(), 7, 90_000, 1_000, 0)
                .expect("missing audio anchor should select video fallback");
            assert_eq!(
                first,
                super::super::PresentationClock {
                    epoch: 7,
                    pts_90khz: 90_000,
                    monotonic_ns: 1_000,
                }
            );

            let later = select_video_clock(&mut fallback, missing_anchor(), 7, 93_003, 4_000, 0)
                .expect("later video should retain the bounded fallback anchor");
            assert_eq!(later, first);
        }

        #[test]
        fn audio_clock_handoff_releases_and_rebases_fallback() {
            let mut fallback = VideoClockFallback::default();
            select_video_clock(&mut fallback, missing_anchor(), 7, 90_000, 1_000, 0).unwrap();
            let audio = super::super::PresentationClock {
                epoch: 7,
                pts_90khz: 91_800,
                monotonic_ns: 21_000_000,
            };
            assert_eq!(
                select_video_clock(&mut fallback, Ok(audio), 7, 93_003, 22_000_000, 0),
                Ok(audio)
            );

            let next =
                select_video_clock(&mut fallback, missing_anchor(), 8, 180_000, 30_000_000, 0)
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

        #[test]
        fn silent_frames_queued_during_pause_keep_the_same_resume_deadline() {
            let mut fallback = VideoClockFallback::default();
            select_video_clock(&mut fallback, missing_anchor(), 4, 90_000, 1_000_000_000, 0)
                .unwrap();
            let mut deadlines = Vec::new();
            for (now, paused) in [
                (3_000_000_000, 1_000_000_000),
                (5_000_000_000, 3_000_000_000),
            ] {
                let reference =
                    select_video_clock(&mut fallback, missing_anchor(), 4, 270_000, now, paused)
                        .unwrap();
                let VideoDecision::WaitUntil { deadline_ns, .. } = PresentationPolicy::default()
                    .decide(4, 270_000, reference)
                    .unwrap()
                else {
                    panic!("expected a future video deadline");
                };
                // The presentation loop adds pause time since this frame was
                // queued. Both enqueue times must lead to the same deadline.
                deadlines.push(deadline_ns + (4_000_000_000 - paused));
            }
            // Default policy permits presentation one millisecond early.
            assert_eq!(deadlines, [6_999_000_000, 6_999_000_000]);
            assert_eq!(
                fallback
                    .position(6_000_000_000, 4_000_000_000)
                    .unwrap()
                    .pts_90khz,
                180_000
            );
        }
    }
}

pub use runtime::{PlaybackRunError, run_session};

#[cfg(test)]
mod tests {
    use super::*;
    use dvd_p4_companion_protocol::{
        ColourMatrix, DecodeStatus, FrameDecoder, MAX_FRAME_PAYLOAD, PixelFormat, SampleFormat,
        VideoRange, encode_audio_data, encode_mmc_data,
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

    fn chapter_session() -> PlaybackSession {
        let mut session = configured_video_session(1);
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &audio_config().encode(),
            ))
            .unwrap();
        let result = SelectionResult {
            epoch: 1,
            selection: ChapterSelection::BEGINNING,
            chapters: 21,
            applied: true,
        };
        session
            .accept(frame(
                FrameKind::SelectionResult,
                FLAG_END,
                0,
                &result.encode(),
            ))
            .unwrap();
        session
    }

    #[test]
    fn seek_waits_for_matching_epoch_and_accepts_clamped_target() {
        for paused in [false, true] {
            let mut session = chapter_session();
            let (pause_id, state) = session.request_pause(paused).unwrap();
            assert_eq!(
                session
                    .accept(frame(
                        FrameKind::PauseState,
                        FLAG_END,
                        pause_id,
                        &state.encode()
                    ))
                    .unwrap(),
                SessionAction::Pause {
                    id: pause_id,
                    state
                }
            );
            let (id, request) = session.request_seek(720_001).unwrap();
            assert_eq!(
                request,
                SeekPosition {
                    epoch: 1,
                    tick_720khz: 720_001
                }
            );
            assert!(session.request_pause(true).is_err());
            assert!(
                session
                    .request_chapter(ChapterSelection::BEGINNING)
                    .is_err()
            );
            assert!(session.request_audio(AudioSelection { track: 1 }).is_err());
            assert!(session.request_seek(0).is_err());
            let result = SeekPosition {
                epoch: 2,
                tick_720khz: 720_000,
            };
            assert!(
                session
                    .accept(frame(FrameKind::SeekResult, FLAG_END, id, &result.encode()))
                    .is_err()
            );
            let mut audio = audio_config();
            audio.epoch = 2;
            session
                .accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &audio.encode()))
                .unwrap();
            let video = video_config(2);
            session
                .accept(frame(FrameKind::VideoConfig, FLAG_END, 0, &video.encode()))
                .unwrap();
            let selected = SelectionResult {
                epoch: 2,
                selection: ChapterSelection::BEGINNING,
                chapters: 21,
                applied: true,
            };
            session
                .accept(frame(
                    FrameKind::SelectionResult,
                    FLAG_END,
                    0,
                    &selected.encode(),
                ))
                .unwrap();
            let state = PauseState { epoch: 2, paused };
            assert_eq!(
                session
                    .accept(frame(FrameKind::PauseState, FLAG_END, 0, &state.encode()))
                    .unwrap(),
                SessionAction::Pause { id: 0, state }
            );
            assert!(
                session
                    .accept(frame(
                        FrameKind::SeekResult,
                        FLAG_END,
                        id + 1,
                        &result.encode()
                    ))
                    .is_err()
            );
            assert_eq!(
                session
                    .accept(frame(FrameKind::SeekResult, FLAG_END, id, &result.encode()))
                    .unwrap(),
                SessionAction::Seek {
                    id,
                    position: result
                }
            );
            assert!(session.pending_seek.is_none());
            assert!(
                session
                    .accept(frame(FrameKind::SeekResult, FLAG_END, id, &result.encode()))
                    .is_err()
            );
        }
    }

    #[test]
    fn silent_audio_status_and_rejected_selection_keep_the_video_epoch() {
        let mut session = chapter_session();
        let initial = AudioSelectionResult {
            epoch: 1,
            track: 0,
            available: 0,
            applied: true,
        };
        session
            .accept(frame(
                FrameKind::AudioSelectionResult,
                FLAG_END,
                0,
                &initial.encode(),
            ))
            .unwrap();
        let id = session.request_audio(AudioSelection { track: 1 }).unwrap();
        let rejected = AudioSelectionResult {
            applied: false,
            ..initial
        };
        session
            .accept(frame(
                FrameKind::AudioSelectionResult,
                FLAG_END,
                id,
                &rejected.encode(),
            ))
            .unwrap();
        assert_eq!(session.selection.unwrap().epoch, 1);
        assert_eq!(session.audio_selection, Some(rejected));
        assert!(session.pending_audio.is_none());
    }

    #[test]
    fn audio_selection_waits_for_configs_and_rejection_keeps_the_old_epoch() {
        let mut session = chapter_session();
        let initial = AudioSelectionResult {
            epoch: 1,
            track: 1,
            available: 5,
            applied: true,
        };
        session
            .accept(frame(
                FrameKind::AudioSelectionResult,
                FLAG_END,
                0,
                &initial.encode(),
            ))
            .unwrap();
        let id = session.request_audio(AudioSelection { track: 2 }).unwrap();
        let rejected = AudioSelectionResult {
            applied: false,
            ..initial
        };
        session
            .accept(frame(
                FrameKind::AudioSelectionResult,
                FLAG_END,
                id,
                &rejected.encode(),
            ))
            .unwrap();
        assert_eq!(session.selection.unwrap().epoch, 1);
        let id = session.request_audio(AudioSelection { track: 3 }).unwrap();
        let applied = AudioSelectionResult {
            epoch: 2,
            track: 3,
            ..initial
        };
        assert!(
            session
                .accept(frame(
                    FrameKind::AudioSelectionResult,
                    FLAG_END,
                    id,
                    &applied.encode()
                ))
                .is_err()
        );
        session
            .accept(frame(
                FrameKind::VideoConfig,
                FLAG_END,
                0,
                &video_config(2).encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &AudioConfig {
                    epoch: 2,
                    ..audio_config()
                }
                .encode(),
            ))
            .unwrap();
        let route = SelectionResult {
            epoch: 2,
            ..session.selection.unwrap()
        };
        session
            .accept(frame(
                FrameKind::SelectionResult,
                FLAG_END,
                0,
                &route.encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::AudioSelectionResult,
                FLAG_END,
                id,
                &applied.encode(),
            ))
            .unwrap();
        assert_eq!(session.audio_selection, Some(applied));
        assert!(session.pending_audio.is_none());
    }

    #[test]
    fn subtitle_request_waits_for_pending_audio_result() {
        let mut session = chapter_session();
        session.subtitle_selection = Some(SubtitleSelectionResult {
            epoch: 1,
            track: 1,
            available: 1,
            applied: true,
        });
        let initial_audio = AudioSelectionResult {
            epoch: 1,
            track: 1,
            available: 1,
            applied: true,
        };
        session
            .accept(frame(
                FrameKind::AudioSelectionResult,
                FLAG_END,
                0,
                &initial_audio.encode(),
            ))
            .unwrap();
        let audio_id = session.request_audio(AudioSelection { track: 2 }).unwrap();
        assert!(
            session
                .request_subtitle(SubtitleSelection { track: 1 })
                .is_err()
        );
        session
            .accept(frame(
                FrameKind::AudioSelectionResult,
                FLAG_END,
                audio_id,
                &AudioSelectionResult {
                    applied: false,
                    ..initial_audio
                }
                .encode(),
            ))
            .unwrap();
        assert!(
            session
                .request_subtitle(SubtitleSelection { track: 1 })
                .is_ok()
        );
    }

    #[test]
    fn subtitle_selection_waits_for_configs_and_rejection_keeps_the_old_epoch() {
        let mut session = chapter_session();
        let initial = SubtitleSelectionResult {
            epoch: 1,
            track: 1,
            available: 5,
            applied: true,
        };
        session
            .accept(frame(
                FrameKind::SubtitleSelectionResult,
                FLAG_END,
                0,
                &initial.encode(),
            ))
            .unwrap();
        let id = session
            .request_subtitle(SubtitleSelection { track: 2 })
            .unwrap();
        let rejected = SubtitleSelectionResult {
            applied: false,
            ..initial
        };
        session
            .accept(frame(
                FrameKind::SubtitleSelectionResult,
                FLAG_END,
                id,
                &rejected.encode(),
            ))
            .unwrap();
        assert_eq!(session.selection.unwrap().epoch, 1);
        let id = session
            .request_subtitle(SubtitleSelection { track: 3 })
            .unwrap();
        let applied = SubtitleSelectionResult {
            epoch: 2,
            track: 3,
            ..initial
        };
        assert!(
            session
                .accept(frame(
                    FrameKind::SubtitleSelectionResult,
                    FLAG_END,
                    id,
                    &applied.encode()
                ))
                .is_err()
        );
        session
            .accept(frame(
                FrameKind::VideoConfig,
                FLAG_END,
                0,
                &video_config(2).encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &AudioConfig {
                    epoch: 2,
                    ..audio_config()
                }
                .encode(),
            ))
            .unwrap();
        let route = SelectionResult {
            epoch: 2,
            ..session.selection.unwrap()
        };
        session
            .accept(frame(
                FrameKind::SelectionResult,
                FLAG_END,
                0,
                &route.encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::SubtitleSelectionResult,
                FLAG_END,
                id,
                &applied.encode(),
            ))
            .unwrap();
        assert_eq!(session.subtitle_selection, Some(applied));
        assert!(session.pending_subtitle.is_none());
    }

    #[test]
    fn overlay_results_require_epoch_request_and_exact_preferences() {
        let mut session = chapter_session();
        assert!(session.request_overlay(None, Some(false)).is_err());
        let initial = OverlayState {
            epoch: 1,
            captions: CaptionChannel::OFF,
            subtitles: true,
        };
        session
            .accept(frame(
                FrameKind::OverlayState,
                FLAG_END,
                0,
                &initial.encode(),
            ))
            .unwrap();
        let (id, desired) = session
            .request_overlay(Some(CaptionChannel::from_number(2).unwrap()), None)
            .unwrap();
        assert!(desired.subtitles);
        assert_eq!(session.overlay_state, Some(initial));
        assert!(session.request_pause(true).is_err());
        assert!(session.request_overlay(None, Some(false)).is_err());
        for (token, state) in [
            (id + 1, desired),
            (
                id,
                OverlayState {
                    epoch: 2,
                    ..desired
                },
            ),
            (
                id,
                OverlayState {
                    subtitles: false,
                    ..desired
                },
            ),
        ] {
            assert!(
                session
                    .accept(frame(
                        FrameKind::OverlayState,
                        FLAG_END,
                        token,
                        &state.encode()
                    ))
                    .is_err()
            );
            assert_eq!(session.overlay_state, Some(initial));
        }
        assert!(matches!(
            session
                .accept(frame(
                    FrameKind::OverlayState,
                    FLAG_END,
                    id,
                    &desired.encode()
                ))
                .unwrap(),
            SessionAction::Overlay { .. }
        ));
        let (next, hidden) = session.request_overlay(None, Some(false)).unwrap();
        assert_eq!(hidden.captions, desired.captions);
        assert!(!hidden.subtitles);
        session
            .accept(frame(
                FrameKind::OverlayState,
                FLAG_END,
                next,
                &hidden.encode(),
            ))
            .unwrap();
        assert!(
            session
                .accept(frame(
                    FrameKind::OverlayState,
                    FLAG_END,
                    next,
                    &hidden.encode()
                ))
                .is_err()
        );
    }

    #[test]
    fn pause_results_match_requests_and_preserve_the_epoch() {
        let mut session = chapter_session();
        let previous = session.selection;
        for paused in [true, false] {
            let (id, state) = session.request_pause(paused).unwrap();
            assert!(
                session
                    .request_chapter(ChapterSelection::BEGINNING)
                    .is_err()
            );
            assert!(session.request_pause(!paused).is_err());
            let bad = PauseState { epoch: 2, ..state };
            assert!(
                session
                    .accept(frame(FrameKind::PauseState, FLAG_END, id, &bad.encode()))
                    .is_err()
            );
            assert!(
                session
                    .accept(frame(
                        FrameKind::PauseState,
                        FLAG_END,
                        id + 1,
                        &state.encode()
                    ))
                    .is_err()
            );
            assert!(matches!(
                session
                    .accept(frame(FrameKind::PauseState, FLAG_END, id, &state.encode()))
                    .unwrap(),
                SessionAction::Pause { .. }
            ));
            assert_eq!(session.selection, previous);
            assert!(session.pending_pause.is_none());
        }
    }

    #[test]
    fn chapter_ack_requires_a_matching_request_and_new_av_epoch() {
        let mut session = chapter_session();
        let selection = ChapterSelection {
            title: 1,
            chapter: 9,
        };
        let id = session.request_chapter(selection).unwrap();
        assert!(session.request_chapter(selection).is_err());
        let result = SelectionResult {
            epoch: 1,
            selection,
            chapters: 21,
            applied: true,
        };
        assert!(
            session
                .accept(frame(
                    FrameKind::SelectionResult,
                    FLAG_END,
                    id,
                    &result.encode()
                ))
                .is_err()
        );
        let result = SelectionResult { epoch: 2, ..result };
        assert!(
            session
                .accept(frame(
                    FrameKind::SelectionResult,
                    FLAG_END,
                    id,
                    &result.encode()
                ))
                .is_err()
        );
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &AudioConfig {
                    epoch: 2,
                    ..audio_config()
                }
                .encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoConfig,
                FLAG_END,
                0,
                &video_config(2).encode(),
            ))
            .unwrap();
        assert!(
            session
                .accept(frame(
                    FrameKind::SelectionResult,
                    FLAG_END,
                    id + 1,
                    &result.encode()
                ))
                .is_err()
        );
        assert_eq!(
            session.accept(frame(
                FrameKind::SelectionResult,
                FLAG_END,
                id,
                &result.encode()
            )),
            Ok(SessionAction::Selection { id, result })
        );
        assert!(
            session
                .accept(frame(
                    FrameKind::AudioData,
                    FLAG_END,
                    1,
                    &audio_packet(90_000, 0)
                ))
                .is_err()
        );
        assert!(
            session
                .accept(frame(
                    FrameKind::SelectionResult,
                    FLAG_END,
                    id,
                    &result.encode()
                ))
                .is_err()
        );
        assert_eq!(session.request_chapter(selection).unwrap(), id + 1);
    }

    #[test]
    fn invalid_chapter_rejection_preserves_live_audio_and_video() {
        let mut session = chapter_session();
        let id = session
            .request_chapter(ChapterSelection {
                title: 1,
                chapter: 99,
            })
            .unwrap();
        let result = SelectionResult {
            epoch: 1,
            selection: ChapterSelection::BEGINNING,
            chapters: 21,
            applied: false,
        };
        session
            .accept(frame(
                FrameKind::SelectionResult,
                FLAG_END,
                id,
                &result.encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::AudioData,
                FLAG_END,
                1,
                &audio_packet(90_000, 0),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoFrame,
                0,
                1,
                &video_meta(1, 90_000).encode(),
            ))
            .unwrap();
        assert_eq!(session.selection, Some(result));
        assert!(session.pending_selection.is_none());
    }

    #[test]
    fn silent_configuration_removes_pcm_credit_and_keeps_epoch_ordering() {
        use dvd_p4_companion_protocol::AudioSetup;
        let mut session = active_session();
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &audio_config().encode(),
            ))
            .unwrap();
        let silent = AudioSetup::Silent { epoch: 2 }.encode();
        assert_eq!(
            session.accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &silent)),
            Ok(SessionAction::SilentConfig(2))
        );
        assert!(session.initial_audio_credit().is_none());
        assert!(
            session
                .accept(frame(
                    FrameKind::AudioData,
                    FLAG_END,
                    1,
                    &audio_packet(0, 0)
                ))
                .is_err()
        );
        assert!(
            session
                .accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &silent))
                .is_err()
        );
        let pcm = AudioConfig {
            epoch: 3,
            ..audio_config()
        };
        session
            .accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &pcm.encode()))
            .unwrap();
        assert_eq!(session.initial_audio_credit().unwrap().epoch, 3);
    }

    #[test]
    fn pending_video_advances_empty_audio_before_full_credit_window() {
        let mut session = active_session();
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &audio_config().encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoConfig,
                FLAG_END,
                0,
                &video_config(1).encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::AudioData,
                FLAG_END,
                1,
                &audio_packet(90_000, 0),
            ))
            .unwrap();
        session.first_video_pts = Some(90_000);
        session.video.as_mut().unwrap().credit.consume(1).unwrap();
        let mut clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 2,
            monotonic_ns: 1_000_000_000,
            queued_frames: 0,
            underruns: 0,
        };
        let start = session.observe_presentation_clock(clock, 0).unwrap();
        assert!(session.video_handoff.is_video_clock());
        assert!(
            !session.audio_is_drained(),
            "an empty interval is not audio EOF"
        );
        session.release_video(1).unwrap();
        clock.monotonic_ns += 2_000_000_000;
        let progressed = session.observe_presentation_clock(clock, 0).unwrap();
        assert_eq!(progressed.pts_90khz, start.pts_90khz + 180_000);
        clock.monotonic_ns += 1_000_000_000;
        assert_eq!(
            session
                .observe_presentation_clock(clock, 1_000_000_000)
                .unwrap()
                .pts_90khz,
            progressed.pts_90khz,
            "user pause must hold provisional time"
        );
        session
            .accept(frame(
                FrameKind::AudioData,
                FLAG_END,
                2,
                &audio_packet(90_003, 2),
            ))
            .unwrap();
        clock.monotonic_ns += 1_000_000_000;
        clock.queued_frames = 2;
        assert_eq!(
            session
                .observe_presentation_clock(clock, 1_000_000_000)
                .unwrap()
                .pts_90khz,
            progressed.pts_90khz,
            "late audio must not rewind video"
        );
        assert!(!session.video_handoff.is_video_clock());
    }

    #[test]
    fn video_only_intro_needs_no_pcm_anchor_and_configuration_clears_progress() {
        let mut session = active_session();
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &audio_config().encode(),
            ))
            .unwrap();
        session.first_video_pts = Some(180_000);
        let mut clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 0,
            monotonic_ns: 1_000_000_000,
            queued_frames: 0,
            underruns: 0,
        };
        assert_eq!(
            session
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            180_000
        );
        clock.monotonic_ns += 2_000_000_000;
        assert_eq!(
            session
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            360_000
        );
        let next = AudioConfig {
            epoch: 2,
            ..audio_config()
        };
        session
            .accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &next.encode()))
            .unwrap();
        assert!(!session.video_handoff.is_video_clock());
        assert!(session.first_video_pts.is_none());
    }

    #[test]
    fn audio_end_validates_final_sample_and_hands_clock_to_video_after_drain() {
        use dvd_p4_companion_protocol::AudioEnd;
        let mut session = active_session();
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &audio_config().encode(),
            ))
            .unwrap();
        session
            .accept(frame(
                FrameKind::AudioData,
                FLAG_END,
                1,
                &audio_packet(0, 0),
            ))
            .unwrap();
        let bad_end = AudioEnd {
            epoch: 1,
            end_sample: 3,
        };
        assert!(
            session
                .accept(frame(FrameKind::AudioEnd, FLAG_END, 0, &bad_end.encode()))
                .is_err()
        );
        let end = AudioEnd {
            end_sample: 2,
            ..bad_end
        };
        assert_eq!(
            session.accept(frame(FrameKind::AudioEnd, FLAG_END, 0, &end.encode())),
            Ok(SessionAction::AudioEnd(2))
        );
        let mut clock = Clock {
            epoch: 1,
            sample_rate: 48_000,
            rendered_frames: 1,
            monotonic_ns: 0,
            queued_frames: 1,
            underruns: 0,
        };
        assert_eq!(
            session
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            1
        );
        assert!(!session.audio_is_drained());
        clock.rendered_frames = 2;
        clock.queued_frames = 0;
        clock.monotonic_ns = 1_000_000_000;
        assert_eq!(
            session
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            3
        );
        assert!(session.audio_is_drained());
        clock.monotonic_ns = 2_000_000_000;
        assert_eq!(
            session
                .observe_presentation_clock(clock, 0)
                .unwrap()
                .pts_90khz,
            90_003
        );
        clock.monotonic_ns = 3_000_000_000;
        assert_eq!(
            session
                .observe_presentation_clock(clock, 1_000_000_000)
                .unwrap()
                .pts_90khz,
            90_003
        );
        assert!(
            session
                .accept(frame(
                    FrameKind::AudioData,
                    FLAG_END,
                    2,
                    &audio_packet(3, 2)
                ))
                .is_err()
        );
    }

    #[test]
    fn advertised_receiver_capacities_apply_to_each_epoch() {
        let capabilities = Capabilities {
            audio_credit_frames: 1536,
            video_credit_frames: 3,
            ..Capabilities::M3
        };
        let mut session = PlaybackSession::announcing(capabilities);
        session
            .accept(frame(
                FrameKind::Hello,
                FLAG_END,
                0,
                &Capabilities::M3.encode(),
            ))
            .unwrap();
        for epoch in [1, 2] {
            let mut audio = audio_config();
            audio.epoch = epoch;
            session
                .accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &audio.encode()))
                .unwrap();
            session
                .accept(frame(
                    FrameKind::VideoConfig,
                    FLAG_END,
                    0,
                    &video_config(epoch).encode(),
                ))
                .unwrap();
            assert_eq!(session.initial_audio_credit().unwrap().units, 1536);
            assert_eq!(session.initial_video_credit().unwrap().units, 3);
            assert!(session.release_audio(1).is_err());
            assert!(session.release_video(1).is_err());
        }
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
        encode_audio_data(config, 0, 0, 2, &[0; 8], &mut payload).unwrap();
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
    fn audio_receiver_uses_cd_and_multichannel_pcm_configurations() {
        for config in [
            AudioConfig {
                epoch: 1,
                sample_rate: 44_100,
                channels: 2,
                format: SampleFormat::Signed16LittleEndian,
            },
            AudioConfig {
                epoch: 1,
                sample_rate: 48_000,
                channels: 6,
                format: SampleFormat::Signed24LittleEndian,
            },
        ] {
            let mut session = active_session();
            assert_eq!(
                session.accept(frame(FrameKind::AudioConfig, FLAG_END, 0, &config.encode())),
                Ok(SessionAction::AudioConfig(config))
            );
            let samples = vec![0x55; 2 * config.bytes_per_frame()];
            let mut payload = vec![0; 24 + samples.len()];
            encode_audio_data(config, 0, 0, 2, &samples, &mut payload).unwrap();
            assert!(matches!(
                session.accept(frame(FrameKind::AudioData, FLAG_END, 1, &payload)),
                Ok(SessionAction::AudioData(AudioData { frames: 2, .. }))
            ));
            assert_eq!(
                session.audio.as_ref().unwrap().credit.available(),
                Capabilities::M3.audio_credit_frames - 2
            );
        }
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
                pixels: vec![1, 2, 3, 4, 5, 6],
                captions: None,
                overlay: Vec::new(),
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

    fn video_config(epoch: u32) -> VideoConfig {
        VideoConfig {
            epoch,
            width: 2,
            height: 2,
            pixel_format: PixelFormat::Yuv420Planar,
            range: VideoRange::Limited,
            matrix: ColourMatrix::Bt601,
            frame_rate_num: 25,
            frame_rate_den: 1,
            display_aspect_num: 4,
            display_aspect_den: 3,
        }
    }

    fn video_meta(epoch: u32, pts_90khz: u64) -> VideoFrame {
        VideoFrame {
            epoch,
            pts_90khz,
            duration_90khz: 3_600,
            data_len: 6,
            picture_flags: 0,
        }
    }

    fn configured_video_session(epoch: u32) -> PlaybackSession {
        let mut session = active_session();
        session
            .accept(frame(
                FrameKind::VideoConfig,
                FLAG_END,
                0,
                &video_config(epoch).encode(),
            ))
            .unwrap();
        session
    }

    #[test]
    fn caption_snapshot_is_bound_to_complete_picture_and_absence_clears_it() {
        let mut session = configured_video_session(2);
        let mut header = video_meta(2, 0).encode().to_vec();
        header.resize(
            VideoFrame::LEN + dvd_p4_companion_protocol::captions::SNAPSHOT_BYTES,
            0,
        );
        header[VideoFrame::LEN..VideoFrame::LEN + 6].copy_from_slice(&[b'H', 0, 0, 0, 4, 5]);
        session
            .accept(frame(FrameKind::VideoFrame, 0, 1, &header))
            .unwrap();
        let data = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6];
        let SessionAction::VideoReady {
            captions: Some(screens),
            ..
        } = session
            .accept(frame(FrameKind::VideoData, FLAG_END, 1, &data))
            .unwrap()
        else {
            panic!("missing caption snapshot");
        };
        assert_eq!(screens[0][0].glyph, 'H');
        assert_eq!(screens[0][0].colour, 4);
        assert!(screens[0][0].underline && screens[0][0].flash);
        session
            .accept(frame(
                FrameKind::VideoFrame,
                0,
                2,
                &video_meta(2, 3600).encode(),
            ))
            .unwrap();
        assert!(matches!(
            session
                .accept(frame(FrameKind::VideoData, FLAG_END, 2, &data))
                .unwrap(),
            SessionAction::VideoReady { captions: None, .. }
        ));
        header.pop();
        assert!(
            session
                .accept(frame(FrameKind::VideoFrame, 0, 3, &header))
                .is_err()
        );
        // Invalid metadata has not consumed the identifier or frame credit.
        assert!(
            session
                .accept(frame(
                    FrameKind::VideoFrame,
                    0,
                    3,
                    &video_meta(2, 7200).encode()
                ))
                .is_ok()
        );
    }

    #[test]
    fn overlay_is_atomic_with_video_and_rejects_bad_chunk_boundaries() {
        let mut session = configured_video_session(2);
        let mut metadata = video_meta(2, 0);
        metadata.picture_flags = VideoFrame::HAS_DVD_OVERLAY | VideoFrame::FORCED_DVD_OVERLAY;
        let mut header = metadata.encode().to_vec();
        header.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0]);
        session
            .accept(frame(FrameKind::VideoFrame, 0, 1, &header))
            .unwrap();
        let yuv = [0, 0, 0, 0, 1, 2, 3, 4, 5, 6];
        assert!(
            session
                .accept(frame(FrameKind::OverlayData, FLAG_END, 1, &[0; 20]))
                .is_err()
        );
        assert_eq!(
            session.accept(frame(FrameKind::VideoData, FLAG_END, 1, &yuv)),
            Ok(SessionAction::None)
        );
        assert!(
            session
                .accept(frame(FrameKind::OverlayData, FLAG_END, 1, &[0; 12]))
                .is_err()
        );
        assert_eq!(
            session.accept(frame(FrameKind::OverlayData, 0, 1, &[0; 12])),
            Ok(SessionAction::None)
        );
        assert!(
            session
                .accept(frame(FrameKind::OverlayData, FLAG_END, 1, &[0; 12]))
                .is_err()
        );
        let mut last = [255; 12];
        last[..4].copy_from_slice(&[8, 0, 0, 0]);
        let SessionAction::VideoReady {
            frame: received,
            pixels,
            overlay,
            ..
        } = session
            .accept(frame(FrameKind::OverlayData, FLAG_END, 1, &last))
            .unwrap()
        else {
            panic!("incomplete overlay");
        };
        assert_eq!(received, metadata);
        assert_eq!(pixels, [1, 2, 3, 4, 5, 6]);
        assert_eq!(
            overlay,
            [
                0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255
            ]
        );
        assert!(
            session
                .accept(frame(FrameKind::OverlayData, FLAG_END, 1, &last))
                .is_err()
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn overlay_reuse_repeats_the_prior_rectangle() {
        let capabilities = Capabilities {
            features: Capabilities::M3.features
                | dvd_p4_companion_protocol::features::OVERLAY_REUSE,
            ..Capabilities::M3
        };
        let mut session = PlaybackSession::announcing(capabilities);
        session
            .accept(frame(FrameKind::Hello, FLAG_END, 0, &capabilities.encode()))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoConfig,
                FLAG_END,
                0,
                &video_config(1).encode(),
            ))
            .unwrap();
        let mut metadata = video_meta(1, 0);
        metadata.picture_flags = VideoFrame::HAS_DVD_OVERLAY;
        let mut header = metadata.encode().to_vec();
        header.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0]);
        session
            .accept(frame(FrameKind::VideoFrame, 0, 1, &header))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoData,
                FLAG_END,
                1,
                &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            ))
            .unwrap();
        let first = [0_u8; 8];
        let mut first_chunk = vec![0, 0, 0, 0];
        first_chunk.extend_from_slice(&first);
        assert_eq!(
            session.accept(frame(FrameKind::OverlayData, 0, 1, &first_chunk)),
            Ok(SessionAction::None)
        );
        let last = [8, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        let SessionAction::VideoReady { overlay, .. } = session
            .accept(frame(FrameKind::OverlayData, FLAG_END, 1, &last))
            .unwrap()
        else {
            panic!("incomplete overlay");
        };
        assert_eq!(overlay[..8], first);
        assert_eq!(overlay[8..], last[4..]);
        let mut second = video_meta(1, 3_600);
        second.picture_flags = VideoFrame::HAS_DVD_OVERLAY;
        let mut second_header = second.encode().to_vec();
        second_header.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0]);
        session
            .accept(frame(FrameKind::VideoFrame, 0, 2, &second_header))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoData,
                FLAG_END,
                2,
                &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            ))
            .unwrap();
        let SessionAction::VideoReady {
            overlay: reused, ..
        } = session
            .accept(frame(
                FrameKind::OverlayReuse,
                FLAG_END,
                2,
                &1_u32.to_le_bytes(),
            ))
            .unwrap()
        else {
            panic!("overlay reuse did not complete the picture");
        };
        assert_eq!(reused, overlay);

        session
            .accept(frame(FrameKind::VideoFrame, 0, 3, &second_header))
            .unwrap();
        assert_eq!(session.recover_after_drop().unwrap().units, 1);
        assert_eq!(session.take_overlay_refresh_request(), Some(1));
        assert_eq!(session.take_overlay_refresh_request(), None);

        session
            .accept(frame(FrameKind::VideoFrame, 0, 4, &second_header))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoData,
                FLAG_END,
                4,
                &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            ))
            .unwrap();
        assert!(matches!(
            session.accept(frame(
                FrameKind::OverlayReuse,
                FLAG_END,
                4,
                &3_u32.to_le_bytes(),
            )),
            Ok(SessionAction::LostCredit(_))
        ));
        assert_eq!(session.take_overlay_refresh_request(), None);

        session
            .accept(frame(FrameKind::VideoFrame, 0, 5, &second_header))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoData,
                FLAG_END,
                5,
                &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            ))
            .unwrap();
        let mut full = vec![0, 0, 0, 0];
        full.extend_from_slice(&overlay);
        assert!(matches!(
            session.accept(frame(FrameKind::OverlayData, FLAG_END, 5, &full)),
            Ok(SessionAction::VideoReady { .. })
        ));
        assert_eq!(session.take_overlay_refresh_request(), None);

        session
            .accept(frame(FrameKind::VideoFrame, 0, 6, &second_header))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoData,
                FLAG_END,
                6,
                &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            ))
            .unwrap();
        assert!(matches!(
            session.accept(frame(
                FrameKind::OverlayReuse,
                FLAG_END,
                6,
                &5_u32.to_le_bytes(),
            )),
            Ok(SessionAction::VideoReady { .. })
        ));
    }

    #[test]
    fn cropped_overlay_restores_position_and_clears_next_picture() {
        let mut session = configured_video_session(2);
        let mut metadata = video_meta(2, 0);
        metadata.picture_flags = VideoFrame::HAS_DVD_OVERLAY;
        let mut header = metadata.encode().to_vec();
        header.extend_from_slice(&[1, 0, 0, 0, 2, 0, 2, 0]);
        assert!(
            session
                .accept(frame(FrameKind::VideoFrame, 0, 1, &header))
                .is_err()
        );
        header[28] = 1;
        session
            .accept(frame(FrameKind::VideoFrame, 0, 1, &header))
            .unwrap();
        session
            .accept(frame(
                FrameKind::VideoData,
                FLAG_END,
                1,
                &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            ))
            .unwrap();
        let SessionAction::VideoReady { overlay, .. } = session
            .accept(frame(
                FrameKind::OverlayData,
                FLAG_END,
                1,
                &[0, 0, 0, 0, 11, 12, 13, 14, 21, 22, 23, 24],
            ))
            .unwrap()
        else {
            panic!("incomplete rectangle")
        };
        assert_eq!(
            overlay,
            [0, 0, 0, 0, 11, 12, 13, 14, 0, 0, 0, 0, 21, 22, 23, 24]
        );
        session
            .accept(frame(
                FrameKind::VideoFrame,
                0,
                2,
                &video_meta(2, 3600).encode(),
            ))
            .unwrap();
        let SessionAction::VideoReady { overlay, .. } = session
            .accept(frame(
                FrameKind::VideoData,
                FLAG_END,
                2,
                &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            ))
            .unwrap()
        else {
            panic!("incomplete clear picture")
        };
        assert!(overlay.is_empty());
    }

    fn push_frame(buffer: &mut Vec<u8>, kind: FrameKind, flags: u16, id: u32, payload: &[u8]) {
        let header = FrameHeader {
            kind,
            flags,
            id,
            payload_len: u32::try_from(payload.len()).unwrap(),
        };
        buffer.extend_from_slice(&header.encode());
        buffer.extend_from_slice(payload);
    }

    fn push_picture(buffer: &mut Vec<u8>, epoch: u32, id: u32, pts_90khz: u64) {
        push_frame(
            buffer,
            FrameKind::VideoFrame,
            0,
            id,
            &video_meta(epoch, pts_90khz).encode(),
        );
        let mut data = [0_u8; 10];
        let length = encode_mmc_data(0, &[10, 20, 30, 40, 50, 60], &mut data).unwrap();
        push_frame(buffer, FrameKind::VideoData, FLAG_END, id, &data[..length]);
    }

    #[derive(Debug, Default)]
    struct Driven {
        resyncs: u64,
        released_video: u32,
        refunded: u32,
        pictures: u32,
        storm: bool,
        fatal: Option<PlaybackProtocolError>,
    }

    /// Mirrors the runtime decode loop's framing and realignment path over an
    /// in-memory stream, driving the same production helpers the loop uses.
    fn drive(session: &mut PlaybackSession, bytes: &[u8]) -> Driven {
        let mut scratch = vec![0_u8; MAX_FRAME_PAYLOAD as usize];
        let mut decoder = FrameDecoder::new(&mut scratch);
        let mut budget = ResyncBudget::new(RESYNC_STORM_LIMIT, RESYNC_STORM_WINDOW);
        let mut result = Driven::default();
        let count = bytes.len();
        let mut offset = 0;
        while offset < count {
            let chunk_start = offset;
            let progress = decoder.push(&bytes[offset..count]);
            offset += progress.consumed;
            let mut drop_from = None;
            match progress.status {
                DecodeStatus::NeedInput => break,
                DecodeStatus::Error(_) => drop_from = Some(chunk_start),
                DecodeStatus::Frame(frame) => match session.accept(frame) {
                    Ok(SessionAction::VideoReady { .. }) => result.pictures += 1,
                    Ok(SessionAction::LostCredit(credit)) => result.refunded += credit.units,
                    Ok(_) => {}
                    Err(error) if error.is_recoverable_drop() => drop_from = Some(offset),
                    Err(error) => {
                        result.fatal = Some(error);
                        return result;
                    }
                },
            }
            if let Some(scan_from) = drop_from {
                if let Some(credit) = session.recover_after_drop() {
                    result.released_video += credit.units;
                }
                decoder.reset();
                result.resyncs += 1;
                if budget.record(Instant::now()) {
                    result.storm = true;
                    return result;
                }
                match scan_next_frame(&bytes[..count], scan_from) {
                    Some(start) => offset = start,
                    None => break,
                }
            }
        }
        result
    }

    #[test]
    fn recover_after_drop_returns_pending_credit_and_admits_the_next_picture() {
        let mut session = configured_video_session(2);
        assert_eq!(
            session.accept(frame(
                FrameKind::VideoFrame,
                0,
                1,
                &video_meta(2, 9_000).encode()
            )),
            Ok(SessionAction::None)
        );
        assert_eq!(
            session.recover_after_drop(),
            Some(Credit {
                stream: CreditStream::Video,
                epoch: 2,
                units: 1,
            })
        );
        assert_eq!(
            session.accept(frame(
                FrameKind::VideoFrame,
                0,
                2,
                &video_meta(2, 12_000).encode()
            )),
            Ok(SessionAction::None)
        );
        let mut data = [0_u8; 10];
        let length = encode_mmc_data(0, &[10, 20, 30, 40, 50, 60], &mut data).unwrap();
        assert!(matches!(
            session.accept(frame(FrameKind::VideoData, FLAG_END, 2, &data[..length])),
            Ok(SessionAction::VideoReady { .. })
        ));
    }

    #[test]
    fn recover_after_drop_without_a_pending_picture_returns_no_credit() {
        let mut session = configured_video_session(2);
        assert_eq!(session.recover_after_drop(), None);
    }

    #[test]
    fn peer_frames_are_expected_unless_ended_or_executing_scsi() {
        use dvd_p4_mmc::{Cdb, MmcRequest};
        let session = PlaybackSession::new();
        assert!(session.expects_peer_frames());
        let mut session = active_session();
        assert!(session.expects_peer_frames());
        let request = WireMmcRequest {
            lun: 0,
            request: MmcRequest::new(
                Cdb::new(&[0x12, 0, 0, 0, 36, 0]).unwrap(),
                DataDirection::FromDrive,
                36,
                10_000,
            ),
        };
        assert!(matches!(
            session.accept(frame(FrameKind::MmcRequest, FLAG_END, 3, &request.encode())),
            Ok(SessionAction::MmcReady { .. })
        ));
        assert!(!session.expects_peer_frames());
        let mut payload = [0_u8; 16];
        let length =
            dvd_p4_companion_protocol::encode_error(ErrorCode::LocalIo, "drive", &mut payload)
                .unwrap();
        session
            .accept(frame(FrameKind::Error, FLAG_END, 0, &payload[..length]))
            .unwrap();
        assert!(!session.expects_peer_frames());
    }

    #[test]
    fn only_complete_queued_video_suspends_peer_watchdog() {
        let mut session = configured_video_session(2);
        assert!(session.expects_peer_frames());
        session
            .accept(frame(
                FrameKind::VideoFrame,
                0,
                1,
                &video_meta(2, 0).encode(),
            ))
            .unwrap();
        assert!(session.expects_peer_frames());
        session
            .accept(frame(
                FrameKind::VideoData,
                FLAG_END,
                1,
                &[0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            ))
            .unwrap();
        assert!(!session.expects_peer_frames());
        session.release_video(1).unwrap();
        assert!(session.expects_peer_frames());
    }

    #[test]
    fn queued_pcm_suspends_peer_watchdog_until_credit_returns() {
        let mut session = active_session();
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &audio_config().encode(),
            ))
            .unwrap();
        assert!(session.expects_peer_frames());
        session
            .accept(frame(
                FrameKind::AudioData,
                FLAG_END,
                1,
                &audio_packet(0, 0),
            ))
            .unwrap();
        assert!(!session.expects_peer_frames());
        session.release_audio(2).unwrap();
        assert!(session.expects_peer_frames());
    }

    #[test]
    fn menu_state_suspends_silence_watchdog_until_input() {
        let mut session = chapter_session();
        session.host_capabilities.features |= dvd_p4_companion_protocol::features::MENU_INPUT;
        let state = MenuState {
            epoch: session.video_epoch().unwrap(),
            menu: true,
            waiting: true,
            unsupported: false,
            count: 2,
            selected: 1,
        };
        assert_eq!(
            session.accept(frame(FrameKind::MenuState, FLAG_END, 0, &state.encode())),
            Ok(SessionAction::MenuState(state))
        );
        assert!(!session.expects_peer_frames());
        assert_eq!(
            session
                .request_nav_input(NavAction::Activate)
                .map(|(id, _)| id),
            Ok(1)
        );
        assert!(!session.expects_peer_frames());
        let active = MenuState {
            waiting: false,
            ..state
        };
        session
            .accept(frame(FrameKind::MenuState, FLAG_END, 0, &active.encode()))
            .unwrap();
        assert!(session.expects_peer_frames());
    }

    #[test]
    fn menu_overlay_chunks_redraw_the_last_picture_and_reject_bad_offsets() {
        let mut session = configured_video_session(3);
        session.host_capabilities.features |= dvd_p4_companion_protocol::features::MENU_INPUT;
        let state = MenuState {
            epoch: 3,
            menu: true,
            waiting: false,
            unsupported: false,
            count: 1,
            selected: 1,
        };
        session
            .accept(frame(FrameKind::MenuState, FLAG_END, 0, &state.encode()))
            .unwrap();
        let mut chunk = [0_u8; 24];
        chunk[..4].copy_from_slice(&3_u32.to_le_bytes());
        chunk[4..12].copy_from_slice(
            &OverlayRect {
                x: 1,
                y: 0,
                width: 1,
                height: 2,
            }
            .encode(),
        );
        chunk[16] = 1;
        chunk[20..].copy_from_slice(&[1, 2, 3, 255]);
        assert_eq!(
            session.accept(frame(FrameKind::MenuOverlay, 0, 0, &chunk)),
            Ok(SessionAction::None)
        );
        chunk[12..16].copy_from_slice(&5_u32.to_le_bytes());
        assert!(
            session
                .accept(frame(FrameKind::MenuOverlay, FLAG_END, 0, &chunk))
                .is_err()
        );
        assert_eq!(session.recover_after_drop(), None);
        chunk[12..16].copy_from_slice(&4_u32.to_le_bytes());
        assert_eq!(
            session.accept(frame(FrameKind::MenuOverlay, FLAG_END, 0, &chunk)),
            Ok(SessionAction::None)
        );

        let mut session = configured_video_session(3);
        session.host_capabilities.features |= dvd_p4_companion_protocol::features::MENU_INPUT;
        session
            .accept(frame(FrameKind::MenuState, FLAG_END, 0, &state.encode()))
            .unwrap();
        chunk[12..16].copy_from_slice(&0_u32.to_le_bytes());
        assert_eq!(
            session.accept(frame(FrameKind::MenuOverlay, 0, 0, &chunk)),
            Ok(SessionAction::None)
        );
        chunk[12..16].copy_from_slice(&4_u32.to_le_bytes());
        chunk[20..].copy_from_slice(&[4, 5, 6, 255]);
        let mut expected = vec![0; 16];
        expected[4..8].copy_from_slice(&[1, 2, 3, 255]);
        expected[12..16].copy_from_slice(&[4, 5, 6, 255]);
        assert_eq!(
            session.accept(frame(FrameKind::MenuOverlay, FLAG_END, 0, &chunk)),
            Ok(SessionAction::MenuOverlay {
                epoch: 3,
                pixels: expected,
                forced: true
            })
        );
        chunk[..4].copy_from_slice(&2_u32.to_le_bytes());
        assert!(
            session
                .accept(frame(FrameKind::MenuOverlay, FLAG_END, 0, &chunk))
                .is_err()
        );
    }

    #[test]
    fn recover_after_drop_discards_a_partial_mmc_transfer() {
        use dvd_p4_mmc::{Cdb, MmcRequest};
        let mut session = active_session();
        let request = WireMmcRequest {
            lun: 0,
            request: MmcRequest::new(
                Cdb::new(&[0x2a, 0, 0, 0, 0, 0, 0, 0, 1, 0]).unwrap(),
                DataDirection::ToDrive,
                4,
                10_000,
            ),
        };
        assert_eq!(
            session.accept(frame(FrameKind::MmcRequest, FLAG_END, 3, &request.encode())),
            Ok(SessionAction::None)
        );
        assert_eq!(session.recover_after_drop(), None);
        let mut chunk = [0_u8; 8];
        let length = encode_mmc_data(0, &[1, 2, 3, 4], &mut chunk).unwrap();
        assert!(matches!(
            session.accept(frame(FrameKind::MmcData, FLAG_END, 3, &chunk[..length])),
            Err(PlaybackProtocolError::InvalidState(_))
        ));
    }

    #[test]
    fn recoverable_drops_are_only_framing_and_continuity() {
        assert!(PlaybackProtocolError::Wire(ProtocolError::BadMagic).is_recoverable_drop());
        assert!(PlaybackProtocolError::InvalidState("x").is_recoverable_drop());
        assert!(!PlaybackProtocolError::UnsupportedCapabilities.is_recoverable_drop());
        assert!(!PlaybackProtocolError::Allocation.is_recoverable_drop());
        assert!(
            !PlaybackProtocolError::Presentation(PresentationError::MissingAudioAnchor)
                .is_recoverable_drop()
        );
    }

    #[test]
    fn scan_next_frame_realigns_past_a_corrupt_header_and_skips_embedded_magic() {
        let mut buffer = vec![0xde, 0xad, 0xbe, 0xef];
        buffer.extend_from_slice(&MAGIC);
        buffer.extend_from_slice(&[0xaa; 12]);
        let target_at = buffer.len();
        push_frame(
            &mut buffer,
            FrameKind::VideoFrame,
            0,
            7,
            &video_meta(2, 9_000).encode(),
        );
        assert_eq!(scan_next_frame(&buffer, 0), Some(target_at));
        assert_eq!(scan_next_frame(&buffer, target_at + 1), None);
    }

    #[test]
    fn resync_budget_flags_only_a_sustained_storm() {
        let mut budget = ResyncBudget::new(2, Duration::from_secs(2));
        let base = Instant::now();
        assert!(!budget.record(base));
        assert!(!budget.record(base + Duration::from_millis(100)));
        assert!(budget.record(base + Duration::from_millis(200)));
        assert!(!budget.record(base + Duration::from_secs(5)));
    }

    #[test]
    fn a_header_boundary_byte_drop_costs_one_picture_and_resumes() {
        let mut stream = Vec::new();
        push_frame(
            &mut stream,
            FrameKind::Hello,
            FLAG_END,
            0,
            &Capabilities::M3.encode(),
        );
        push_frame(
            &mut stream,
            FrameKind::VideoConfig,
            FLAG_END,
            0,
            &video_config(2).encode(),
        );
        push_picture(&mut stream, 2, 1, 9_000);
        let picture_two = stream.len();
        push_picture(&mut stream, 2, 2, 12_000);
        push_picture(&mut stream, 2, 3, 15_000);
        stream.drain(picture_two..picture_two + 4);

        let mut session = PlaybackSession::new();
        let driven = drive(&mut session, &stream);
        assert_eq!(driven.fatal, None);
        assert!(!driven.storm);
        assert_eq!(driven.resyncs, 1);
        assert_eq!(driven.released_video, 0);
        assert_eq!(driven.refunded, 1);
        assert_eq!(driven.pictures, 2);
    }

    #[test]
    fn a_mid_picture_byte_drop_releases_credit_and_resumes() {
        let mut stream = Vec::new();
        push_frame(
            &mut stream,
            FrameKind::Hello,
            FLAG_END,
            0,
            &Capabilities::M3.encode(),
        );
        push_frame(
            &mut stream,
            FrameKind::VideoConfig,
            FLAG_END,
            0,
            &video_config(2).encode(),
        );
        push_frame(
            &mut stream,
            FrameKind::VideoFrame,
            0,
            1,
            &video_meta(2, 9_000).encode(),
        );
        let mut first = [0_u8; 7];
        let first_len = encode_mmc_data(0, &[1, 2, 3], &mut first).unwrap();
        push_frame(&mut stream, FrameKind::VideoData, 0, 1, &first[..first_len]);
        let mut jumped = [0_u8; 7];
        let jumped_len = encode_mmc_data(5, &[4, 5, 6], &mut jumped).unwrap();
        push_frame(
            &mut stream,
            FrameKind::VideoData,
            FLAG_END,
            1,
            &jumped[..jumped_len],
        );
        push_picture(&mut stream, 2, 2, 12_000);

        let mut session = PlaybackSession::new();
        let driven = drive(&mut session, &stream);
        assert_eq!(driven.fatal, None);
        assert!(!driven.storm);
        assert_eq!(driven.resyncs, 1);
        assert_eq!(driven.released_video, 1);
        assert_eq!(driven.refunded, 0);
        assert_eq!(driven.pictures, 1);
    }

    fn audio_config() -> AudioConfig {
        AudioConfig {
            epoch: 1,
            sample_rate: 48_000,
            channels: 2,
            format: SampleFormat::Signed16LittleEndian,
        }
    }

    fn audio_packet(pts_90khz: u64, first_sample: u64) -> [u8; 32] {
        let mut payload = [0_u8; 32];
        encode_audio_data(
            audio_config(),
            pts_90khz,
            first_sample,
            2,
            &[0; 8],
            &mut payload,
        )
        .unwrap();
        payload
    }

    #[test]
    fn a_video_identifier_gap_refunds_the_pictures_the_link_lost() {
        let mut session = configured_video_session(2);
        assert_eq!(
            session.accept(frame(
                FrameKind::VideoFrame,
                0,
                3,
                &video_meta(2, 9_000).encode()
            )),
            Ok(SessionAction::LostCredit(Credit {
                stream: CreditStream::Video,
                epoch: 2,
                units: 2,
            }))
        );
        assert_eq!(session.release_video(1).map(|credit| credit.units), Ok(1));
        assert!(matches!(
            session.release_video(1),
            Err(PlaybackProtocolError::Credit(
                CreditError::OverReleased { .. }
            ))
        ));
    }

    #[test]
    fn a_lost_audio_packet_is_charged_to_the_window_as_silence() {
        let mut session = active_session();
        session
            .accept(frame(
                FrameKind::AudioConfig,
                FLAG_END,
                0,
                &audio_config().encode(),
            ))
            .unwrap();
        assert!(matches!(
            session.accept(frame(
                FrameKind::AudioData,
                FLAG_END,
                1,
                &audio_packet(0, 0)
            )),
            Ok(SessionAction::AudioData(AudioData { frames: 2, .. }))
        ));
        assert!(matches!(
            session.accept(frame(
                FrameKind::AudioData,
                FLAG_END,
                3,
                &audio_packet(11, 6)
            )),
            Ok(SessionAction::AudioData(AudioData {
                frames: 2,
                first_sample: 6,
                ..
            }))
        ));
        assert_eq!(session.release_audio(8).map(|credit| credit.units), Ok(8));
        assert!(matches!(
            session.release_audio(1),
            Err(PlaybackProtocolError::Credit(
                CreditError::OverReleased { .. }
            ))
        ));
    }

    #[test]
    fn an_audio_header_byte_drop_resumes_and_charges_the_lost_samples() {
        let mut stream = Vec::new();
        push_frame(
            &mut stream,
            FrameKind::Hello,
            FLAG_END,
            0,
            &Capabilities::M3.encode(),
        );
        push_frame(
            &mut stream,
            FrameKind::AudioConfig,
            FLAG_END,
            0,
            &audio_config().encode(),
        );
        push_frame(
            &mut stream,
            FrameKind::AudioData,
            FLAG_END,
            1,
            &audio_packet(0, 0),
        );
        let packet_two = stream.len();
        push_frame(
            &mut stream,
            FrameKind::AudioData,
            FLAG_END,
            2,
            &audio_packet(4, 2),
        );
        push_frame(
            &mut stream,
            FrameKind::AudioData,
            FLAG_END,
            3,
            &audio_packet(8, 4),
        );
        push_frame(
            &mut stream,
            FrameKind::AudioData,
            FLAG_END,
            4,
            &audio_packet(11, 6),
        );
        stream.drain(packet_two..packet_two + 4);

        let mut session = PlaybackSession::new();
        let driven = drive(&mut session, &stream);
        assert_eq!(driven.fatal, None);
        assert!(!driven.storm);
        assert_eq!(driven.resyncs, 1);
        assert_eq!(session.release_audio(8).map(|credit| credit.units), Ok(8));
        assert!(matches!(
            session.release_audio(1),
            Err(PlaybackProtocolError::Credit(
                CreditError::OverReleased { .. }
            ))
        ));
    }

    #[test]
    fn a_sustained_drop_storm_is_reported_as_fatal() {
        let mut stream = Vec::new();
        push_frame(
            &mut stream,
            FrameKind::Hello,
            FLAG_END,
            0,
            &Capabilities::M3.encode(),
        );
        let mut samples = [0_u8; 32];
        for id in 1..=12 {
            let length = encode_audio_data(audio_config(), 0, 0, 2, &[0; 8], &mut samples).unwrap();
            push_frame(
                &mut stream,
                FrameKind::AudioData,
                FLAG_END,
                id,
                &samples[..length],
            );
        }

        let mut session = PlaybackSession::new();
        let driven = drive(&mut session, &stream);
        assert!(driven.storm);
        assert_eq!(driven.resyncs, u64::from(RESYNC_STORM_LIMIT) + 1);
        assert_eq!(driven.pictures, 0);
    }
}
