//! P4 playback pipeline. Drive and presentation backends own device access.
#[path = "playback_dts.rs"]
mod playback_dts;
use playback_dts::LinkDtsState;

use crate::{
    idct_pie::PieQ15InverseDct,
    motion_pie::PieMotionCompensation,
    psram::{Ac3Workspace, PsramBuffer, PsramCaptionScreens, PsramFrameFactory},
    quant_pie::PieInverseQuantization,
};
use dvd_p4_dvd_ifo::{
    AudioCodec, AudioStream, Cell, LinearTitle, TitleSet, VideoManager, locate_vob,
};
use dvd_p4_dvd_lpcm::{
    BYTES_PER_SAMPLE_FRAME, Decoder as LpcmDecoder, PacketHeader as LpcmPacketHeader,
};
use dvd_p4_frame_pool::{FramePool, PooledFrame};
use dvd_p4_mmc::{
    DataDirection, DvdMmcDevice, MmcCompletion, MmcDeviceError, MmcRequest, MmcTransport, commands,
};
use dvd_p4_mpeg_ps::{
    Event as PsEvent, MAX_UNIT_BYTES, ProgramStreamParser, Status as PsStatus, VideoPtsAssociator,
};
use dvd_p4_mpeg2::{
    DecodeLimits, DecodeProfiler, DecodeStatus, DecodedFrame, FinishProgress, FrameLayout,
    FrameStore, InverseDctKernel, InverseQuantizationKernel, MotionCompensationKernel,
    Mpeg2Decoder, VideoEvent, VideoFormat,
};
use dvd_p4_playback::{audio::Ac3Packets, navigation::Domain, video_format, vob_route};
use dvd_p4_player_core::control::PlaybackControl;
use dvd_p4_player_core::presentation::{
    AudioConfig, AudioData, AudioEnd, SampleFormat, VideoConfig, VideoFrame,
};
use dvd_p4_player_core::{PresentationError, VideoTimeline};
use dvd_p4_udf::{UdfError, UdfFile, UdfReader};
#[cfg(feature = "playback-profile")]
use std::sync::atomic::{AtomicU32, Ordering};
use std::{
    collections::VecDeque,
    fmt, io,
    sync::{
        Arc, Weak,
        mpsc::{self, Receiver, Sender, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(not(feature = "playback-profile"))]
type PlaybackProfiler = dvd_p4_mpeg2::NoopDecodeProfiler;
#[cfg(feature = "playback-profile")]
type PlaybackProfiler = crate::cycles::PlaybackProfiler;

#[cfg(feature = "playback-profile")]
pub(super) static VIDEO_COMMAND_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static AUDIO_COMMAND_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static FRAME_BUFFER_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static VIDEO_TRANSMIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static AUDIO_TRANSMIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static VIDEO_CREDIT_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static AUDIO_CREDIT_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);

// Link tasks can move between cores. Measure waits with a monotonic clock,
// and accumulate microseconds so a long stall cannot wrap a cycle counter.
#[cfg(feature = "playback-profile")]
pub(super) fn record_profile_elapsed(counter: &AtomicU32, started: Instant) {
    let micros = u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX);
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(micros))
    });
}

#[cfg(feature = "playback-profile")]
static AC3_DECODE_MICROS: AtomicU32 = AtomicU32::new(0);

#[cfg(feature = "playback-profile")]
static INPUT_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static AUDIO_BUFFER_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);

#[path = "playback_metadata.rs"]
mod playback_metadata;

#[path = "playback_seek.rs"]
mod playback_seek;
use playback_seek::DecodeStart;

// The decoder holds its own reference/reorder working set plus every frame in
// flight to the transmit thread, so the pool must cover both.
const FRAME_POOL_CAPACITY: usize = 40;
const PTS_ASSOCIATION_CAPACITY: usize = 16;
const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_PACKET_BUFFER_COUNT: usize = COMMAND_CHANNEL_DEPTH + 2;
const AUDIO_EXACT_TICKS_PER_SAMPLE: u64 = 15;
const MEDIA_RETRY_INTERVAL: Duration = Duration::from_secs(2);
// One remote MMC round trip per read; matches the deployed Linux SG_IO data
// limit so the host issues exactly one READ(12) per request.
const VOB_READ_SECTORS: u32 = 32;
const VOB_READ_BYTES: usize = VOB_READ_SECTORS as usize * 2_048;
// Read-ahead sector batches queued from the link thread to the decoder, and the
// recycled buffers that carry them. Depth sets how far reads run ahead.
const SECTOR_CHANNEL_DEPTH: usize = 2;
const SECTOR_BUFFER_COUNT: usize = SECTOR_CHANNEL_DEPTH + 2;
// Decoded frames queued from the decoder to the link transmitter.
// A DVD video frame is commonly accompanied by several LPCM PES packets. The
// queue must span multiple complete A/V groups or the decode task repeatedly
// blocks behind the link task and the two cores cannot overlap their work.
const COMMAND_CHANNEL_DEPTH: usize = 16;
// The link task runs the UDF reader (a two-sector directory window plus sector
// scratch) and the transmit path, so it needs the same headroom as the main
// decode task.
#[cfg(target_os = "espidf")]
const LINK_THREAD_STACK: usize = 48 * 1024;
// Host debug builds retain large parser temporaries on the stack. Use the
// normal host thread budget; this does not validate the ESP stack budget.
#[cfg(not(target_os = "espidf"))]
const LINK_THREAD_STACK: usize = 2 * 1024 * 1024;
// Decode outranks the link task so the decoder keeps its core and the floating
// link task is scheduled onto the other core, giving true overlap. Both stay
// low enough to yield to system and USB service tasks.
pub(super) const DECODE_TASK_PRIORITY: u32 = 2;
const LINK_TASK_PRIORITY: u32 = 1;
// The decoder yields while a pooled frame buffer is in flight to the transmit
// task; it sleeps only as a rare fallback because the 100 Hz tick rounds a
// sub-tick sleep up to 10 ms.
const FRAME_WAIT_MAX_ITERS: u32 = 200_000;
const FRAME_WAIT_SLEEP_EVERY: u32 = 64;
const FRAME_WAIT_SLEEP: Duration = Duration::from_millis(2);

#[derive(Debug)]
pub(super) enum BackendError {
    SelectionChanged,
    Io(io::Error),
    Malformed(String),
    InvalidState(&'static str),
    Peer(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SelectionChanged => write!(formatter, "chapter selection changed"),
            Self::Io(error) => write!(formatter, "P4 link I/O failed: {error}"),
            Self::Malformed(error) => write!(formatter, "invalid backend data: {error}"),
            Self::InvalidState(message) => write!(formatter, "host protocol violation: {message}"),
            Self::Peer(error) => write!(formatter, "peer error: {error}"),
        }
    }
}

impl std::error::Error for BackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::SelectionChanged | Self::Malformed(_) | Self::InvalidState(_) | Self::Peer(_) => {
                None
            }
        }
    }
}

impl From<io::Error> for BackendError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Drive access may share a connection with output. The split request permits
/// output work while a remote drive read is pending. A local backend may finish
/// the request synchronously and retain its completion until `finish_mmc`.
pub(super) trait DriveBackend: MmcTransport<Error = BackendError> {
    fn begin_mmc(&mut self, request: MmcRequest, data: &[u8]) -> Result<u32, BackendError>;
    fn finish_mmc(
        &mut self,
        token: u32,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, BackendError>;
}

/// Presentation adapter for the platform pipeline. Storage and
/// backpressure units are independent of the companion wire encoding.
pub(super) trait OutputBackend {
    fn finish_audio(&mut self, end: AudioEnd) -> Result<(), BackendError>;
    fn configure_silent(&mut self, epoch: u32) -> Result<(), BackendError>;
    fn configure_audio(&mut self, config: AudioConfig) -> Result<(), BackendError>;
    fn configure_video(&mut self, config: VideoConfig) -> Result<(), BackendError>;
    fn send_audio(&mut self, pts: u64, first: u64, samples: &[u8]) -> Result<(), BackendError>;
    fn send_video(
        &mut self,
        frame: VideoFrame,
        layout: FrameLayout,
        storage: &[u8],
        captions: Option<&[dvd_p4_cea608::Screen; 4]>,
        overlay: &[u8],
    ) -> Result<(), BackendError>;
    fn audio_capacity(&self) -> u32;
    fn video_capacity(&self) -> u32;
    fn audio_packet_frames(&self) -> usize;
    fn finish(&mut self) -> Result<(), BackendError>;
    fn stall_millis(&self) -> u32;
}

/// Input and control port. Display and audio sinks do not own player state.
/// A shared-link adapter may implement this port alongside drive and output.
pub(super) trait ControlBackend {
    /// Changes whenever drive completion leaves retained disc data uncertain.
    fn media_generation(&self) -> u64 {
        0
    }
    fn control(&self) -> &PlaybackControl;
    fn control_mut(&mut self) -> &mut PlaybackControl;
    fn receive_async(&mut self) -> Result<(), BackendError>;
    /// Returns one menu button command received from the host.
    fn take_menu_button(&mut self) -> Option<u8> {
        None
    }
    /// Reports an indefinite menu still to the host.
    fn menu_waiting(&mut self, _count: u8, _preferred: u8) -> Result<(), BackendError> {
        Ok(())
    }
    fn report_selection(&mut self, token: u32, applied: bool) -> Result<(), BackendError>;
    fn next_av_epoch(&self) -> Result<u32, BackendError> {
        self.control()
            .next_epoch()
            .map_err(|_| BackendError::InvalidState("A/V epoch overflow"))
    }
    fn check_selection(&self) -> Result<(), BackendError> {
        if self.control().restart_pending() {
            Err(BackendError::SelectionChanged)
        } else {
            Ok(())
        }
    }
}

pub(super) trait PlaybackBackend:
    DriveBackend + OutputBackend + ControlBackend + Send + 'static
{
}
impl<T: DriveBackend + OutputBackend + ControlBackend + Send + 'static> PlaybackBackend for T {}

/// Borrows engine-owned state for one device operation. A multiplexed adapter
/// can process commands while waiting for drive data or output capacity.
pub(super) trait SessionAdapter {
    fn audio_capacity(&self) -> u32;
    fn video_capacity(&self) -> u32;
    fn audio_packet_frames(&self) -> usize;
    fn stall_millis(&self) -> u32;
    fn bind<'a>(
        &'a mut self,
        control: &'a mut PlaybackControl,
    ) -> impl DriveBackend + OutputBackend + ControlBackend + 'a;
}

/// Session state outlives individual adapter operations and decoder restarts.
/// Adapters retain device resources; they borrow player state only while bound.
pub(super) struct PlaybackSession<B> {
    backend: B,
    control: PlaybackControl,
    first_play: bool,
    media_generation: u64,
    seek_cache: playback_seek::Cache,
    metadata: playback_metadata::Cache,
}

impl<B> PlaybackSession<B> {
    pub(super) const fn new(backend: B, control: PlaybackControl) -> Self {
        Self {
            backend,
            control,
            first_play: false,
            media_generation: 0,
            seek_cache: playback_seek::Cache::new(),
            metadata: playback_metadata::Cache::new(),
        }
    }

    pub(super) fn with_first_play(mut self, first_play: bool) -> Self {
        self.first_play = first_play;
        self
    }
}

impl<B> PlaybackSession<B> {
    fn note_drive_completion(&mut self, result: &Result<MmcCompletion, BackendError>) {
        if !result.as_ref().is_ok_and(MmcCompletion::is_good) {
            self.media_generation = self.media_generation.wrapping_add(1);
            self.seek_cache.clear();
            self.metadata.clear();
        }
    }
}

impl<B: SessionAdapter> MmcTransport for PlaybackSession<B> {
    type Error = BackendError;
    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, BackendError> {
        let result = self.backend.bind(&mut self.control).execute(request, data);
        self.note_drive_completion(&result);
        result
    }
}

impl<B: SessionAdapter> DriveBackend for PlaybackSession<B> {
    fn begin_mmc(&mut self, request: MmcRequest, data: &[u8]) -> Result<u32, BackendError> {
        self.backend
            .bind(&mut self.control)
            .begin_mmc(request, data)
    }
    fn finish_mmc(
        &mut self,
        token: u32,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, BackendError> {
        let result = self
            .backend
            .bind(&mut self.control)
            .finish_mmc(token, request, data);
        self.note_drive_completion(&result);
        result
    }
}

impl<B: SessionAdapter> OutputBackend for PlaybackSession<B> {
    fn finish_audio(&mut self, end: AudioEnd) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).finish_audio(end)
    }
    fn configure_silent(&mut self, epoch: u32) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).configure_silent(epoch)
    }
    fn configure_audio(&mut self, config: AudioConfig) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).configure_audio(config)
    }
    fn configure_video(&mut self, config: VideoConfig) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).configure_video(config)
    }
    fn send_audio(&mut self, pts: u64, first: u64, samples: &[u8]) -> Result<(), BackendError> {
        self.backend
            .bind(&mut self.control)
            .send_audio(pts, first, samples)
    }
    fn send_video(
        &mut self,
        frame: VideoFrame,
        layout: FrameLayout,
        storage: &[u8],
        captions: Option<&[dvd_p4_cea608::Screen; 4]>,
        overlay: &[u8],
    ) -> Result<(), BackendError> {
        self.backend
            .bind(&mut self.control)
            .send_video(frame, layout, storage, captions, overlay)
    }
    fn audio_capacity(&self) -> u32 {
        self.backend.audio_capacity()
    }
    fn video_capacity(&self) -> u32 {
        self.backend.video_capacity()
    }
    fn audio_packet_frames(&self) -> usize {
        self.backend.audio_packet_frames()
    }
    fn finish(&mut self) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).finish()
    }
    fn stall_millis(&self) -> u32 {
        self.backend.stall_millis()
    }
}

impl<B: SessionAdapter> ControlBackend for PlaybackSession<B> {
    fn media_generation(&self) -> u64 {
        self.media_generation
    }
    fn control(&self) -> &PlaybackControl {
        &self.control
    }
    fn control_mut(&mut self) -> &mut PlaybackControl {
        &mut self.control
    }
    fn receive_async(&mut self) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).receive_async()
    }
    fn take_menu_button(&mut self) -> Option<u8> {
        self.backend.bind(&mut self.control).take_menu_button()
    }
    fn menu_waiting(&mut self, count: u8, preferred: u8) -> Result<(), BackendError> {
        self.backend
            .bind(&mut self.control)
            .menu_waiting(count, preferred)
    }
    fn report_selection(&mut self, token: u32, applied: bool) -> Result<(), BackendError> {
        self.backend
            .bind(&mut self.control)
            .report_selection(token, applied)
    }
}

/// Why a session attempt stopped, split by whether the link can be reused.
#[derive(Debug)]
pub(super) enum SessionFailure {
    /// The host link or protocol failed; this session generation is over.
    Link(BackendError),
    /// The disc or its contents could not be played over an intact link.
    Media(String),
    /// The selected title cannot use the supported chapter route.
    Selection(String),
    /// One unit of the stream was unreadable or corrupt; the pipeline can
    /// resume at the next sequence header.
    Stream(String),
}

impl fmt::Display for SessionFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link(error) => write!(formatter, "link: {error}"),
            Self::Stream(error) => write!(formatter, "stream: {error}"),
            Self::Selection(error) => write!(formatter, "selection: {error}"),
            Self::Media(error) => write!(formatter, "media: {error}"),
        }
    }
}

impl From<BackendError> for SessionFailure {
    fn from(error: BackendError) -> Self {
        Self::Link(error)
    }
}

impl From<String> for SessionFailure {
    fn from(error: String) -> Self {
        Self::Media(error)
    }
}

fn device_failure(context: &str, error: MmcDeviceError<BackendError>) -> SessionFailure {
    match error {
        MmcDeviceError::Transport(error) => SessionFailure::Link(error),
        error => SessionFailure::Media(format!("{context}: {error:?}")),
    }
}

fn udf_failure(context: &str, error: UdfError<MmcDeviceError<BackendError>>) -> SessionFailure {
    match error {
        UdfError::Device(error) => device_failure(context, error),
        error => SessionFailure::Media(format!("{context}: {error:?}")),
    }
}

pub(super) fn run_session<B: SessionAdapter + Send + 'static>(
    mut transport: PlaybackSession<B>,
) -> Result<VideoPlaybackReport, SessionFailure> {
    if transport.first_play {
        return run_navigation_session(transport);
    }
    loop {
        let (returned, result) = run_pipeline(transport);
        transport = returned;
        let result = result.and_then(|report| {
            transport
                .finish()
                .map(|()| report)
                .map_err(SessionFailure::from)
        });
        match result {
            Err(SessionFailure::Link(BackendError::SelectionChanged)) => {
                let request = transport
                    .control_mut()
                    .take_restart()
                    .expect("pending chapter command");
                log::info!(
                    "playback_proxy playback_restart request={} chapter={}",
                    request.token,
                    request.selection.chapter
                );
            }
            Ok(report) => return Ok(report),
            Err(SessionFailure::Media(error) | SessionFailure::Stream(error)) => {
                transport.seek_cache.clear();
                transport.metadata.clear();
                log::warn!("playback_proxy waiting_for_media error={error}");
                thread::sleep(MEDIA_RETRY_INTERVAL);
            }
            Err(error) => return Err(error),
        }
    }
}

fn load_navigator<B: SessionAdapter + Send + 'static>(
    transport: &mut PlaybackSession<B>,
) -> Result<
    (
        dvd_p4_playback::navigation::Navigator<playback_metadata::IfoBytes>,
        u64,
    ),
    SessionFailure,
> {
    let mut metadata = std::mem::take(&mut transport.metadata);
    let result = (|| {
        let drive = DvdMmcDevice::probe(&mut *transport)
            .map_err(|error| device_failure("drive probe", error))?;
        let mut udf = UdfReader::mount(drive).map_err(|error| udf_failure("UDF mount", error))?;
        let manager = metadata.load(&mut udf, 0)?;
        let count = VideoManager::parse(manager.as_ref())
            .map_err(|error| SessionFailure::Selection(format!("VMG: {error:?}")))?
            .title_set_count();
        let mut sets = Vec::with_capacity(usize::from(count));
        for set in 1..=count {
            let set = u8::try_from(set)
                .map_err(|_| SessionFailure::Selection("too many title sets".into()))?;
            sets.push(metadata.load(&mut udf, set)?);
        }
        let generation = udf.device_mut().transport_mut().media_generation();
        let navigator =
            dvd_p4_playback::navigation::Navigator::from_metadata(manager, sets, 2 * 1024 * 1024)
                .map_err(|error| SessionFailure::Selection(format!("DVD navigation: {error}")))?;
        Ok((navigator, generation))
    })();
    transport.metadata = metadata;
    result
}

fn run_navigation_session<B: SessionAdapter + Send + 'static>(
    mut transport: PlaybackSession<B>,
) -> Result<VideoPlaybackReport, SessionFailure> {
    let (mut navigator, generation) = load_navigator(&mut transport)?;
    // The start request is a user stream preference. DVD VM commands can
    // replace this register before the first title route is resolved.
    let requested_audio = transport.control().audio_track();
    if (1..=8).contains(&requested_audio) {
        navigator.machine.system[1] = requested_audio - 1;
    }
    let mut route = navigator
        .start()
        .map_err(|error| SessionFailure::Selection(format!("DVD first-play: {error}")))?
        .ok_or_else(|| SessionFailure::Selection("first-play has no video route".into()))?;
    let mut audio_preference_pending = requested_audio != 1;
    let mut total = VideoPlaybackReport::default();
    for _ in 0..1024 {
        if audio_preference_pending && matches!(route.position.domain, Domain::Title(_)) {
            navigator.machine.system[1] = requested_audio - 1;
            route = navigator.route().map_err(|error| {
                SessionFailure::Selection(format!("requested DVD audio route: {error}"))
            })?;
            audio_preference_pending = false;
        }
        let preferred_button = (navigator.machine.system[8] >> 10) as u8;
        log::info!(
            "playback_proxy navigation domain={:?} pgc={} cell={} title={} chapter={} audio_register={} audio={:?}",
            route.position.domain,
            route.position.pgc,
            route.position.first_cell,
            route.position.title,
            route.position.chapter,
            navigator.machine.system[1],
            route.audio
        );
        let (returned, result) = run_pipeline_route(
            transport,
            Some(ResolvedRoute {
                preferred_button,
                generation,
                route: route.clone(),
            }),
        );
        transport = returned;
        let report = result?;
        total.vob_files = total.vob_files.max(report.vob_files);
        total.frames = total.frames.saturating_add(report.frames);
        total.dropped_frames = total.dropped_frames.saturating_add(report.dropped_frames);
        total.private_packets = total.private_packets.saturating_add(report.private_packets);
        total.audio_frames = total.audio_frames.saturating_add(report.audio_frames);
        let next = if let Some(command) = report.forced_action {
            log::info!("playback_proxy forced_menu_action={command:02x?}");
            navigator.activate(command)
        } else {
            let still = navigator.still(&route).map_err(|error| {
                SessionFailure::Selection(format!("DVD still duration: {error}"))
            })?;
            if still == 255 {
                transport.menu_waiting(report.menu_button_count, preferred_button)?;
            }
            let deadline = (still != 0 && still != 255)
                .then(|| Instant::now() + Duration::from_secs(u64::from(still)));
            let button = loop {
                if let Some(button) = transport.take_menu_button() {
                    break Some(button);
                }
                if still == 0 || deadline.is_some_and(|end| Instant::now() >= end) {
                    break None;
                }
                transport.receive_async()?;
            };
            if let Some(button) = button {
                let selected = if button == 0 {
                    if (1..=report.menu_button_count).contains(&preferred_button) {
                        preferred_button
                    } else {
                        1
                    }
                } else {
                    button
                };
                let command = report
                    .menu_buttons
                    .filter(|_| (1..=report.menu_button_count).contains(&selected))
                    .map(|buttons| buttons[usize::from(selected - 1)])
                    .ok_or_else(|| {
                        SessionFailure::Selection(format!(
                            "menu button {selected} is not present in NAV"
                        ))
                    })?;
                log::info!("playback_proxy menu_button={selected} action={command:02x?}");
                navigator.activate(command)
            } else {
                navigator.end(&route)
            }
        }
        .map_err(|error| SessionFailure::Selection(format!("DVD navigation: {error}")))?;
        let Some(next) = next else {
            transport.finish()?;
            return Ok(total);
        };
        route = next;
    }
    Err(SessionFailure::Selection(
        "DVD navigation exceeded 1024 played routes".into(),
    ))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct VideoPlaybackReport {
    pub(super) vob_files: u8,
    pub(super) seek_anchor: Option<u32>,
    pub(super) frames: u64,
    pub(super) dropped_frames: u64,
    pub(super) private_packets: u64,
    pub(super) audio_frames: u64,
    forced_action: Option<[u8; 8]>,
    menu_button_count: u8,
    menu_buttons: Option<[[u8; 8]; 36]>,
}

type CaptionPipeline = dvd_p4_playback::captions::Pipeline<crate::psram::PsramCaptionDecoder>;

/// Decoded frame handed from the decode task to the link transmitter, keyed by
/// its presentation timestamp so the link task can stamp the current epoch.
struct FrameToSend {
    overlay: Option<Arc<PsramBuffer>>,
    captions: Option<PsramCaptionScreens>,
    pts_90khz: u64,
    duration_90khz: u32,
    layout: FrameLayout,
    picture_flags: u16,
    data_len: u32,
    pooled: PooledFrame<PsramBuffer>,
}

/// Canonical stereo S16LE produced from one DVD LPCM PES payload.
struct AudioToSend {
    buffer: PsramBuffer,
    offset: usize,
    len: usize,
    first_sample: u64,
    first_timestamp_720khz: u64,
}

/// Trims pre-roll PCM and rebases the first retained sample to zero. Decoders
/// still process every preceding packet to reconstruct codec state.
fn trim_audio(
    audio: &mut AudioToSend,
    target: Option<u64>,
    base: &mut Option<u64>,
) -> Result<bool, SessionFailure> {
    if target.is_none() {
        return Ok(true);
    }
    let skip = dvd_p4_playback::preroll::audio_skip(
        audio.first_timestamp_720khz,
        audio.len / BYTES_PER_SAMPLE_FRAME,
        target,
    );
    if skip == audio.len / BYTES_PER_SAMPLE_FRAME {
        return Ok(false);
    }
    let bytes = skip * BYTES_PER_SAMPLE_FRAME;
    audio.offset += bytes;
    audio.len -= bytes;
    audio.first_timestamp_720khz = audio
        .first_timestamp_720khz
        .checked_add(skip as u64 * 15)
        .ok_or_else(|| "pre-roll timestamp overflow".to_owned())?;
    let sample = audio
        .first_sample
        .checked_add(skip as u64)
        .ok_or_else(|| "pre-roll sample overflow".to_owned())?;
    audio.first_sample = sample
        .checked_sub(*base.get_or_insert(sample))
        .ok_or_else(|| "pre-roll sample regression".to_owned())?;
    Ok(true)
}

/// One-way instruction from the decode task to the link task.
enum LinkCommand {
    /// Input storage is available even when pre-roll emits no presentation.
    InputConsumed,
    /// Open a new A/V epoch for this format (first format or a discontinuity).
    NewFormat(VideoFormat),
    /// Transmit decoded LPCM under receiver credit, then recycle its buffer.
    Audio(AudioToSend),
    DtsPacket {
        payload: Vec<u8>,
        pts_90khz: Option<u64>,
    },
    DtsReset,
    /// All selected PCM has been produced for the current epoch.
    AudioEnd,
    /// Transmit a decoded frame under receiver credit.
    Frame(FrameToSend),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SubtitleRoute {
    navigation: Option<NavigationOverlay>,
    stream: Option<u8>,
    palette: [u32; 16],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NavigationOverlay {
    preferred_button: u8,
    subtitles_enabled: bool,
}

#[derive(Clone, Copy)]
struct NavigationRead {
    sector: u32,
    cell: Cell,
}

#[derive(Default)]
struct SubtitleState {
    route: Option<SubtitleRoute>,
    pipeline: Option<dvd_p4_playback::overlay::SubtitlePipeline>,
    codes: Option<PsramBuffer>,
    current: Option<Arc<PsramBuffer>>,
    live: Vec<Weak<PsramBuffer>>,
    forced_action: Option<[u8; 8]>,
    menu_button_count: u8,
    menu_buttons: Option<[[u8; 8]; 36]>,
}
impl SubtitleState {
    fn reset(&mut self) -> Result<(), SessionFailure> {
        if let Some(route) = self.route.take() {
            self.configure(route)?;
        }
        Ok(())
    }

    fn configure(&mut self, route: SubtitleRoute) -> Result<(), SessionFailure> {
        if self.route == Some(route) {
            return Ok(());
        }
        self.pipeline = Some(
            dvd_p4_playback::overlay::SubtitlePipeline::with_nav_limit(route.stream, 128 * 1024, 8)
                .map_err(|e| format!("subtitle route: {e}"))?,
        );
        self.route = Some(route);
        self.current = None;
        Ok(())
    }
    fn push(&mut self, pts: Option<u64>, payload: &[u8]) -> Result<(), SessionFailure> {
        if let Some(pipeline) = &mut self.pipeline {
            pipeline
                .push(pts, payload)
                .map_err(|e| SessionFailure::Stream(format!("subtitle packet: {e}")))?;
        }
        Ok(())
    }
    fn navigation_sector(
        &mut self,
        bytes: &[u8],
        sector: u32,
        cell: Cell,
    ) -> Result<(), SessionFailure> {
        if let Some(nav) = dvd_p4_dvd_menu::nav::Nav::sector(bytes)
            .map_err(|e| SessionFailure::Stream(format!("NAV packet: {e:?}")))?
        {
            if nav.sector != sector
                || nav.end_sector > cell.last_sector.0
                || nav.vob != cell.vob_id
                || nav.cell != cell.cell_id
            {
                return Err(SessionFailure::Selection(
                    "NAV/IFO cell address mismatch".into(),
                ));
            }
            self.pipeline
                .as_mut()
                .ok_or_else(|| "missing navigation overlay".to_owned())?
                .push_nav(nav.clone())
                .map_err(|e| SessionFailure::Selection(format!("NAV queue: {e}")))?;
            self.menu_button_count = nav.highlights.count;
            self.menu_buttons = (nav.highlights.count != 0)
                .then(|| std::array::from_fn(|index| nav.highlights.buttons[index].command));
        }
        Ok(())
    }

    fn advance(&mut self, pts: u64) -> Result<(), SessionFailure> {
        if let Some(pipeline) = &mut self.pipeline {
            pipeline.align_pts(pts);
            let preferred = self
                .route
                .and_then(|r| r.navigation)
                .map_or(1, |n| n.preferred_button);
            if let Some(command) = pipeline.update(pts, preferred) {
                self.forced_action.get_or_insert(command);
            }
        }
        Ok(())
    }

    fn picture(
        &mut self,
        pts: u64,
        size: (u16, u16),
    ) -> Result<(Option<Arc<PsramBuffer>>, bool), SessionFailure> {
        self.advance(pts)?;
        let Some(pipeline) = &mut self.pipeline else {
            return Ok((None, false));
        };
        if !pipeline
            .visible(pts)
            .map_err(|e| format!("subtitle state: {e}"))?
        {
            self.current = None;
            return Ok((None, false));
        }
        let enabled = self
            .route
            .and_then(|r| r.navigation)
            .is_none_or(|n| n.subtitles_enabled)
            || pipeline.highlight_active(pts);
        let palette = self
            .route
            .ok_or_else(|| "missing subtitle route".to_owned())?
            .palette;
        if self.current.is_none()
            || pipeline
                .needs_render(pts, size, &palette, false, enabled)
                .map_err(|e| format!("subtitle cache: {e}"))?
        {
            if self.codes.is_none() {
                self.codes = Some(
                    PsramBuffer::try_allocate(720 * 576)
                        .map_err(|e| format!("subtitle scratch: {e}"))?,
                );
            }
            loop {
                self.live.retain(|buffer| buffer.strong_count() != 0);
                if self.live.len() < 4 {
                    break;
                }
                // The link task releases queued pictures independently. A closed
                // command receiver drops those references and also ends this wait.
                thread::sleep(Duration::from_millis(1));
            }
            let mut pixels =
                PsramBuffer::try_allocate(usize::from(size.0) * usize::from(size.1) * 4)
                    .map_err(|e| format!("subtitle canvas: {e}"))?;
            pipeline
                .render_into(
                    pts,
                    size,
                    &palette,
                    false,
                    enabled,
                    pixels.as_mut(),
                    self.codes
                        .as_mut()
                        .expect("subtitle scratch allocated")
                        .as_mut(),
                )
                .map_err(|e| SessionFailure::Stream(format!("subtitle render: {e}")))?;
            let pixels = Arc::new(pixels);
            self.live.push(Arc::downgrade(&pixels));
            self.current = Some(pixels);
        }
        let forced = pipeline
            .forced(pts)
            .map_err(|e| format!("subtitle forced state: {e}"))?;
        Ok((
            self.current.clone(),
            forced || pipeline.highlight_active(pts),
        ))
    }
}

/// One read-ahead batch of VOB sectors carried on a recycled PSRAM buffer.
struct SectorBatch {
    source_offset: u64,
    navigation: Option<NavigationRead>,
    subtitles: SubtitleRoute,
    audio: Option<AudioStream>,
    buffer: PsramBuffer,
    len: usize,
    /// The drive could not read this unit; the decoders must resync.
    gap: bool,
}

/// Stream resyncs tolerated inside `STREAM_FAULT_WINDOW` before the media is
/// declared unplayable.
const STREAM_FAULT_LIMIT: usize = 8;
const STREAM_FAULT_WINDOW: Duration = Duration::from_secs(10);

/// Link-task tallies folded into the combined report.
#[derive(Clone, Copy, Debug, Default)]
struct LinkReport {
    vob_files: u8,
    seek_anchor: Option<u32>,
    frames: u64,
    dropped_frames: u64,
    audio_frames: u64,
    dts_core_frames: u64,
    dts_decode_us: u64,
    dts_header_us: u64,
    dts_parse_us: u64,
    dts_dequantize_us: u64,
    dts_reconstruction_us: u64,
    dts_synthesis_us: u64,
    dts_mix_us: u64,
    video_credit_wait_ms: u64,
}

/// A single video-credit wait this long is reported.
const VIDEO_CREDIT_WAIT_REPORT: Duration = Duration::from_secs(1);

/// Decode-task tallies folded into the combined report.
#[derive(Clone, Copy, Debug, Default)]
struct DecodeReport {
    private_packets: u64,
    forced_action: Option<[u8; 8]>,
    menu_button_count: u8,
    menu_buttons: Option<[[u8; 8]; 36]>,
}

/// Current A/V epoch kept on the link task.
#[derive(Default)]
struct AvState {
    epoch: u32,
    end_sample: u64,
    dts: Option<LinkDtsState>,
}

/// Bounded owner/recycler for LPCM packet output storage on the decode task.
struct AudioBufferPool<'a> {
    returned: &'a Receiver<PsramBuffer>,
    free: Vec<PsramBuffer>,
    allocated: usize,
}

impl<'a> AudioBufferPool<'a> {
    const fn new(returned: &'a Receiver<PsramBuffer>) -> Self {
        Self {
            returned,
            free: Vec::new(),
            allocated: 0,
        }
    }

    fn take(&mut self, can_wait: bool) -> Result<PsramBuffer, SessionFailure> {
        while let Ok(buffer) = self.returned.try_recv() {
            self.free.push(buffer);
        }
        if let Some(buffer) = self.free.pop() {
            return Ok(buffer);
        }
        if self.allocated < AUDIO_PACKET_BUFFER_COUNT {
            let buffer = PsramBuffer::try_allocate(MAX_UNIT_BYTES).map_err(|error| {
                SessionFailure::Media(format!("LPCM packet buffer allocation failed: {error}"))
            })?;
            self.allocated += 1;
            return Ok(buffer);
        }
        if !can_wait {
            return Err(SessionFailure::Media(
                "LPCM data preceded the video format beyond the bounded packet pool".into(),
            ));
        }
        #[cfg(feature = "playback-profile")]
        let started = Instant::now();
        let result = self
            .returned
            .recv()
            .map_err(|_| SessionFailure::Media("LPCM buffer recycler closed".into()));
        #[cfg(feature = "playback-profile")]
        record_profile_elapsed(&AUDIO_BUFFER_WAIT_MICROS, started);
        result
    }

    fn put(&mut self, buffer: PsramBuffer) {
        self.free.push(buffer);
    }
}

// Keep construction temporaries out of the hot decode call chain.
#[inline(never)]
fn allocate_ac3(channels: u8) -> Result<Box<Ac3Packets<Ac3Workspace>>, SessionFailure> {
    let work = Ac3Workspace::try_allocate().map_err(|e| format!("AC-3 workspace: {e}"))?;
    let packets =
        Ac3Packets::with_workspace(channels, 2, work).map_err(|e| format!("AC-3 buffers: {e}"))?;
    Ok(Box::new(packets))
}

/// Selected LPCM decoder plus packets awaiting the first video configuration.
struct LpcmDecodeState<'a> {
    decoder: Option<LpcmDecoder>,
    ac3: Option<Box<Ac3Packets<Ac3Workspace>>>,

    buffers: AudioBufferPool<'a>,
    pending: Vec<AudioToSend>,
    discarded_unanchored_frames: u64,
    header_disagreements: u64,
    selected: Option<AudioStream>,
    resume_tick: Option<u64>,
    first_kept_sample: Option<u64>,
    end_seen: bool,
    end_sent: bool,
}

impl<'a> LpcmDecodeState<'a> {
    fn new(returned: &'a Receiver<PsramBuffer>, resume_tick: Option<u64>) -> Self {
        Self {
            decoder: None,
            ac3: None,

            buffers: AudioBufferPool::new(returned),
            pending: Vec::with_capacity(AUDIO_PACKET_BUFFER_COUNT),
            discarded_unanchored_frames: 0,
            header_disagreements: 0,
            selected: None,
            resume_tick,
            first_kept_sample: None,
            end_seen: false,
            end_sent: false,
        }
    }

    /// Forgets the selected substream and any audio held back for a video
    /// configuration that never came, returning its buffers to the pool.
    fn discard(&mut self) {
        self.decoder = None;
        self.ac3 = None;
        self.first_kept_sample = None;
        self.end_seen = false;
        self.end_sent = false;
        for audio in self.pending.drain(..) {
            self.buffers.put(audio.buffer);
        }
    }

    fn push_packet(
        &mut self,
        payload: &[u8],
        pts_90khz: Option<u64>,
        video_configured: bool,
        command_tx: &SyncSender<LinkCommand>,
    ) -> Result<(), SessionFailure> {
        let Some(selected) = self.selected else {
            return Ok(());
        };
        if selected.codec == AudioCodec::Ac3 {
            return self.push_ac3(payload, pts_90khz, video_configured, command_tx);
        }
        if selected.codec == AudioCodec::Dts {
            if payload.first().copied() != Some(0x88 + selected.stream_number) {
                return Ok(());
            }
            let mut encoded = Vec::new();
            encoded.try_reserve_exact(payload.len()).map_err(|error| {
                SessionFailure::Media(format!("DTS handoff allocation: {error}"))
            })?;
            encoded.extend_from_slice(payload);
            return send_command(
                command_tx,
                LinkCommand::DtsPacket {
                    payload: encoded,
                    pts_90khz,
                },
            );
        }
        let substream_id = *payload
            .first()
            .ok_or_else(|| SessionFailure::Media("empty private_stream_1 payload".into()))?;
        if self.decoder.is_none() {
            if substream_id != 0xa0 + selected.stream_number {
                return Ok(());
            }
            LpcmPacketHeader::parse(payload).map_err(|error| {
                SessionFailure::Stream(format!("DVD LPCM header failed: {error:?}"))
            })?;
            self.decoder = Some(
                LpcmDecoder::new(substream_id - 0xa0)
                    .map_err(|error| format!("DVD LPCM selection failed: {error:?}"))?,
            );
            log::info!(
                "playback_proxy lpcm_selected substream=0x{substream_id:02x} format=48k-stereo-s16le"
            );
        }
        let decoder = self.decoder.as_mut().expect("LPCM decoder initialized");
        if decoder.substream_id() != substream_id {
            return Ok(());
        }

        let mut buffer = self.buffers.take(video_configured)?;
        let output = match decoder.push_packet(payload, pts_90khz, buffer.as_mut()) {
            Ok(output) => output,
            Err(error) => {
                self.buffers.put(buffer);
                return Err(SessionFailure::Stream(format!(
                    "DVD LPCM decode failed: {error:?}"
                )));
            }
        };
        if output.header_disagreement.is_some() {
            self.header_disagreements = self.header_disagreements.saturating_add(1);
        }
        if output.sample_frames == 0 {
            self.buffers.put(buffer);
            return Ok(());
        }

        let (skip_frames, timestamp) = match output.first_timestamp {
            Some(timestamp) => (0_usize, timestamp.ticks_720khz()),
            None => match output.pts_anchor {
                Some(anchor) => {
                    let skip = anchor
                        .sample
                        .checked_sub(output.first_sample)
                        .and_then(|value| usize::try_from(value).ok())
                        .filter(|&value| value < output.sample_frames)
                        .ok_or_else(|| {
                            SessionFailure::Media(
                                "DVD LPCM PTS anchor is outside decoded packet output".into(),
                            )
                        })?;
                    let timestamp = anchor
                        .extended_pts_90khz
                        .checked_mul(8)
                        .ok_or_else(|| "DVD LPCM exact timestamp overflow".to_owned())?;
                    (skip, timestamp)
                }
                None => {
                    let discarded = u64::try_from(output.sample_frames)
                        .map_err(|_| "DVD LPCM discarded frame count overflow".to_owned())?;
                    self.discarded_unanchored_frames =
                        self.discarded_unanchored_frames.saturating_add(discarded);
                    self.buffers.put(buffer);
                    return Ok(());
                }
            },
        };
        let offset = skip_frames
            .checked_mul(BYTES_PER_SAMPLE_FRAME)
            .ok_or_else(|| "DVD LPCM output offset overflow".to_owned())?;
        let len = output
            .bytes_written
            .checked_sub(offset)
            .ok_or_else(|| "DVD LPCM output length underflow".to_owned())?;
        let first_sample = output
            .first_sample
            .checked_add(skip_frames as u64)
            .ok_or_else(|| "DVD LPCM sample index overflow".to_owned())?;
        let mut audio = AudioToSend {
            buffer,
            offset,
            len,
            first_sample,
            first_timestamp_720khz: timestamp,
        };
        if !trim_audio(&mut audio, self.resume_tick, &mut self.first_kept_sample)? {
            self.buffers.put(audio.buffer);
            return Ok(());
        }
        if video_configured {
            send_command(command_tx, LinkCommand::Audio(audio))
        } else {
            self.pending.push(audio);
            Ok(())
        }
    }

    #[inline(never)]
    fn push_ac3(
        &mut self,
        payload: &[u8],
        pts: Option<u64>,
        configured: bool,
        commands: &SyncSender<LinkCommand>,
    ) -> Result<(), SessionFailure> {
        let Some(selected) = self.selected else {
            return Ok(());
        };
        if payload.first().copied() != Some(0x80 + selected.stream_number) {
            return Ok(());
        }
        if self.ac3.is_none() {
            self.ac3 = Some(allocate_ac3(selected.channels)?);
        }
        let buffers = &mut self.buffers;
        let pending = &mut self.pending;
        let resume_tick = self.resume_tick;
        let first_kept_sample = &mut self.first_kept_sample;
        let mut delivery_error = None;
        #[cfg(feature = "playback-profile")]
        let decode_started = Instant::now();
        #[cfg(feature = "playback-profile")]
        let mut delivery_time = Duration::ZERO;
        let result = self.ac3.as_mut().expect("AC-3 initialized").push(
            payload,
            pts,
            &mut |metadata, samples| {
                #[cfg(feature = "playback-profile")]
                let delivery_started = Instant::now();
                let delivery = (|| {
                    let mut buffer = buffers.take(configured)?;
                    if samples.len() > buffer.as_mut().len() {
                        return Err(SessionFailure::Media(
                            "AC-3 PCM exceeds packet storage".into(),
                        ));
                    }
                    buffer.as_mut()[..samples.len()].copy_from_slice(samples);
                    let mut audio = AudioToSend {
                        buffer,
                        offset: 0,
                        len: samples.len(),
                        first_sample: metadata.first_sample,
                        first_timestamp_720khz: metadata.first_tick_720khz,
                    };
                    if !trim_audio(&mut audio, resume_tick, first_kept_sample)? {
                        buffers.put(audio.buffer);
                        return Ok(());
                    }
                    if configured {
                        send_command(commands, LinkCommand::Audio(audio))
                    } else {
                        pending.push(audio);
                        Ok(())
                    }
                })();
                #[cfg(feature = "playback-profile")]
                {
                    delivery_time += delivery_started.elapsed();
                }
                if let Err(error) = delivery {
                    delivery_error = Some(error);
                    return Err(io::Error::other("AC-3 output cancelled"));
                }
                Ok(())
            },
        );
        #[cfg(feature = "playback-profile")]
        {
            let elapsed = decode_started.elapsed().saturating_sub(delivery_time);
            let micros = u32::try_from(elapsed.as_micros()).unwrap_or(u32::MAX);
            let _ = AC3_DECODE_MICROS.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.saturating_add(micros))
            });
        }
        if let Some(error) = delivery_error {
            return Err(error);
        }
        result.map_err(|e| SessionFailure::Stream(format!("DVD AC-3: {e}")))
    }

    fn finish_output(
        &mut self,
        configured: bool,
        command_tx: &SyncSender<LinkCommand>,
    ) -> Result<(), SessionFailure> {
        self.finish()?;
        self.end_seen = true;
        if configured && !self.end_sent {
            send_command(command_tx, LinkCommand::AudioEnd)?;
            self.end_sent = true;
        }
        Ok(())
    }

    fn flush_pending(
        &mut self,
        command_tx: &SyncSender<LinkCommand>,
    ) -> Result<(), SessionFailure> {
        for audio in self.pending.drain(..) {
            send_command(command_tx, LinkCommand::Audio(audio))?;
        }
        if self.end_seen && !self.end_sent {
            send_command(command_tx, LinkCommand::AudioEnd)?;
            self.end_sent = true;
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), SessionFailure> {
        let Some(selected) = self.selected else {
            return Ok(());
        };
        if selected.codec == AudioCodec::Ac3 {
            let decoder = self
                .ac3
                .as_ref()
                .ok_or_else(|| SessionFailure::Media("no selected AC-3 stream".into()))?;
            if decoder.pending_bytes() != 0 {
                return Err(SessionFailure::Media("incomplete final AC-3 frame".into()));
            }
            return Ok(());
        }

        if selected.codec == AudioCodec::Dts {
            return Ok(());
        }

        let decoder = self.decoder.as_ref().ok_or_else(|| {
            SessionFailure::Media("no DVD LPCM substream found in selected title".into())
        })?;
        decoder
            .finish()
            .map_err(|error| format!("DVD LPCM finish failed: {error:?}"))?;
        log::info!(
            "playback_proxy lpcm_complete substream=0x{:02x} discarded_unanchored_frames={} header_disagreements={}",
            decoder.substream_id(),
            self.discarded_unanchored_frames,
            self.header_disagreements
        );
        Ok(())
    }
}

/// Reader for the validated IFO cell route. Each read stops at a cell or file boundary.
struct VobReader<'a> {
    subtitles: SubtitleRoute,
    vobs: &'a [Option<UdfFile>; 9],
    cells: &'a [Cell],
    cell: usize,
    sector: u64,
    audio: Option<AudioStream>,
}
impl<'a> VobReader<'a> {
    fn new(
        vobs: &'a [Option<UdfFile>; 9],
        cells: &'a [Cell],
        audio: Option<AudioStream>,
        subtitles: SubtitleRoute,
    ) -> Self {
        Self {
            subtitles,
            vobs,
            cells,
            audio,
            cell: 0,
            sector: u64::from(cells[0].first_sector.0),
        }
    }
    fn start_at(&mut self, sector: u32) -> Result<(), SessionFailure> {
        self.cell = self
            .cells
            .iter()
            .position(|cell| (cell.first_sector.0..=cell.last_sector.0).contains(&sector))
            .ok_or_else(|| SessionFailure::Selection("seek anchor outside route".into()))?;
        self.sector = u64::from(sector);
        Ok(())
    }
    fn next(&mut self) -> Option<(usize, UdfFile, u32, u32)> {
        while self.sector > u64::from(self.cells.get(self.cell)?.last_sector.0) {
            self.cell += 1;
            self.sector = u64::from(self.cells.get(self.cell)?.first_sector.0);
        }
        let remaining = u64::from(self.cells[self.cell].last_sector.0) + 1 - self.sector;
        let read = locate_vob(
            self.vobs
                .iter()
                .flatten()
                .map(|file| file.information_length / 2048),
            self.sector,
            remaining.min(u64::from(VOB_READ_SECTORS)),
        )
        .expect("validated cell fits the VOB set");
        self.sector += u64::from(read.blocks);
        Some((
            read.file,
            self.vobs[read.file].expect("validated VOB"),
            read.block,
            read.blocks,
        ))
    }
}

/// Metadata storage is platform-owned and limited to two MiB per IFO.
fn read_proxy_ifo<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    name: &str,
) -> Result<(PsramBuffer, usize), SessionFailure> {
    let file = udf
        .find(&["VIDEO_TS", name])
        .map_err(|e| udf_failure("IFO lookup", e))?;
    let length =
        usize::try_from(file.information_length).map_err(|_| "IFO length overflow".to_owned())?;
    if file.is_directory() || length == 0 || length > 2 * 1024 * 1024 {
        return Err(SessionFailure::Selection(
            "IFO exceeds the two MiB metadata limit".into(),
        ));
    }
    let mut bytes = PsramBuffer::try_allocate(length.div_ceil(2048) * 2048)
        .map_err(|e| format!("IFO allocation: {e}"))?;
    udf.read_file_blocks(file, 0, bytes.as_mut())
        .map_err(|e| udf_failure("IFO read", e))?;
    Ok((bytes, length))
}

type LinkUdf<'a, B> = UdfReader<DvdMmcDevice<&'a mut B>>;

/// A route resolved by the shared navigator from one media generation.
/// The caller owns VM state, input, still timing, and completion transitions.
struct ResolvedRoute {
    preferred_button: u8,
    generation: u64,
    route: dvd_p4_playback::navigation::Route,
}

/// Runs one full pipeline attempt: reads and transmits on a pinned link task,
/// decodes on the calling (main) task, and returns the transport for reuse.
fn run_pipeline<B: SessionAdapter + Send + 'static>(
    transport: PlaybackSession<B>,
) -> (
    PlaybackSession<B>,
    Result<VideoPlaybackReport, SessionFailure>,
) {
    run_pipeline_route(transport, None)
}

fn run_pipeline_route<B: SessionAdapter + Send + 'static>(
    transport: PlaybackSession<B>,
    resolved: Option<ResolvedRoute>,
) -> (
    PlaybackSession<B>,
    Result<VideoPlaybackReport, SessionFailure>,
) {
    let seek_at_start = true;
    let (start_tx, start_rx) = mpsc::sync_channel::<DecodeStart>(1);
    let (sector_tx, sector_rx) = mpsc::sync_channel::<SectorBatch>(SECTOR_CHANNEL_DEPTH);
    let (return_tx, return_rx) = mpsc::channel::<PsramBuffer>();
    let (audio_return_tx, audio_return_rx) = mpsc::channel::<PsramBuffer>();
    let (command_tx, command_rx) = mpsc::sync_channel::<LinkCommand>(COMMAND_CHANNEL_DEPTH);

    let link_handle = thread::Builder::new()
        .stack_size(LINK_THREAD_STACK)
        .spawn(move || {
            let mut transport = transport;
            let mut seek_cache = std::mem::take(&mut transport.seek_cache);
            let mut metadata = std::mem::take(&mut transport.metadata);
            let result = link_run(
                &mut transport,
                start_tx,
                sector_tx,
                &command_rx,
                &return_rx,
                &audio_return_tx,
                &mut seek_cache,
                &mut metadata,
                resolved,
            );
            if result.is_err()
                && !matches!(
                    result,
                    Err(SessionFailure::Link(BackendError::SelectionChanged))
                )
            {
                seek_cache.clear();
                metadata.clear();
            }
            transport.seek_cache = seek_cache;
            transport.metadata = metadata;
            (transport, result)
        })
        .expect("spawn link thread");

    let decode_result = match start_rx.recv() {
        Ok(resume_tick) => decode_run(
            &sector_rx,
            &command_tx,
            &return_tx,
            &audio_return_rx,
            seek_at_start,
            resume_tick,
        ),
        Err(_) => Err(SessionFailure::Selection(
            "route setup did not complete".into(),
        )),
    };
    drop(command_tx);
    drop(return_tx);
    drop(sector_rx);

    let (transport, link_result) = link_handle.join().expect("link thread panicked");
    let result = match (link_result, decode_result) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(link), Ok(decode)) => Ok(VideoPlaybackReport {
            vob_files: link.vob_files,
            seek_anchor: link.seek_anchor,
            frames: link.frames,
            dropped_frames: link.dropped_frames,
            private_packets: decode.private_packets,
            audio_frames: link.audio_frames,
            forced_action: decode.forced_action,
            menu_button_count: decode.menu_button_count,
            menu_buttons: decode.menu_buttons,
        }),
    };
    (transport, result)
}

/// Full pre-roll needs only route bounds. Fast-anchor scanning remains separate.
fn resolve_resume_target<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    vobs: &[Option<UdfFile>; 9],
    cells: &[Cell],
    requested: Option<u64>,
    sector_input: &mut [u8],
) -> Result<Option<u64>, SessionFailure> {
    let Some(target) = requested else {
        return Ok(None);
    };
    let mut read_error = None;
    let bounds = dvd_p4_playback::seek::scan_bounds_with_input(
        cells,
        sector_input,
        |sector, dst| {
            let read = locate_vob(
                vobs.iter()
                    .flatten()
                    .map(|file| file.information_length / 2048),
                u64::from(sector),
                (dst.len() / 2048) as u64,
            )
            .ok_or_else(|| io::Error::other("seek outside VOB set"))?;
            let file = vobs[read.file].ok_or_else(|| io::Error::other("missing seek VOB"))?;
            let bytes = read.blocks as usize * 2048;
            if let Err(error) = udf.read_file_blocks(file, read.block, &mut dst[..bytes]) {
                read_error = Some(udf_failure("seek bounds read", error));
                return Err(io::Error::other("seek bounds read failed"));
            }
            Ok(bytes)
        },
        || Ok(()),
    );
    if let Some(error) = read_error {
        return Err(error);
    }
    let bounds = bounds
        .map_err(|e| SessionFailure::Selection(format!("seek bounds: {e}")))?
        .ok_or_else(|| SessionFailure::Selection("seek route has no NAV timing".into()))?;
    Ok(Some(bounds.clamp(target)))
}

fn locate_audio_end<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    vobs: &[Option<UdfFile>; 9],
    cells: &[Cell],
    audio: AudioStream,
) -> Result<u64, SessionFailure> {
    let mut input =
        PsramBuffer::try_allocate(VOB_READ_BYTES).map_err(|e| format!("audio end input: {e}"))?;
    let mut parser =
        PsramBuffer::try_allocate(MAX_UNIT_BYTES).map_err(|e| format!("audio end parser: {e}"))?;
    let generation = udf.device_mut().transport_mut().media_generation();
    let mut failure = None;
    let found = dvd_p4_playback::audio_end::locate(
        cells,
        dvd_p4_playback::audio_end::AudioPacket::Private(audio.substream_id()),
        input.as_mut(),
        parser.as_mut(),
        |sector, bytes| {
            let part = locate_vob(
                vobs.iter().flatten().map(|f| f.information_length / 2048),
                u64::from(sector),
                (bytes.len() / 2048) as u64,
            )
            .ok_or_else(|| io::Error::other("audio end outside VOB set"))?;
            let file = vobs[part.file].ok_or_else(|| io::Error::other("audio end missing VOB"))?;
            let count = part.blocks as usize * 2048;
            if let Err(error) = udf.read_file_blocks(file, part.block, &mut bytes[..count]) {
                failure = Some(udf_failure("audio end read", error));
                return Err(io::Error::other("audio end read failed"));
            }
            udf.device_mut()
                .transport_mut()
                .check_selection()
                .map_err(|e| {
                    failure = Some(e.into());
                    io::Error::other("audio end scan interrupted")
                })?;
            Ok(count)
        },
    );
    if let Some(error) = failure {
        return Err(error);
    }
    if generation != udf.device_mut().transport_mut().media_generation() {
        return Err(SessionFailure::Media(
            "media changed during audio end lookup".into(),
        ));
    }
    found
        .map_err(|e| SessionFailure::Selection(e.to_string()))?
        .ok_or_else(|| SessionFailure::Selection("selected audio absent from route".into()))
}

/// Link task: probes the drive, reads the VOB set ahead of the decoder, and
/// transmits decoded video and LPCM under receiver credit.
#[allow(clippy::too_many_arguments)]
fn link_run<B: PlaybackBackend>(
    transport: &mut B,
    start_tx: SyncSender<DecodeStart>,
    sector_tx: SyncSender<SectorBatch>,
    command_rx: &Receiver<LinkCommand>,
    return_rx: &Receiver<PsramBuffer>,
    audio_return_tx: &Sender<PsramBuffer>,
    seek_cache: &mut playback_seek::Cache,
    metadata: &mut playback_metadata::Cache,
    resolved: Option<ResolvedRoute>,
) -> Result<LinkReport, SessionFailure> {
    set_task_priority(LINK_TASK_PRIORITY);
    let mut free = Vec::with_capacity(SECTOR_BUFFER_COUNT);
    for _ in 0..SECTOR_BUFFER_COUNT {
        free.push(PsramBuffer::try_allocate(VOB_READ_BYTES).map_err(|error| {
            SessionFailure::Media(format!("sector buffer allocation failed: {error}"))
        })?);
    }

    let selection = transport.control().selection();
    let audio_number = transport.control().audio_track();
    let drive = DvdMmcDevice::probe(&mut *transport)
        .map_err(|error| device_failure("drive probe", error))?;
    let mut udf = UdfReader::mount(drive).map_err(|error| udf_failure("UDF mount", error))?;
    let (cells, vobs, selected_audio, subtitles, allow_local, map_hints, map_rate) =
        if let Some(resolved) = resolved {
            if udf.device_mut().transport_mut().media_generation() != resolved.generation {
                return Err(SessionFailure::Selection(
                    "navigation route media generation changed".into(),
                ));
            }
            let route = resolved.route;
            let vobs = find_route_vobs(&mut udf, route.position.domain, &route.cells)?;
            // File lookups can also receive unit attention after the initial probe.
            if udf.device_mut().transport_mut().media_generation() != resolved.generation {
                return Err(SessionFailure::Selection(
                    "navigation route media generation changed".into(),
                ));
            }
            udf.device_mut()
                .transport_mut()
                .control_mut()
                .install_navigation_route(route.audio.is_some())
                .map_err(|_| {
                    SessionFailure::Selection("pending input during navigation setup".into())
                })?;
            (
                route.cells,
                vobs,
                route.audio,
                SubtitleRoute {
                    navigation: matches!(route.position.domain, Domain::Manager | Domain::Menu(_))
                        .then_some(NavigationOverlay {
                            preferred_button: resolved.preferred_button,
                            subtitles_enabled: route.subtitles_enabled,
                        }),
                    stream: route.subpicture,
                    palette: route.palette,
                },
                false,
                [None; 4],
                None,
            )
        } else {
            let manager_bytes = metadata.load(&mut udf, 0)?;
            let title = VideoManager::parse(manager_bytes.as_ref())
                .and_then(|manager| manager.title(selection.title))
                .map_err(|e| SessionFailure::Selection(format!("VMG selection: {e:?}")))?;
            drop(manager_bytes);
            if title.chapters > 1024 {
                return Err(SessionFailure::Selection(
                    "title exceeds 1024 chapters".into(),
                ));
            }
            let set_bytes = metadata.load(&mut udf, title.title_set)?;
            let set = TitleSet::parse(set_bytes.as_ref())
                .map_err(|e| SessionFailure::Selection(format!("VTS: {e:?}")))?;
            let route =
                LinearTitle::select_audio(title, set, selection.chapter, None, audio_number)
                    .map_err(|e| SessionFailure::Selection(format!("chapter route: {e:?}")))?;
            let cells = (route.first_cell()..=route.last_cell())
                .map(|n| route.cell(n).map_err(|e| format!("route cell: {e:?}")))
                .collect::<Result<Vec<_>, _>>()?;
            let vobs = find_route_vobs(&mut udf, Domain::Title(title.title_set), &cells)?;
            let sectors: u64 = vobs
                .iter()
                .flatten()
                .map(|v| v.information_length / 2048)
                .sum();
            let mut valid_chapters = Vec::with_capacity(usize::from(title.chapters));
            for chapter in 1..=title.chapters {
                let valid = LinearTitle::select_audio(title, set, chapter, None, audio_number)
                    .is_ok_and(|r| {
                        r.audio() == route.audio()
                            && (r.first_cell()..=r.last_cell()).all(|n| {
                                r.cell(n)
                                    .is_ok_and(|c| vob_route::valid_cells(&[c], sectors))
                            })
                    });
                valid_chapters.push(valid);
            }
            let available_audio = (1..=8).fold(0_u8, |mask, track| {
                if route.audio_track(set, track).is_ok() {
                    mask | (1 << (track - 1))
                } else {
                    mask
                }
            });
            let selected_audio = route.audio();
            let subtitle_count = set
                .subtitle_count()
                .map_err(|e| format!("subtitle count: {e:?}"))?;
            let available_subtitles =
                (1..=u16::from(subtitle_count)).fold(0_u32, |mask, number| {
                    if route.subtitle_track(set, number).is_ok() {
                        mask | (1 << (number - 1))
                    } else {
                        mask
                    }
                });
            let control = udf.device_mut().transport_mut().control_mut();
            control.install_subtitles(available_subtitles);
            let selected_subtitle = control.subtitle_track();
            let allow_local = true;
            let (map_hints, map_rate) = if allow_local && route.first_cell() == 1 {
                udf.device_mut()
                    .transport_mut()
                    .control()
                    .resume_tick()
                    .and_then(|tick| {
                        u32::try_from(
                            dvd_p4_playback::seek::RestartPolicy::Live.search_tick(tick) / 8,
                        )
                        .ok()
                    })
                    .and_then(|target| {
                        let map = set.time_map(route.pgc_number()).ok().flatten()?;
                        let rate = map.local_sectors_per_second(target);
                        let hints = [2_u32, 4, 8, 16].map(|seconds| {
                            let early = target.saturating_sub(seconds * 90_000);
                            map.sector_before(early).and_then(|(sector, time)| {
                                map.local_sectors_per_second(early)
                                    .filter(|&rate| {
                                        u64::from(target.saturating_sub(time)) * u64::from(rate)
                                            <= u64::from(
                                                dvd_p4_playback::seek::FORWARD_COST_SECTORS,
                                            ) * 90_000
                                    })
                                    .map(|_| sector.0)
                            })
                        });
                        Some((hints, rate))
                    })
                    .unwrap_or(([None; 4], None))
            } else {
                ([None; 4], None)
            };
            let subtitles = SubtitleRoute {
                navigation: None,
                stream: if selected_subtitle == 0 {
                    None
                } else {
                    Some(
                        route
                            .subtitle_track(set, selected_subtitle)
                            .map_err(|e| {
                                SessionFailure::Selection(format!("subtitle route: {e:?}"))
                            })?
                            .stream_number,
                    )
                },
                palette: route.subtitle_palette(),
            };
            drop(set_bytes);
            let transport = udf.device_mut().transport_mut();
            transport
                .control_mut()
                .install_audio(available_audio)
                .map_err(|_| SessionFailure::Selection("invalid audio map".into()))?;
            transport
                .control_mut()
                .install_route(&valid_chapters)
                .map_err(|_| SessionFailure::Selection("invalid chapter route map".into()))?;
            (
                cells,
                vobs,
                selected_audio,
                subtitles,
                allow_local,
                map_hints,
                map_rate,
            )
        };
    // A navigator route starts at its authored cell boundary. Only linear title
    // routes retain a user seek target in PlaybackControl.
    let requested_tick = udf.device_mut().transport_mut().control().resume_tick();
    let (mut start, anchor) = playback_seek::prepare(
        &mut udf,
        &vobs,
        &cells,
        requested_tick,
        subtitles,
        playback_seek::LocalOptions {
            allow: allow_local,
            map_hints,
            map_rate,
        },
        seek_cache,
        free[0].as_mut(),
    )?;
    if let Some(audio) = selected_audio {
        start.audio_end = Some(locate_audio_end(&mut udf, &vobs, &cells, audio)?);
    }
    let resume_tick = start.tick;
    let transport: &mut B = udf.device_mut().transport_mut();
    if let Some(tick) = resume_tick {
        transport
            .control_mut()
            .resolve_time(tick)
            .map_err(|_| SessionFailure::Selection("invalid resolved seek target".into()))?;
    }
    start_tx
        .send(start)
        .map_err(|_| BackendError::InvalidState("decoder stopped before route setup"))?;
    log::info!(
        "playback_proxy route title={} chapter={} cells={} first_sector={} last_sector={}",
        selection.title,
        selection.chapter,
        cells.len(),
        cells[0].first_sector.0,
        cells.last().expect("selected cells").last_sector.0
    );
    let mut report = LinkReport {
        seek_anchor: anchor,
        vob_files: u8::try_from(vobs.iter().flatten().count()).unwrap_or(u8::MAX),
        ..LinkReport::default()
    };
    let mut reader = VobReader::new(&vobs, &cells, selected_audio, subtitles);
    if let Some(sector) = anchor {
        reader.start_at(sector)?;
    }
    let mut av = AvState::default();
    if let Some(audio) = selected_audio.filter(|audio| audio.codec == AudioCodec::Dts) {
        av.dts = Some(LinkDtsState::new(
            audio.stream_number,
            audio.channels,
            resume_tick,
        ));
    }
    let mut sector_tx = Some(sector_tx);
    let mut pending: Option<SectorBatch> = None;
    let mut pending_command: Option<LinkCommand> = None;
    let mut deferred_commands = VecDeque::with_capacity(COMMAND_CHANNEL_DEPTH);

    // Fill the read-ahead pipe before waiting on the decoder, then transmit one
    // frame per wake-up and top the pipe back up. The link never polls: it
    // blocks on the command channel, which the decoder feeds as it produces
    // frames, so decode and the link overlap without spinning on the tick.
    top_up_reads(
        &mut udf,
        &mut reader,
        &mut free,
        &mut sector_tx,
        &mut pending,
        command_rx,
        &mut pending_command,
        &mut av,
        &mut report,
        audio_return_tx,
    )?;
    loop {
        udf.device_mut().transport_mut().check_selection()?;
        while let Ok(buffer) = return_rx.try_recv() {
            free.push(buffer);
        }
        if deferred_commands.is_empty() {
            top_up_reads(
                &mut udf,
                &mut reader,
                &mut free,
                &mut sector_tx,
                &mut pending,
                command_rx,
                &mut pending_command,
                &mut av,
                &mut report,
                audio_return_tx,
            )?;
        }
        match next_link_command(command_rx, pending_command.take(), &mut deferred_commands) {
            Some(command) => {
                let transport: &mut B = udf.device_mut().transport_mut();
                if let LinkCommand::Frame(frame) = command {
                    send_frame_without_starving_audio(
                        transport,
                        frame,
                        command_rx,
                        &mut deferred_commands,
                        &mut av,
                        &mut report,
                        audio_return_tx,
                    )?;
                } else {
                    handle_command(transport, command, &mut av, &mut report, audio_return_tx)?;
                }
            }
            None => break,
        }
    }
    Ok(report)
}

/// Waits for a video presentation credit without trapping later audio behind
/// the pending frame. Host clock/credit telemetry wakes the loop at least once
/// per clock interval, at which point newly decoded audio is drained first.
#[allow(clippy::too_many_arguments)]
fn send_frame_without_starving_audio<B: PlaybackBackend>(
    transport: &mut B,
    frame: FrameToSend,
    command_rx: &Receiver<LinkCommand>,
    deferred: &mut VecDeque<LinkCommand>,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
) -> Result<(), SessionFailure> {
    let wait_started = Instant::now();
    while transport.video_capacity() == 0 {
        while deferred.len() < COMMAND_CHANNEL_DEPTH {
            let Ok(command) = command_rx.try_recv() else {
                break;
            };
            deferred.push_back(command);
        }
        let barrier = deferred
            .iter()
            .position(|command| matches!(command, LinkCommand::NewFormat(_)))
            .unwrap_or(deferred.len());
        if let Some(index) = deferred.iter().take(barrier).position(|command| {
            matches!(
                command,
                LinkCommand::Audio(_)
                    | LinkCommand::AudioEnd
                    | LinkCommand::DtsPacket { .. }
                    | LinkCommand::DtsReset
            )
        }) {
            let audio = deferred
                .remove(index)
                .expect("selected deferred audio exists");
            handle_command(transport, audio, av, report, audio_return_tx)?;
        } else {
            transport.receive_async()?;
        }
    }
    let waited = wait_started.elapsed();
    if waited >= VIDEO_CREDIT_WAIT_REPORT {
        log::warn!("playback_proxy video_credit_wait_ms={}", waited.as_millis());
    }
    report.video_credit_wait_ms = report
        .video_credit_wait_ms
        .saturating_add(u64::try_from(waited.as_millis()).unwrap_or(u64::MAX));
    handle_command(
        transport,
        LinkCommand::Frame(frame),
        av,
        report,
        audio_return_tx,
    )
}

/// Pulls a bounded look-ahead window from the decode task and sends audio
/// before video within the current format epoch. This prevents a video frame
/// waiting on its presentation credit from trapping already-produced audio
/// behind it, while a later format change remains a strict ordering barrier.
fn next_link_command(
    command_rx: &Receiver<LinkCommand>,
    seed: Option<LinkCommand>,
    deferred: &mut VecDeque<LinkCommand>,
) -> Option<LinkCommand> {
    if let Some(command) = seed {
        debug_assert!(deferred.is_empty());
        deferred.push_back(command);
    }
    if deferred.is_empty() {
        deferred.push_back(command_rx.recv().ok()?);
    }
    while deferred.len() < COMMAND_CHANNEL_DEPTH {
        let Ok(command) = command_rx.try_recv() else {
            break;
        };
        deferred.push_back(command);
    }

    let barrier = deferred
        .iter()
        .position(|command| matches!(command, LinkCommand::NewFormat(_)))
        .unwrap_or(deferred.len());
    let selected = if barrier == 0 {
        0
    } else {
        deferred
            .iter()
            .take(barrier)
            .position(|command| {
                matches!(
                    command,
                    LinkCommand::Audio(_)
                        | LinkCommand::AudioEnd
                        | LinkCommand::DtsPacket { .. }
                        | LinkCommand::DtsReset
                )
            })
            .unwrap_or(0)
    };
    deferred.remove(selected)
}

/// Reads VOB batches into the sector channel until it is full, no free buffer
/// remains, or the set is exhausted. Dropping `sector_tx` on exhaustion tells
/// the decoder no more sectors are coming.
#[allow(clippy::too_many_arguments)]
fn top_up_reads<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    reader: &mut VobReader<'_>,
    free: &mut Vec<PsramBuffer>,
    sector_tx: &mut Option<SyncSender<SectorBatch>>,
    pending: &mut Option<SectorBatch>,
    command_rx: &Receiver<LinkCommand>,
    pending_command: &mut Option<LinkCommand>,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
) -> Result<(), SessionFailure> {
    loop {
        udf.device_mut().transport_mut().check_selection()?;
        if let Some(batch) = pending.take() {
            match sector_tx.as_ref() {
                Some(sender) => match sender.try_send(batch) {
                    Ok(()) => {}
                    Err(TrySendError::Full(batch)) => {
                        *pending = Some(batch);
                        return Ok(());
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        *sector_tx = None;
                        return Ok(());
                    }
                },
                None => return Ok(()),
            }
        }
        if sector_tx.is_none() {
            return Ok(());
        }
        let Some(buffer) = free.pop() else {
            return Ok(());
        };
        match reader.next() {
            Some((vob_index, vob, block, blocks)) => {
                *pending = Some(read_batch(
                    udf,
                    reader.audio,
                    reader.subtitles,
                    (reader.cells[..reader.cell]
                        .iter()
                        .map(|c| u64::from(c.last_sector.0) + 1 - u64::from(c.first_sector.0))
                        .sum::<u64>()
                        + reader.sector
                        - u64::from(blocks)
                        - u64::from(reader.cells[reader.cell].first_sector.0))
                        * 2048,
                    reader.subtitles.navigation.map(|_| NavigationRead {
                        sector: (reader.sector - u64::from(blocks)) as u32,
                        cell: reader.cells[reader.cell],
                    }),
                    vob_index,
                    vob,
                    block,
                    blocks,
                    buffer,
                    command_rx,
                    pending_command,
                    av,
                    report,
                    audio_return_tx,
                )?);
            }
            None => {
                free.push(buffer);
                *sector_tx = None;
                return Ok(());
            }
        }
    }
}

/// Sets the calling FreeRTOS task's priority. Used to rank the decode task above
/// the link task so they run on separate cores.
#[allow(unsafe_code)]
pub(super) fn set_task_priority(priority: u32) {
    #[cfg(not(target_os = "espidf"))]
    let _ = priority;
    // SAFETY: sets only the calling task's FreeRTOS priority; a null handle
    // denotes the current task.
    #[cfg(target_os = "espidf")]
    unsafe {
        esp_idf_svc::sys::vTaskPrioritySet(core::ptr::null_mut(), priority);
    }
}

#[allow(clippy::too_many_arguments)]
fn read_batch<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    audio: Option<AudioStream>,
    subtitles: SubtitleRoute,
    source_offset: u64,
    navigation: Option<NavigationRead>,
    vob_index: usize,
    vob: UdfFile,
    block: u32,
    blocks: u32,
    mut buffer: PsramBuffer,
    command_rx: &Receiver<LinkCommand>,
    pending_command: &mut Option<LinkCommand>,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
) -> Result<SectorBatch, SessionFailure> {
    let read = &mut buffer.as_mut()[..blocks as usize * 2_048];
    let lba = vob
        .first_lba
        .0
        .checked_add(block)
        .ok_or_else(|| SessionFailure::Media("VOB read LBA overflow".into()))?;
    let transfer_len = u32::try_from(read.len())
        .map_err(|_| SessionFailure::Media("VOB read length overflow".into()))?;
    let request = MmcRequest::new(
        commands::read_12(lba, blocks),
        DataDirection::FromDrive,
        transfer_len,
        30_000,
    );
    let transport: &mut B = udf.device_mut().transport_mut();
    let id = transport.begin_mmc(request, read).map_err(|error| {
        device_failure(
            &format!("VTS_01_{}.VOB read at block {block}", vob_index + 1),
            MmcDeviceError::Transport(error),
        )
    })?;

    if pending_command.is_none() {
        // LPCM PES packets normally precede each video command in stream
        // order. Drain those short writes and one full picture while the host
        // drive worker services this request, then collect the response.
        for _ in 0..COMMAND_CHANNEL_DEPTH {
            let Ok(command) = command_rx.try_recv() else {
                break;
            };
            if !command_can_run_without_input(transport, &command) {
                *pending_command = Some(command);
                break;
            }
            let sent_video = matches!(&command, LinkCommand::Frame(_));
            handle_command(transport, command, av, report, audio_return_tx)?;
            if sent_video {
                break;
            }
        }
    }

    let completion = transport.finish_mmc(id, request, read).map_err(|error| {
        device_failure(
            &format!("VTS_01_{}.VOB read at block {block}", vob_index + 1),
            MmcDeviceError::Transport(error),
        )
    })?;
    let failure = if completion.is_good() {
        (completion.residual != 0).then_some(MmcDeviceError::<BackendError>::ShortTransfer {
            expected: transfer_len,
            residual: completion.residual,
        })
    } else {
        Some(MmcDeviceError::Command(completion.into()))
    };
    if let Some(error) = failure {
        log::warn!(
            "playback_proxy read_skipped vob={} block={block} blocks={blocks} error={error:?}",
            vob_index + 1
        );
        return Ok(SectorBatch {
            source_offset,
            navigation,
            subtitles,
            audio,
            buffer,
            len: 0,
            gap: true,
        });
    }
    let file_offset = u64::from(block) * 2_048;
    let len = usize::try_from(vob.information_length.saturating_sub(file_offset))
        .unwrap_or(usize::MAX)
        .min(read.len());
    Ok(SectorBatch {
        source_offset,
        navigation,
        subtitles,
        audio,
        buffer,
        len,
        gap: false,
    })
}

fn command_can_run_without_input<B: PlaybackBackend>(transport: &B, command: &LinkCommand) -> bool {
    match command {
        LinkCommand::NewFormat(_)
        | LinkCommand::InputConsumed
        | LinkCommand::AudioEnd
        | LinkCommand::DtsPacket { .. }
        | LinkCommand::DtsReset => true,
        LinkCommand::Audio(audio) => u32::try_from(audio.len / BYTES_PER_SAMPLE_FRAME)
            .is_ok_and(|frames| transport.audio_capacity() >= frames),
        LinkCommand::Frame(_) => transport.video_capacity() != 0,
    }
}

fn finish_link_audio<B: PlaybackBackend>(
    transport: &mut B,
    av: &mut AvState,
) -> Result<(), SessionFailure> {
    if transport.control().has_audio() {
        let end = AudioEnd {
            epoch: av.epoch,
            end_sample: av.end_sample,
        };
        transport.finish_audio(end)?;
        transport
            .control_mut()
            .finish_output_audio(end)
            .map_err(|_| BackendError::InvalidState("invalid final audio sample"))?;
    }
    Ok(())
}

fn handle_command<B: PlaybackBackend>(
    transport: &mut B,
    command: LinkCommand,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
) -> Result<(), SessionFailure> {
    match command {
        LinkCommand::InputConsumed => {}
        LinkCommand::AudioEnd => {
            if let Some(dts) = av.dts.as_mut() {
                dts.finish()?;
                if av.epoch == 0 {
                    return Ok(());
                }
            }
            finish_link_audio(transport, av)?;
            if let Some(dts) = av.dts.as_mut() {
                dts.clear_end();
            }
        }
        LinkCommand::NewFormat(format) => {
            let epoch = transport.next_av_epoch()?;
            let audio_config = AudioConfig {
                epoch,
                sample_rate: AUDIO_SAMPLE_RATE,
                channels: 2,
                format: SampleFormat::Signed16LittleEndian,
            };
            if transport.control().has_audio() {
                transport.configure_audio(audio_config)?;
                transport.control_mut().configure_output_clock(audio_config);
            } else {
                transport.configure_silent(epoch)?;
                transport.control_mut().configure_silent_clock();
            }
            transport.configure_video(video_config(epoch, format)?)?;
            av.epoch = epoch;
            av.end_sample = 0;
            transport
                .control_mut()
                .commit_epoch(epoch)
                .map_err(|_| BackendError::InvalidState("invalid playback epoch"))?;
            let token = transport.control_mut().take_acknowledgement();
            transport.report_selection(token, true)?;
            if let Some(mut dts) = av.dts.take() {
                let result = dts.flush_pending(transport, av, report);
                av.dts = Some(dts);
                result?;
            }
            log::info!(
                "playback_proxy video_config epoch={epoch} width={} height={} fps={}/{} audio={}",
                format.layout.visible_width,
                format.layout.visible_height,
                format.frame_rate.numerator,
                format.frame_rate.denominator,
                if transport.control().has_audio() {
                    "48k-stereo-s16le"
                } else {
                    "none"
                }
            );
        }
        LinkCommand::DtsPacket { payload, pts_90khz } => {
            let mut dts = av
                .dts
                .take()
                .ok_or_else(|| SessionFailure::Media("DTS packet without DTS route".into()))?;
            let result = dts.push(transport, &payload, pts_90khz, av, report);
            av.dts = Some(dts);
            result?;
        }
        LinkCommand::DtsReset => {
            if let Some(dts) = av.dts.as_mut() {
                dts.reset();
            }
        }
        LinkCommand::Audio(audio) => {
            #[cfg(feature = "playback-profile")]
            let started = std::time::Instant::now();
            let frames = send_lpcm_audio(transport, &audio)?;
            #[cfg(feature = "playback-profile")]
            record_profile_elapsed(&AUDIO_TRANSMIT_MICROS, started);
            av.end_sample = audio
                .first_sample
                .checked_add(frames)
                .ok_or(BackendError::InvalidState("final audio sample overflow"))?;
            report.audio_frames = report.audio_frames.saturating_add(frames);
            let _ = audio_return_tx.send(audio.buffer);
        }
        LinkCommand::Frame(frame) => {
            let metadata = VideoFrame {
                epoch: av.epoch,
                pts_90khz: frame.pts_90khz,
                duration_90khz: frame.duration_90khz,
                data_len: frame.data_len,
                picture_flags: frame.picture_flags,
            };
            #[cfg(feature = "playback-profile")]
            let started = std::time::Instant::now();
            transport.send_video(
                metadata,
                frame.layout,
                frame.pooled.as_ref(),
                frame.captions.as_deref(),
                frame
                    .overlay
                    .as_deref()
                    .map_or(&[], |pixels| pixels.as_ref()),
            )?;
            #[cfg(feature = "playback-profile")]
            record_profile_elapsed(&VIDEO_TRANSMIT_MICROS, started);
            report.frames = report.frames.saturating_add(1);
            let processed_frames = report.frames.saturating_add(report.dropped_frames);
            if processed_frames.is_multiple_of(300) {
                log::info!(
                    "playback_proxy progress frames={} dropped_frames={} audio_frames={} dts_frames={} dts_decode_us={} \
                     credit_wait_ms={} usb_stall_ms={}",
                    report.frames,
                    report.dropped_frames,
                    report.audio_frames,
                    report.dts_core_frames,
                    report.dts_decode_us,
                    report.video_credit_wait_ms,
                    transport.stall_millis()
                );
            }
        }
    }
    Ok(())
}

/// Decode task: parses the read-ahead sector batches, decodes MPEG-2 into
/// pooled presentation-ordered frames, and hands them to the link task.
/// Drops every decoder state and resumes as if the stream began at the next
/// input, opening a new epoch at its first sequence header. More than
/// `STREAM_FAULT_LIMIT` resyncs inside `STREAM_FAULT_WINDOW` is a media
/// failure rather than a skippable fault.
#[allow(clippy::too_many_arguments)]
fn resync_pipeline<Store, Profiler, Idct, Quantizer, Motion>(
    reason: &str,
    faults: &mut VecDeque<Instant>,
    decoder: &mut Mpeg2Decoder<Store, Profiler, Idct, Quantizer, Motion>,
    parser: &mut ProgramStreamParser<'_>,
    timestamps: &mut VideoPtsAssociator<PTS_ASSOCIATION_CAPACITY>,
    timeline: &mut VideoTimeline,
    current_format: &mut Option<VideoFormat>,
    selected_video_stream: &mut Option<u8>,
    lpcm: &mut LpcmDecodeState<'_>,
    command_tx: &SyncSender<LinkCommand>,
) -> Result<(), SessionFailure>
where
    Store: FrameStore,
    Profiler: DecodeProfiler,
    Idct: InverseDctKernel,
    Quantizer: InverseQuantizationKernel,
    Motion: MotionCompensationKernel,
{
    let now = Instant::now();
    while faults
        .front()
        .is_some_and(|first| now.duration_since(*first) > STREAM_FAULT_WINDOW)
    {
        faults.pop_front();
    }
    faults.push_back(now);
    if faults.len() > STREAM_FAULT_LIMIT {
        return Err(SessionFailure::Media(format!(
            "stream fault storm: {reason}"
        )));
    }
    log::warn!(
        "playback_proxy stream_resync reason={reason} recent_faults={}",
        faults.len()
    );
    decoder.reset();
    parser.reset();
    *timestamps = VideoPtsAssociator::new();
    *timeline = VideoTimeline::new();
    *current_format = None;
    *selected_video_stream = None;
    lpcm.discard();
    send_command(command_tx, LinkCommand::DtsReset)?;
    Ok(())
}

/// Offset of the first sequence header start code in `payload`.
fn sequence_header_offset(payload: &[u8]) -> Option<usize> {
    payload
        .windows(4)
        .position(|window| window == [0x00, 0x00, 0x01, 0xb3])
}

fn decode_run(
    sector_rx: &Receiver<SectorBatch>,
    command_tx: &SyncSender<LinkCommand>,
    return_tx: &Sender<PsramBuffer>,
    audio_return_rx: &Receiver<PsramBuffer>,
    seek_at_start: bool,
    start: DecodeStart,
) -> Result<DecodeReport, SessionFailure> {
    let resume_tick = start.tick;
    let audio_end = start.audio_end;
    let store = FramePool::new(PsramFrameFactory, FRAME_POOL_CAPACITY);
    let mut decoder = Mpeg2Decoder::new_profiled_with_all_kernels(
        DecodeLimits::default(),
        store,
        PlaybackProfiler::default(),
        PieQ15InverseDct,
        PieInverseQuantization::default(),
        PieMotionCompensation,
    );
    let mut ps_storage = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut ps_storage);
    let mut timestamps = VideoPtsAssociator::<PTS_ASSOCIATION_CAPACITY>::new();
    let mut timeline = VideoTimeline::new();
    let mut current_format = None;
    let mut report = DecodeReport::default();
    let mut selected_video_stream = None;
    let mut lpcm = LpcmDecodeState::new(audio_return_rx, resume_tick);
    let mut captions =
        CaptionPipeline::with_decoder(crate::psram::PsramCaptionDecoder::try_allocate);
    let mut subtitles = start.subtitles;
    let mut decoded_frames = 0_u64;
    let mut faults = VecDeque::<Instant>::new();
    // Video bytes before the next sequence header are dropped after a seek
    // or a resync: the decoder must start on a sequence, not mid-GOP.
    let mut seek_sequence_header = seek_at_start;
    let mut skipped_video_bytes = 0_u64;

    loop {
        #[cfg(feature = "playback-profile")]
        let input_started = Instant::now();
        let batch = sector_rx.recv();
        #[cfg(feature = "playback-profile")]
        record_profile_elapsed(&INPUT_WAIT_MICROS, input_started);
        let Ok(batch) = batch else {
            break;
        };
        subtitles.configure(batch.subtitles)?;
        lpcm.selected = batch.audio;
        let significant = batch.len.min(batch.buffer.as_ref().len());
        let outcome: Result<(), SessionFailure> = if batch.gap {
            Err(SessionFailure::Stream("read gap".into()))
        } else {
            (|| {
                let bytes = &batch.buffer.as_ref()[..significant];
                if batch.navigation.is_some() && !significant.is_multiple_of(2048) {
                    return Err(SessionFailure::Selection(
                        "partial navigation sector".into(),
                    ));
                }
                for (index, bytes) in bytes
                    .chunks(if batch.navigation.is_some() {
                        2048
                    } else {
                        significant.max(1)
                    })
                    .enumerate()
                {
                    if let Some(context) = batch.navigation {
                        subtitles.navigation_sector(
                            bytes,
                            context.sector + index as u32,
                            context.cell,
                        )?;
                    }
                    let significant = bytes.len();
                    let mut offset = 0_usize;
                    while offset < significant {
                        let progress = parser.push(&bytes[offset..significant]);
                        offset += progress.consumed;
                        match progress.status {
                            PsStatus::NeedInput => break,
                            PsStatus::Event(PsEvent::Video {
                                stream_id,
                                pts_90khz,
                                payload,
                                ..
                            }) => {
                                let selected = *selected_video_stream.get_or_insert(stream_id);
                                if stream_id != selected {
                                    continue;
                                }
                                let mut payload = payload;
                                if seek_sequence_header {
                                    let Some(offset) = sequence_header_offset(payload) else {
                                        skipped_video_bytes += payload.len() as u64;
                                        continue;
                                    };
                                    skipped_video_bytes += offset as u64;
                                    log::info!(
                                        "playback_proxy sequence_header_found skipped_video_bytes={skipped_video_bytes}"
                                    );
                                    seek_sequence_header = false;
                                    skipped_video_bytes = 0;
                                    payload = &payload[offset..];
                                }
                                if let Err(error) = captions.push(payload) {
                                    log::warn!("caption extraction disabled: {error}");
                                }
                                timestamps
                                    .push_packet(pts_90khz, payload)
                                    .map_err(|error| {
                                        SessionFailure::Stream(format!(
                                            "video PTS association failed: {error:?}"
                                        ))
                                    })?;
                                let mut remaining = payload;
                                let mut waits = 0;
                                loop {
                                    let decoded = decoder.step(remaining).map_err(|error| {
                                        SessionFailure::Stream(format!(
                                            "video decode failed: {error:?}"
                                        ))
                                    })?;
                                    remaining = &remaining[decoded.consumed..];
                                    match decoded.status {
                                        DecodeStatus::Event(event) => {
                                            let is_frame = matches!(&event, VideoEvent::Frame(_));
                                            emit_frame(
                                                event,
                                                command_tx,
                                                &mut timeline,
                                                &mut timestamps,
                                                &mut current_format,
                                                &mut lpcm,
                                                &mut captions,
                                                &mut subtitles,
                                                resume_tick,
                                            )?;
                                            if is_frame {
                                                decoded_frames = decoded_frames.saturating_add(1);
                                                if decoded_frames.is_multiple_of(300) {
                                                    log::info!(
                                                        "playback_proxy decode_progress frames={} private_packets={}",
                                                        decoded_frames,
                                                        report.private_packets
                                                    );
                                                }
                                                #[cfg(feature = "playback-profile")]
                                                if decoded_frames.is_multiple_of(30) {
                                                    log_decode_profile(
                                                        decoder.profiler(),
                                                        decoded_frames,
                                                    );
                                                }
                                            }
                                            waits = 0;
                                        }
                                        DecodeStatus::NeedFrame(layout) => {
                                            wait_for_frame(&mut waits, layout)?;
                                        }
                                        DecodeStatus::NeedInput => break,
                                    }
                                }
                            }
                            PsStatus::Event(PsEvent::PrivateStream1 {
                                pts_90khz, payload, ..
                            }) => {
                                report.private_packets = report.private_packets.saturating_add(1);
                                if dvd_p4_playback::demux::private_stream_1_kind(payload)
                                    == dvd_p4_playback::demux::PrivateStream1Kind::Subpicture
                                {
                                    subtitles.push(pts_90khz, payload)?;
                                } else {
                                    lpcm.push_packet(
                                        payload,
                                        pts_90khz,
                                        current_format.is_some(),
                                        command_tx,
                                    )?;
                                }
                                let sector_bytes = if batch.navigation.is_some() {
                                    index as u64 * 2048
                                } else {
                                    0
                                };
                                if audio_end
                                    == Some(batch.source_offset + sector_bytes + offset as u64)
                                {
                                    lpcm.finish_output(current_format.is_some(), command_tx)?;
                                }
                            }
                            PsStatus::Event(
                                PsEvent::Pack { .. }
                                | PsEvent::Skipped { .. }
                                | PsEvent::End
                                | PsEvent::Audio { .. },
                            ) => {}
                            PsStatus::Error(error) => {
                                return Err(SessionFailure::Stream(format!(
                                    "program stream failed: {error:?}"
                                )));
                            }
                        }
                    }
                }
                Ok(())
            })()
        };
        let _ = return_tx.send(batch.buffer);
        // A pre-roll batch can contain no output. Wake the link task so it can
        // reclaim input storage and refill the read-ahead channel. If the
        // command queue is full, an existing command already provides a wake.
        let _ = command_tx.try_send(LinkCommand::InputConsumed);
        match outcome {
            Ok(()) => {}
            Err(SessionFailure::Stream(reason)) => {
                resync_pipeline(
                    &reason,
                    &mut faults,
                    &mut decoder,
                    &mut parser,
                    &mut timestamps,
                    &mut timeline,
                    &mut current_format,
                    &mut selected_video_stream,
                    &mut lpcm,
                    command_tx,
                )?;
                captions =
                    CaptionPipeline::with_decoder(crate::psram::PsramCaptionDecoder::try_allocate);
                subtitles.reset()?;
                seek_sequence_header = true;
            }
            Err(error) => return Err(error),
        }
    }

    parser
        .finish()
        .map_err(|error| format!("program stream finish failed: {error:?}"))?;
    lpcm.finish()?;
    let mut waits = 0;
    loop {
        match decoder
            .finish_step()
            .map_err(|error| format!("video finish failed: {error:?}"))?
        {
            FinishProgress::Event(event) => {
                emit_frame(
                    event,
                    command_tx,
                    &mut timeline,
                    &mut timestamps,
                    &mut current_format,
                    &mut lpcm,
                    &mut captions,
                    &mut subtitles,
                    resume_tick,
                )?;
                waits = 0;
            }
            FinishProgress::NeedFrame(layout) => wait_for_frame(&mut waits, layout)?,
            FinishProgress::Finished => break,
        }
    }
    if current_format.is_none() && !lpcm.pending.is_empty() {
        return Err(SessionFailure::Media(
            "DVD LPCM data was decoded but no video format was found".into(),
        ));
    }
    if !lpcm.end_sent {
        send_command(command_tx, LinkCommand::AudioEnd)?;
    }
    report.forced_action = subtitles.forced_action;
    report.menu_button_count = subtitles.menu_button_count;
    report.menu_buttons = subtitles.menu_buttons;
    Ok(report)
}

/// Waits for the link task to recycle a pooled frame buffer, yielding rather
/// than sleeping so the 100 Hz tick does not stall the common case, and failing
/// only if the transmit side stalls far past the frame budget.
fn wait_for_frame(waits: &mut u32, layout: FrameLayout) -> Result<(), SessionFailure> {
    #[cfg(feature = "playback-profile")]
    let started = std::time::Instant::now();
    *waits += 1;
    if *waits > FRAME_WAIT_MAX_ITERS {
        return Err(format!("video frame pool stalled for {layout:?}").into());
    }
    if waits.is_multiple_of(FRAME_WAIT_SLEEP_EVERY) {
        thread::sleep(FRAME_WAIT_SLEEP);
    } else {
        thread::yield_now();
    }
    #[cfg(feature = "playback-profile")]
    record_profile_elapsed(&FRAME_BUFFER_WAIT_MICROS, started);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_frame(
    event: VideoEvent<PooledFrame<PsramBuffer>>,
    command_tx: &SyncSender<LinkCommand>,
    timeline: &mut VideoTimeline,
    timestamps: &mut VideoPtsAssociator<PTS_ASSOCIATION_CAPACITY>,
    current_format: &mut Option<VideoFormat>,
    lpcm: &mut LpcmDecodeState<'_>,
    captions: &mut CaptionPipeline,
    subtitles: &mut SubtitleState,
    resume_tick: Option<u64>,
) -> Result<(), SessionFailure> {
    match event {
        VideoEvent::FormatChanged(format) => {
            if current_format.is_some() {
                captions.clear_memories();
                subtitles.reset()?;
            }
            *current_format = Some(format);
            *timeline = VideoTimeline::new();
            send_command(command_tx, LinkCommand::NewFormat(format))?;
            lpcm.flush_pending(command_tx)?;
        }
        VideoEvent::Frame(frame) => {
            let format = current_format.ok_or_else(|| {
                SessionFailure::Stream("decoded frame preceded video format".into())
            })?;
            let picture_start = frame.syntax.first_picture().source_range.start;
            let explicit_pts = timestamps.take(picture_start);
            let duration = frame.presentation.duration;
            let timestamp =
                match timeline.resolve(explicit_pts, duration.numerator, duration.denominator) {
                    Ok(timestamp) => timestamp,
                    Err(PresentationError::InvalidVideoPts) if explicit_pts.is_some() => {
                        log::info!(
                            "playback_proxy video_pts_discontinuity pts_90khz={:?}",
                            explicit_pts
                        );
                        captions.clear_memories();
                        subtitles.reset()?;
                        *timeline = VideoTimeline::new();
                        send_command(command_tx, LinkCommand::NewFormat(format))?;
                        timeline
                            .resolve(explicit_pts, duration.numerator, duration.denominator)
                            .map_err(|error| {
                                SessionFailure::Stream(format!(
                                    "video timeline failed after discontinuity: {error:?}"
                                ))
                            })?
                    }
                    Err(error) => return Err(format!("video timeline failed: {error:?}").into()),
                };
            let snapshot = match captions.picture_with(
                frame.syntax.first_picture().header.position.byte_offset,
                frame.syntax.first_picture().header.temporal_reference,
                timestamp.duration_90khz,
                PsramCaptionScreens::try_snapshot,
            ) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    log::warn!("caption output disabled: {error}");
                    None
                }
            };
            if !dvd_p4_playback::preroll::present_video(timestamp.pts_90khz, resume_tick) {
                subtitles.advance(timestamp.pts_90khz)?;
                return Ok(());
            }
            let data_len = visible_frame_bytes(frame.layout)
                .map_err(|error| format!("video layout failed: {error}"))?;
            let (overlay, forced) = subtitles.picture(
                timestamp.pts_90khz,
                (frame.layout.visible_width, frame.layout.visible_height),
            )?;
            let mut picture_flags = picture_flags(&frame);
            if overlay.is_some() {
                picture_flags |= VideoFrame::HAS_DVD_OVERLAY;
            }
            if forced {
                picture_flags |= VideoFrame::FORCED_DVD_OVERLAY;
            }
            send_command(
                command_tx,
                LinkCommand::Frame(FrameToSend {
                    overlay,
                    captions: snapshot,
                    pts_90khz: timestamp.pts_90khz,
                    duration_90khz: timestamp.duration_90khz,
                    layout: frame.layout,
                    picture_flags,
                    data_len,
                    pooled: frame.frame,
                }),
            )?;
        }
        VideoEvent::StreamEnded { .. } => {}
    }
    Ok(())
}

fn send_command(
    command_tx: &SyncSender<LinkCommand>,
    command: LinkCommand,
) -> Result<(), SessionFailure> {
    #[cfg(feature = "playback-profile")]
    let wait_counter = match &command {
        LinkCommand::Audio(_) | LinkCommand::DtsPacket { .. } => Some(&AUDIO_COMMAND_WAIT_MICROS),
        LinkCommand::Frame(_) => Some(&VIDEO_COMMAND_WAIT_MICROS),
        LinkCommand::NewFormat(_)
        | LinkCommand::InputConsumed
        | LinkCommand::AudioEnd
        | LinkCommand::DtsReset => None,
    };
    #[cfg(feature = "playback-profile")]
    let started = std::time::Instant::now();
    let result = command_tx
        .send(command)
        .map_err(|_| SessionFailure::Media("link transmitter closed".into()));
    #[cfg(feature = "playback-profile")]
    if let Some(counter) = wait_counter {
        record_profile_elapsed(counter, started);
    }
    result
}

/// Resolves VOB files in the selected DVD domain and validates inclusive cell bounds.
fn find_route_vobs<D>(
    udf: &mut UdfReader<D>,
    domain: Domain,
    cells: &[Cell],
) -> Result<[Option<UdfFile>; 9], SessionFailure>
where
    D: dvd_p4_media_io::BlockDevice<Error = MmcDeviceError<BackendError>>,
{
    let vobs = match domain {
        Domain::Title(set) => find_title_vobs(udf, set)?,
        Domain::Manager | Domain::Menu(_) => {
            let name = vob_route::menu_vob_name(domain).expect("menu domain has one VOB");
            let file = udf
                .find(&["VIDEO_TS", &name])
                .map_err(|error| udf_failure("menu VOB lookup", error))?;
            if !vob_route::valid_file(file.information_length, file.is_directory()) {
                return Err(SessionFailure::Selection(
                    "menu VOB has invalid length or type".into(),
                ));
            }
            let mut files = [None; 9];
            files[0] = Some(file);
            files
        }
    };
    let sectors: u64 = vobs
        .iter()
        .flatten()
        .map(|v| v.information_length / 2048)
        .sum();
    if !vob_route::valid_cells(cells, sectors) {
        return Err(SessionFailure::Selection(
            "IFO cells exceed the selected VOB domain".into(),
        ));
    }
    Ok(vobs)
}

fn find_title_vobs<D>(
    udf: &mut UdfReader<D>,
    title_set: u8,
) -> Result<[Option<UdfFile>; 9], SessionFailure>
where
    D: dvd_p4_media_io::BlockDevice<Error = MmcDeviceError<BackendError>>,
{
    vob_route::title_vobs(title_set, |name| match udf.find(&["VIDEO_TS", name]) {
        Ok(file) => Ok(Some((file, file.information_length, file.is_directory()))),
        Err(UdfError::NotFound) => Ok(None),
        Err(error) => Err(udf_failure(
            &format!("selected-title VOB {name} lookup"),
            error,
        )),
    })
    .map_err(|error| match error {
        vob_route::TitleVobError::Lookup(error) => error,
        other => SessionFailure::Media(format!("selected-title VOB set: {other:?}")),
    })
}

fn send_lpcm_audio<B: PlaybackBackend>(
    transport: &mut B,
    audio: &AudioToSend,
) -> Result<u64, SessionFailure> {
    let end = audio
        .offset
        .checked_add(audio.len)
        .ok_or_else(|| "DVD LPCM packet range overflow".to_owned())?;
    let samples = audio
        .buffer
        .as_ref()
        .get(audio.offset..end)
        .ok_or_else(|| SessionFailure::Media("DVD LPCM packet range is invalid".into()))?;
    if samples.is_empty() || !samples.len().is_multiple_of(BYTES_PER_SAMPLE_FRAME) {
        return Err(SessionFailure::Media(
            "DVD LPCM packet contains an incomplete sample group".into(),
        ));
    }
    let total_frames = samples.len() / BYTES_PER_SAMPLE_FRAME;
    let mut sent_frames = 0_usize;
    while sent_frames < total_frames {
        let frames = (total_frames - sent_frames).min(transport.audio_packet_frames());
        let byte_start = sent_frames
            .checked_mul(BYTES_PER_SAMPLE_FRAME)
            .ok_or_else(|| "DVD LPCM chunk offset overflow".to_owned())?;
        let byte_len = frames
            .checked_mul(BYTES_PER_SAMPLE_FRAME)
            .ok_or_else(|| "DVD LPCM chunk length overflow".to_owned())?;
        let byte_end = byte_start
            .checked_add(byte_len)
            .ok_or_else(|| "DVD LPCM chunk end overflow".to_owned())?;
        let sample_offset =
            u64::try_from(sent_frames).map_err(|_| "DVD LPCM sample offset overflow".to_owned())?;
        let timestamp = sample_offset
            .checked_mul(AUDIO_EXACT_TICKS_PER_SAMPLE)
            .and_then(|delta| audio.first_timestamp_720khz.checked_add(delta))
            .ok_or_else(|| "DVD LPCM chunk timestamp overflow".to_owned())?;
        let first_sample = audio
            .first_sample
            .checked_add(sample_offset)
            .ok_or_else(|| "DVD LPCM chunk sample index overflow".to_owned())?;
        transport.send_audio(timestamp / 8, first_sample, &samples[byte_start..byte_end])?;
        let epoch = transport
            .control()
            .result(true)
            .map_err(|_| BackendError::InvalidState("audio before control ready"))?
            .epoch;
        transport
            .control_mut()
            .record_output_audio(&AudioData {
                epoch,
                pts_90khz: timestamp / 8,
                first_sample,
                frames: u32::try_from(frames)
                    .map_err(|_| "audio packet frame overflow".to_owned())?,
                samples_le: &samples[byte_start..byte_end],
            })
            .map_err(|e| SessionFailure::Stream(format!("output audio timeline: {e:?}")))?;

        sent_frames += frames;
    }

    u64::try_from(total_frames)
        .map_err(|_| SessionFailure::Media("DVD LPCM frame count overflow".into()))
}

fn video_config(epoch: u32, format: VideoFormat) -> Result<VideoConfig, String> {
    video_format::video_config(epoch, format).map_err(str::to_owned)
}

fn picture_flags<B>(frame: &DecodedFrame<B>) -> u16 {
    video_format::picture_flags(frame)
}

#[cfg(feature = "playback-profile")]
fn log_decode_profile(profiler: &PlaybackProfiler, frames: u64) {
    const WINDOW_FRAMES: u32 = 30;
    const CYCLES_PER_MICROSECOND: u32 = 400;
    let counters = profiler.drain();
    let ac3_decode = AC3_DECODE_MICROS.swap(0, Ordering::Relaxed);
    let input_wait = INPUT_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let audio_buffer_wait = AUDIO_BUFFER_WAIT_MICROS.swap(0, Ordering::Relaxed);
    log::info!(
        "playback_profile decode_wait_us input={} audio_buffer={}",
        input_wait / WINDOW_FRAMES,
        audio_buffer_wait / WINDOW_FRAMES
    );
    log::info!(
        "playback_profile ac3_decode_us_per_video_frame={}",
        ac3_decode / WINDOW_FRAMES
    );
    let density = profiler.drain_non_intra_density();
    let video_wait = VIDEO_COMMAND_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let audio_wait = AUDIO_COMMAND_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let frame_wait = FRAME_BUFFER_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let video_transmit = VIDEO_TRANSMIT_MICROS.swap(0, Ordering::Relaxed);
    let audio_transmit = AUDIO_TRANSMIT_MICROS.swap(0, Ordering::Relaxed);
    let video_credit_wait = VIDEO_CREDIT_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let audio_credit_wait = AUDIO_CREDIT_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let micros_per_frame =
        |index: usize| counters[index].cycles / CYCLES_PER_MICROSECOND / WINDOW_FRAMES;
    log::info!(
        "playback_profile frames={} intra_slice_us={} predicted_slice_us={} intra_calls={} predicted_calls={}",
        frames,
        micros_per_frame(0),
        micros_per_frame(5),
        counters[0].calls,
        counters[5].calls
    );
    log::info!(
        "playback_profile backpressure_us video_command={} audio_command={} frame_buffer={}",
        video_wait / WINDOW_FRAMES,
        audio_wait / WINDOW_FRAMES,
        frame_wait / WINDOW_FRAMES,
    );
    log::info!(
        "playback_profile link_us video_transmit={} video_credit={} audio_transmit={} audio_credit={}",
        video_transmit / WINDOW_FRAMES,
        video_credit_wait / WINDOW_FRAMES,
        audio_transmit / WINDOW_FRAMES,
        audio_credit_wait / WINDOW_FRAMES,
    );
    log::info!(
        "playback_profile residual_us={} residual_coeff_us={} residual_idct_us={} reconstruction_us={} prediction_plan_us={} prediction_kernel_us={} residual_add_us={}",
        micros_per_frame(9),
        micros_per_frame(10),
        micros_per_frame(11),
        micros_per_frame(12),
        micros_per_frame(13),
        micros_per_frame(14),
        micros_per_frame(15)
    );
    log::info!(
        "playback_profile mb_mode_us={} motion_vector_us={} coded_pattern_us={} slice_end_us={} address_increment_us={} intra_coeff_us={} intra_iq_us={} intra_idct_us={} intra_place_us={}",
        micros_per_frame(6),
        micros_per_frame(8),
        micros_per_frame(7),
        micros_per_frame(16),
        micros_per_frame(17),
        micros_per_frame(1),
        micros_per_frame(2),
        micros_per_frame(3),
        micros_per_frame(4)
    );
    log::info!(
        "playback_profile non_intra_blocks={} density_1={} density_2={} density_3_4={} density_5_8={} density_9_plus={}",
        density.iter().sum::<u32>(),
        density[1],
        density[2],
        density[3..=4].iter().sum::<u32>(),
        density[5..=8].iter().sum::<u32>(),
        density[9..].iter().sum::<u32>()
    );
}

pub(super) fn visible_frame_bytes(layout: FrameLayout) -> Result<u32, BackendError> {
    u32::from(layout.visible_width)
        .checked_mul(u32::from(layout.visible_height))
        .and_then(|luma| {
            u32::from(layout.visible_chroma_width())
                .checked_mul(u32::from(layout.visible_chroma_height()))
                .and_then(|chroma| luma.checked_add(chroma.checked_mul(2)?))
        })
        .ok_or(BackendError::InvalidState("visible frame length overflow"))
}

#[cfg(test)]
#[path = "playback_engine_tests.rs"]
mod tests;
