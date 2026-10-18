//! P4 playback pipeline. Drive and presentation backends own device access.
#[path = "playback_dts.rs"]
mod playback_dts;
use playback_dts::LinkDtsState;

use crate::{
    idct_pie::PieQ15InverseDct,
    motion_pie::PieMotionCompensation,
    psram::{
        Ac3Workspace, PsramArray, PsramBox, PsramBuffer, PsramCaptionScreens, PsramF32Buffer,
        PsramFrameFactory,
    },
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
    CssState, DataDirection, DvdMmcDevice, MmcCommandFailure, MmcCompletion, MmcDeviceError,
    MmcRequest, MmcTransport, commands,
};
use dvd_p4_mp2::{
    Decoder as Mp2Decoder, MAX_FRAME_LEN as MP2_MAX_FRAME_LEN,
    SAMPLES_PER_FRAME as MP2_SAMPLES_PER_FRAME, Workspace as Mp2Workspace,
};
use dvd_p4_mpeg_ps::{
    Event as PsEvent, MAX_UNIT_BYTES, ProgramStreamParser, Status as PsStatus, VideoPtsAssociator,
};
use dvd_p4_mpeg2::{
    DecodeLimits, DecodeProfiler, DecodeStatus, DecodedFrame, FinishProgress, FrameLayout,
    FrameStore, InverseDctKernel, InverseQuantizationKernel, MotionCompensationKernel,
    Mpeg2Decoder, VideoEvent, VideoFormat,
};
use dvd_p4_playback::mp2_audio::Mp2PacketStream;
use dvd_p4_playback::{audio::Ac3Packets, navigation::Domain, video_format, vob_route};
use dvd_p4_player_core::control::PlaybackControl;
use dvd_p4_player_core::presentation::{
    AudioConfig, AudioData, AudioEnd, SampleFormat, VideoConfig, VideoFrame,
};
use dvd_p4_player_core::{PresentationError, VideoTimeline};
use dvd_p4_udf::{UdfError, UdfFile, UdfReader};
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::VecDeque,
    fmt, io,
    sync::{
        Arc, Mutex, Weak,
        mpsc::{self, Receiver, Sender, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(all(
    not(feature = "playback-profile"),
    not(feature = "playback-frame-budget")
))]
type PlaybackProfiler = crate::frame_headroom::FrameHeadroomProfiler;
#[cfg(feature = "playback-profile")]
type PlaybackProfiler = crate::cycles::PlaybackProfiler;
#[cfg(all(not(feature = "playback-profile"), feature = "playback-frame-budget"))]
type PlaybackProfiler = crate::frame_budget::FrameBudgetProfiler;

#[cfg(feature = "playback-profile")]
pub(super) static VIDEO_COMMAND_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static AUDIO_COMMAND_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static FRAME_BUFFER_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static VIDEO_TRANSMIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
pub(super) static VIDEO_WRITER_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
pub(super) static VIDEO_WRITER_FRAMES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static AUDIO_TRANSMIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static VIDEO_CREDIT_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
pub(super) static AUDIO_CREDIT_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MMC_READ_TOTAL_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
static MMC_BEGIN_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
static MMC_FINISH_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MMC_READ_CALLS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MMC_READ_BYTES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MMC_READ_MAX_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MMC_READ_OVER_50MS: AtomicU32 = AtomicU32::new(0);
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
static CSS_COMPLETE_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
static CSS_SCRAMBLED_SECTORS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static BATCH_HANDOFF_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static BATCH_HANDOFF_CALLS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static BATCH_HANDOFF_FULL: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MMC_INPUT_WAIT_READS: AtomicU32 = AtomicU32::new(0);

// Link tasks can move between cores. Measure waits with a monotonic clock,
// and accumulate microseconds so a long stall cannot wrap a cycle counter.
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
pub(super) fn record_profile_elapsed(counter: &AtomicU32, started: Instant) {
    let micros = u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX);
    let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(micros))
    });
}

#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
static AC3_DECODE_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MP2_UNPACK_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MP2_HISTORY_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MP2_MATRIX_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MP2_WINDOW_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MP2_BUFFER_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MP2_PCM_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MP2_PUSH_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static MP2_PROFILE_FRAMES: AtomicU32 = AtomicU32::new(0);

#[cfg(feature = "playback-profile")]
fn record_mp2_cycles(counter: &AtomicU32, cycles: u64) {
    counter.fetch_add(u32::try_from(cycles).unwrap_or(u32::MAX), Ordering::Relaxed);
}
#[cfg(feature = "playback-timing")]
static MPEG_DECODE_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static DEMUX_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static VIDEO_PREP_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static CAPTION_PUSH_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static PTS_PUSH_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static FRAME_EMIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static CAPTION_PICTURE_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_PICTURE_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_UPDATE_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_VISIBLE_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_CHECK_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_RENDER_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_RENDER_COUNT: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_WAIT_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_DRAW_MICROS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-timing")]
static SUBTITLE_FORCED_MICROS: AtomicU32 = AtomicU32::new(0);

#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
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
const LINK_THREAD_STACK: usize = 64 * 1024;
// Host debug builds retain large parser temporaries on the stack. Use the
// normal host thread budget; this does not validate the ESP stack budget.
#[cfg(not(target_os = "espidf"))]
const LINK_THREAD_STACK: usize = 2 * 1024 * 1024;
// Main video runs on CPU0; link/audio is pinned to CPU1 before its first
// floating-point operation. Decode priority protects bounded slice work.
// Both tasks yield to system and USB service tasks.
pub(super) const DECODE_TASK_PRIORITY: u32 = 2;
pub(super) const LINK_TASK_PRIORITY: u32 = 1;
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

/// Metadata for a split receive; sector data stays in the caller's buffer.
#[derive(Default)]
pub(super) struct MmcReadProgress {
    pub received: usize,
    pub saw_data_end: bool,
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
    /// Advances a receive without waiting for a complete wire frame.
    /// Remote devices may use a bounded idle wait. Local devices can finish in one step.
    fn advance_mmc(
        &mut self,
        token: u32,
        request: MmcRequest,
        data: &mut [u8],
        _progress: &mut MmcReadProgress,
    ) -> Result<Option<MmcCompletion>, BackendError> {
        self.finish_mmc(token, request, data).map(Some)
    }
}

/// Presentation adapter for the platform pipeline. Storage and
/// backpressure units are independent of the companion wire encoding.
pub(super) trait OutputBackend {
    fn supports_surround(&self, _sample_rate: u32, _bits: u8) -> bool {
        false
    }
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
        overlay: Option<&SubtitlePixels>,
        overlay_generation: Option<u64>,
    ) -> Result<(), BackendError>;
    fn queue_video(
        &mut self,
        metadata: VideoFrame,
        frame: FrameToSend,
    ) -> Result<(), BackendError> {
        self.send_video(
            metadata,
            frame.layout,
            frame.pooled.as_ref(),
            frame.captions.as_deref(),
            frame.overlay.as_deref(),
            frame.overlay_generation,
        )
    }
    fn audio_capacity(&self) -> u32;
    fn audio_buffered_frames(&self) -> Option<u32> {
        None
    }
    /// Remaining host PCM duration, discounted for clock-report age.
    fn audio_reserve(&self) -> Option<Duration> {
        None
    }
    fn video_capacity(&self) -> u32;
    fn video_writer_idle(&self) -> bool {
        true
    }
    fn poll_video_writer(&mut self) -> Result<bool, BackendError> {
        Ok(self.video_writer_idle())
    }
    fn audio_packet_frames(&self) -> usize;
    /// Wait for presentation without ending the session. Synchronous sinks are drained.
    fn drain_output(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
    fn finish(&mut self) -> Result<(), BackendError>;
}

/// Input and control port. Display and audio sinks do not own player state.
/// A shared-link adapter may implement this port alongside drive and output.
pub(super) trait ControlBackend {
    fn take_css_state(&mut self) -> Option<CssState> {
        None
    }
    fn retain_css_state(&mut self, _state: CssState) -> Result<(), BackendError> {
        Ok(())
    }
    /// Changes whenever drive completion leaves retained disc data uncertain.
    fn media_generation(&self) -> u64 {
        0
    }
    fn control(&self) -> &PlaybackControl;
    fn control_mut(&mut self) -> &mut PlaybackControl;
    fn receive_async(&mut self) -> Result<(), BackendError>;
    fn set_root_menu_allowed(&mut self, _allowed: bool) {}
    /// Returns one semantic menu input received from the host.
    fn take_nav_input(&mut self) -> Option<dvd_p4_companion_protocol::NavInput> {
        None
    }
    fn menu_interrupt_requested(&self) -> bool {
        false
    }
    /// Reports the navigator domain and selected button to the host.
    fn menu_state(
        &mut self,
        _state: dvd_p4_companion_protocol::MenuState,
    ) -> Result<(), BackendError> {
        Ok(())
    }
    /// Replaces the displayed DVD overlay after a menu selection changes.
    fn menu_overlay(
        &mut self,
        _size: (u16, u16),
        _pixels: Option<&SubtitlePixels>,
        _forced: bool,
    ) -> Result<(), BackendError> {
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
    fn supports_surround(&self, _sample_rate: u32, _bits: u8) -> bool {
        false
    }
    fn menu_interrupt_requested(&self) -> bool {
        false
    }
    fn menu_interrupt_signal(&self) -> Option<Arc<AtomicBool>> {
        None
    }
    fn nav_input_queue(&self) -> Option<Arc<Mutex<VecDeque<dvd_p4_companion_protocol::NavInput>>>> {
        None
    }
    fn nav_paused(&self) -> Option<Arc<AtomicBool>> {
        None
    }
    fn root_menu_allowed(&self) -> Option<Arc<AtomicBool>> {
        None
    }
    /// True after all queued output has reached its presentation endpoint.
    /// Synchronous adapters need no additional wait.
    fn output_drained(&self) -> bool {
        true
    }
    fn audio_capacity(&self) -> u32;
    fn audio_buffered_frames(&self) -> Option<u32> {
        None
    }
    /// Remaining host PCM duration, discounted for clock-report age.
    fn audio_reserve(&self) -> Option<Duration> {
        None
    }
    fn video_capacity(&self) -> u32;
    fn video_writer_idle(&self) -> bool {
        true
    }
    fn audio_packet_frames(&self) -> usize;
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
    css_state: Option<PsramBox<CssState>>,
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
            css_state: None,
        }
    }

    pub(super) fn with_first_play(mut self, first_play: bool) -> Self {
        self.first_play = first_play;
        self
    }
}

impl<B> PlaybackSession<B> {
    fn note_drive_completion(&mut self, result: &Result<MmcCompletion, BackendError>) {
        // CSS access failures do not indicate a different disc or a bus reset.
        let css_access = result.as_ref().is_ok_and(|c| {
            c.host_status == 0
                && c.driver_status == 0
                && MmcCommandFailure::from(*c).asc == Some(0x6f)
        });
        if !css_access && !result.as_ref().is_ok_and(MmcCompletion::is_good) {
            self.media_generation = self.media_generation.wrapping_add(1);
            self.seek_cache.clear();
            self.metadata.clear();
            self.css_state = None;
        }
    }
}

impl<B: SessionAdapter> MmcTransport for PlaybackSession<B> {
    type Error = BackendError;
    fn css_media_generation(&self) -> u64 {
        self.media_generation
    }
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
    fn advance_mmc(
        &mut self,
        token: u32,
        request: MmcRequest,
        data: &mut [u8],
        progress: &mut MmcReadProgress,
    ) -> Result<Option<MmcCompletion>, BackendError> {
        let result = self
            .backend
            .bind(&mut self.control)
            .advance_mmc(token, request, data, progress);
        match &result {
            Ok(Some(completion)) => self.note_drive_completion(&Ok(*completion)),
            Err(_) => {
                self.note_drive_completion(&Err(BackendError::InvalidState("MMC receive failed")))
            }
            Ok(None) => {}
        }
        result
    }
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
    fn supports_surround(&self, sample_rate: u32, bits: u8) -> bool {
        self.backend.supports_surround(sample_rate, bits)
    }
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
        overlay: Option<&SubtitlePixels>,
        overlay_generation: Option<u64>,
    ) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).send_video(
            frame,
            layout,
            storage,
            captions,
            overlay,
            overlay_generation,
        )
    }
    fn queue_video(
        &mut self,
        metadata: VideoFrame,
        frame: FrameToSend,
    ) -> Result<(), BackendError> {
        self.backend
            .bind(&mut self.control)
            .queue_video(metadata, frame)
    }
    fn audio_capacity(&self) -> u32 {
        self.backend.audio_capacity()
    }
    fn audio_buffered_frames(&self) -> Option<u32> {
        self.backend.audio_buffered_frames()
    }
    fn audio_reserve(&self) -> Option<Duration> {
        self.backend.audio_reserve()
    }
    fn video_capacity(&self) -> u32 {
        self.backend.video_capacity()
    }
    fn video_writer_idle(&self) -> bool {
        self.backend.video_writer_idle()
    }
    fn poll_video_writer(&mut self) -> Result<bool, BackendError> {
        self.backend.bind(&mut self.control).poll_video_writer()
    }
    fn audio_packet_frames(&self) -> usize {
        self.backend.audio_packet_frames()
    }
    fn drain_output(&mut self) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).drain_output()
    }
    fn finish(&mut self) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).finish()
    }
}

impl<B: SessionAdapter> ControlBackend for PlaybackSession<B> {
    fn take_css_state(&mut self) -> Option<CssState> {
        self.css_state.take().map(PsramBox::into_inner)
    }
    fn retain_css_state(&mut self, state: CssState) -> Result<(), BackendError> {
        self.css_state = Some(
            PsramBox::try_new(state)
                .map_err(|error| BackendError::Io(std::io::Error::other(error)))?,
        );
        Ok(())
    }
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
    fn set_root_menu_allowed(&mut self, allowed: bool) {
        self.backend
            .bind(&mut self.control)
            .set_root_menu_allowed(allowed);
    }
    fn take_nav_input(&mut self) -> Option<dvd_p4_companion_protocol::NavInput> {
        self.backend.bind(&mut self.control).take_nav_input()
    }
    fn menu_interrupt_requested(&self) -> bool {
        self.backend.menu_interrupt_requested()
    }
    fn menu_state(
        &mut self,
        state: dvd_p4_companion_protocol::MenuState,
    ) -> Result<(), BackendError> {
        self.backend.bind(&mut self.control).menu_state(state)
    }
    fn menu_overlay(
        &mut self,
        size: (u16, u16),
        pixels: Option<&SubtitlePixels>,
        forced: bool,
    ) -> Result<(), BackendError> {
        self.backend
            .bind(&mut self.control)
            .menu_overlay(size, pixels, forced)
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
    /// CSS authentication, region, or key failures require a new caller action.
    Protection(String),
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
            Self::Protection(error) => write!(formatter, "CSS: {error}"),
        }
    }
}

impl std::error::Error for SessionFailure {}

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
        error @ (MmcDeviceError::CssResponse
        | MmcDeviceError::CssAuthentication
        | MmcDeviceError::CssRegion
        | MmcDeviceError::CssProtection
        | MmcDeviceError::CssDiscKey
        | MmcDeviceError::CssKey(_)) => SessionFailure::Protection(format!("{context}: {error:?}")),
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

// Initialization owns large CSS/UDF temporaries. Release that stack frame
// before the navigation loop calls the video and audio decoders.
#[inline(never)]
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
    let result = with_drive(transport, &mut metadata, |udf, metadata| {
        let manager = metadata.load(udf, 0)?;
        let generation = udf.device_mut().transport_mut().media_generation();
        let mut navigator =
            dvd_p4_playback::navigation::Navigator::from_manager(manager, 2 * 1024 * 1024)
                .map_err(|error| SessionFailure::Selection(format!("DVD navigation: {error}")))?;
        let region = dvd_p4_mmc::css::player_region(
            udf.device_mut().transport_mut(),
            u8::try_from(navigator.machine.system[20]).unwrap_or(0),
        )
        .map_err(|error| device_failure("DVD region check", error))?;
        navigator
            .set_player_region(region)
            .map_err(|error| SessionFailure::Selection(format!("DVD region check: {error}")))?;
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| SessionFailure::Media(format!("DVD random seed: {error}")))?;
        navigator.machine.seed_random(seed.subsec_nanos());
        Ok((navigator, generation))
    });
    transport.metadata = metadata;
    result
}

// Metadata reads happen only after navigation has rolled back a missing-set
// operation. Never replay external input or output as part of that transaction.
// Keep drive/CSS/UDF temporaries out of the long-lived navigation stack frame.
#[inline(never)]
fn resolve_navigation<B: SessionAdapter + Send + 'static, T>(
    transport: &mut PlaybackSession<B>,
    navigator: &mut dvd_p4_playback::navigation::Navigator<playback_metadata::IfoBytes>,
    generation: u64,
    operation: impl FnMut(
        &mut dvd_p4_playback::navigation::Navigator<playback_metadata::IfoBytes>,
    ) -> Result<T, Box<dyn std::error::Error>>,
) -> Result<T, Box<dyn std::error::Error>> {
    navigator.resolve(operation, |set| {
        let mut metadata = std::mem::take(&mut transport.metadata);
        let result = with_drive(transport, &mut metadata, |udf, metadata| {
            if udf.device_mut().transport_mut().media_generation() != generation {
                return Err(SessionFailure::Media(
                    "disc changed during navigation".into(),
                ));
            }
            metadata.load(udf, set)
        });
        transport.metadata = metadata;
        result.map_err(|error| Box::new(error) as Box<dyn std::error::Error>)
    })
}

fn navigation_failure(error: Box<dyn std::error::Error>) -> SessionFailure {
    match error.downcast::<SessionFailure>() {
        Ok(error) => *error,
        Err(error) => SessionFailure::Selection(format!("DVD navigation: {error}")),
    }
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
    let mut route = resolve_navigation(&mut transport, &mut navigator, generation, |nav| {
        nav.start()
    })
    .map_err(navigation_failure)?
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
        route = navigator
            .continuous_title_route(route)
            .map_err(|error| SessionFailure::Selection(format!("continuous DVD route: {error}")))?;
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
                root_menu_available: navigator.root_menu_available().map_err(|error| {
                    SessionFailure::Selection(format!("root menu availability: {error}"))
                })?,
                route: route.clone(),
            }),
        );
        transport = returned;
        let mut report = result?;
        total.vob_files = total.vob_files.max(report.vob_files);
        total.frames = total.frames.saturating_add(report.frames);
        total.dropped_frames = total.dropped_frames.saturating_add(report.dropped_frames);
        total.decoded_frames = total.decoded_frames.saturating_add(report.decoded_frames);
        total.private_packets = total.private_packets.saturating_add(report.private_packets);
        total.audio_frames = total.audio_frames.saturating_add(report.audio_frames);
        total.video_credit_wait_ms = total
            .video_credit_wait_ms
            .saturating_add(report.video_credit_wait_ms);
        if let Some(minimum) = report.audio_queue_min {
            total.audio_queue_min = Some(
                total
                    .audio_queue_min
                    .map_or(minimum, |old| old.min(minimum)),
            );
        }
        total.audio_queue_below_reserve = total
            .audio_queue_below_reserve
            .saturating_add(report.audio_queue_below_reserve);
        if report.menu_button_count != 0
            && let Some(selected) = report
                .subtitles
                .as_ref()
                .and_then(|subtitles| subtitles.pipeline.as_ref())
                .map(dvd_p4_playback::overlay::SubtitlePipeline::selected_button)
        {
            navigator.machine.system[8] = u16::from(selected) << 10;
        }
        let next = await_navigation(
            &mut transport,
            &mut navigator,
            generation,
            &route,
            &mut report,
        )?;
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

enum NavigationStep {
    Route(dvd_p4_playback::navigation::Route),
    Stay { unsupported: bool },
    Finished,
}
fn navigation_step(
    result: Result<Option<dvd_p4_playback::navigation::Route>, Box<dyn std::error::Error>>,
    completed: bool,
) -> Result<NavigationStep, SessionFailure> {
    match result {
        Ok(Some(route)) => Ok(NavigationStep::Route(route)),
        Ok(None) if completed => Ok(NavigationStep::Finished),
        Ok(None) => Ok(NavigationStep::Stay { unsupported: false }),
        Err(error) if error.is::<dvd_p4_playback::navigation::UnsupportedNavigation>() => {
            log::warn!("playback_proxy {error}; keep current route and wait for input");
            Ok(NavigationStep::Stay { unsupported: true })
        }
        Err(error) => Err(navigation_failure(error)),
    }
}
fn await_navigation<B: SessionAdapter + Send + 'static>(
    transport: &mut PlaybackSession<B>,
    navigator: &mut dvd_p4_playback::navigation::Navigator<playback_metadata::IfoBytes>,
    generation: u64,
    route: &dvd_p4_playback::navigation::Route,
    report: &mut VideoPlaybackReport,
) -> Result<Option<dvd_p4_playback::navigation::Route>, SessionFailure> {
    use dvd_p4_companion_protocol::{MenuState, NavAction};
    use dvd_p4_playback::overlay::{
        BUTTON_ACTION_DELAY_MS, MenuDirection, MenuInput, MenuInputContext,
    };

    enum Decision {
        End,
        Activate([u8; 8]),
        Root(u64),
    }
    let mut subtitles = report.subtitles.take();
    let still = navigator
        .still(route)
        .map_err(|error| SessionFailure::Selection(format!("DVD still duration: {error}")))?;
    let epoch = transport
        .control()
        .result(true)
        .map_err(|error| SessionFailure::Selection(format!("menu epoch: {error:?}")))?
        .epoch;
    let menu = !matches!(route.position.domain, Domain::Title(_)) || report.menu_button_count != 0;
    let mut state = MenuState {
        epoch,
        menu,
        waiting: still != 0,
        unsupported: false,
        count: report.menu_button_count,
        selected: subtitles
            .as_ref()
            .and_then(|subtitles| subtitles.pipeline.as_ref())
            .map_or(
                0,
                dvd_p4_playback::overlay::SubtitlePipeline::selected_button,
            )
            .min(report.menu_button_count),
    };
    transport.menu_state(state)?;
    let mut remaining = (still != 0 && still != 255).then(|| Duration::from_secs(u64::from(still)));
    let mut last_still_tick = Instant::now();
    let mut previewed = false;
    let mut pending = report.forced_action.take().map(Decision::Activate);
    let mut hold = false;
    loop {
        let decision = loop {
            if let Some(decision) = pending.take() {
                break decision;
            }
            let now = Instant::now();
            let output_drained =
                transport.poll_video_writer()? && transport.backend.output_drained();
            if output_drained
                && !transport.control().paused()
                && let Some(remaining) = &mut remaining
            {
                *remaining = remaining.saturating_sub(now.duration_since(last_still_tick));
            }
            last_still_tick = now;
            if let Some(input) = transport.take_nav_input() {
                if input.epoch != epoch {
                    continue;
                }
                if input.action == NavAction::RootMenu {
                    let tick = transport.control().played_tick().unwrap_or_else(|| {
                        subtitles
                            .as_ref()
                            .and_then(|state| {
                                state
                                    .last_picture
                                    .map(|(pts, _)| shift_pts(pts, state.output_pts_offset) * 8)
                            })
                            .unwrap_or(0)
                    });
                    break Decision::Root(tick);
                }
                if !menu {
                    continue;
                }
                let Some(subtitles) = subtitles.as_mut() else {
                    continue;
                };
                let Some((pts, size)) = subtitles.last_picture else {
                    continue;
                };
                let Some(pipeline) = subtitles.pipeline.as_mut() else {
                    continue;
                };
                let action = match input.action {
                    NavAction::Up => MenuInput::Move(MenuDirection::Up),
                    NavAction::Down => MenuInput::Move(MenuDirection::Down),
                    NavAction::Left => MenuInput::Move(MenuDirection::Left),
                    NavAction::Right => MenuInput::Move(MenuDirection::Right),
                    NavAction::Activate => MenuInput::Activate,
                    NavAction::Select(button) => MenuInput::Select {
                        button,
                        activate: true,
                    },
                    NavAction::Numeric(number) => MenuInput::Numeric {
                        number,
                        activate: true,
                    },
                    NavAction::Point { x, y, activate } => MenuInput::Point {
                        x: f64::from(x),
                        y: f64::from(y),
                        activate,
                    },
                    NavAction::RootMenu => unreachable!(),
                };
                let context = MenuInputContext {
                    pts_90khz: pts,
                    pgc_prohibited: route.prohibited,
                    paused: transport.control().paused(),
                    action_pending: false,
                };
                let Some(selection) = pipeline.menu_input(context, action) else {
                    continue;
                };
                navigator.machine.system[8] = u16::from(selection.button) << 10;
                state.selected = selection.button;
                state.unsupported = false;
                state.waiting = false;
                transport.menu_state(state)?;
                subtitles.action_pending = selection.action.is_some();
                let (pixels, forced) = subtitles.picture(pts, size)?;
                transport.menu_overlay(size, pixels.as_deref(), forced)?;
                if let Some(command) = selection.action {
                    thread::sleep(Duration::from_millis(BUTTON_ACTION_DELAY_MS));
                    break Decision::Activate(command);
                }
                state.waiting = hold || still != 0;
                transport.menu_state(state)?;
            }
            if output_drained
                && !transport.control().paused()
                && !hold
                && (still == 0 || remaining.is_some_and(|time| time.is_zero()))
            {
                log::info!(
                    "navigation_output_drained epoch={epoch} frames={} audio_frames={}",
                    report.frames,
                    report.audio_frames
                );
                break Decision::End;
            }
            if output_drained
                && !transport.control().paused()
                && !hold
                && remaining.is_some_and(|time| !time.is_zero())
                && !previewed
            {
                previewed = true;
                let begin = Instant::now();
                let result = resolve_navigation(transport, navigator, generation, |nav| {
                    nav.preview(|nav| nav.end(route).map(|_| ()))
                });
                match result {
                    Ok(()) => log::info!(
                        "navigation_still_preview epoch={epoch} elapsed_ms={}",
                        begin.elapsed().as_millis()
                    ),
                    Err(error) => log::warn!("navigation_still_preview epoch={epoch}: {error}"),
                }
                // Keep last_still_tick: metadata I/O uses the authored wait.
                // Recheck input and the deadline before blocking for more events.
                continue;
            }
            transport.receive_async()?;
        };

        let completion = matches!(decision, Decision::End);
        let result = match decision {
            Decision::End => {
                resolve_navigation(transport, navigator, generation, |nav| nav.end(route))
            }
            Decision::Activate(command) => {
                resolve_navigation(transport, navigator, generation, |nav| {
                    nav.activate(command)
                })
            }
            Decision::Root(tick) => {
                let segment = subtitles.as_ref().and_then(|state| {
                    state
                        .clock_segments
                        .iter()
                        .rev()
                        .find(|segment| tick / 8 >= segment.output_start)
                });
                let tick = if let Some(segment) = segment {
                    if let Some(index) = route
                        .cells
                        .iter()
                        .position(|cell| cell.first_sector.0 == segment.sector)
                    {
                        navigator.position.first_cell = route.position.first_cell + index as u8;
                    }
                    if let Some((_, chapter)) = route
                        .chapter_sectors
                        .iter()
                        .rev()
                        .find(|(sector, _)| *sector <= segment.sector)
                    {
                        navigator.position.chapter = *chapter;
                        navigator.machine.system[7] = *chapter;
                    }
                    tick.wrapping_sub(segment.offset * 8) & ((1 << 36) - 1)
                } else {
                    tick
                };
                resolve_navigation(transport, navigator, generation, |nav| nav.menu(tick))
            }
        };
        match navigation_step(result, completion || navigator.stopped)? {
            NavigationStep::Route(route) => return Ok(Some(route)),
            NavigationStep::Finished => return Ok(None),
            NavigationStep::Stay { unsupported } => {
                state.unsupported = unsupported;
                hold = true;
                remaining = None;
                state.waiting = true;
                if let Some(subtitles) = subtitles.as_mut() {
                    subtitles.action_pending = false;
                    if let Some((pts, size)) = subtitles.last_picture {
                        let (pixels, forced) = subtitles.picture(pts, size)?;
                        transport.menu_overlay(size, pixels.as_deref(), forced)?;
                    }
                }
                transport.menu_state(state)?;
            }
        }
    }
}

#[derive(Default)]
pub(super) struct VideoPlaybackReport {
    pub(super) vob_files: u8,
    pub(super) seek_anchor: Option<u32>,
    pub(super) frames: u64,
    pub(super) decoded_frames: u64,
    pub(super) dropped_frames: u64,
    pub(super) private_packets: u64,
    pub(super) audio_frames: u64,
    pub(super) video_credit_wait_ms: u64,
    pub(super) audio_queue_min: Option<u32>,
    pub(super) audio_queue_below_reserve: u64,
    forced_action: Option<[u8; 8]>,
    menu_button_count: u8,
    subtitles: Option<SubtitleState>,
}
impl std::fmt::Debug for VideoPlaybackReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoPlaybackReport")
            .field("seek_anchor", &self.seek_anchor)
            .field("frames", &self.frames)
            .field("decoded_frames", &self.decoded_frames)
            .field("dropped_frames", &self.dropped_frames)
            .field("audio_frames", &self.audio_frames)
            .field("private_packets", &self.private_packets)
            .finish_non_exhaustive()
    }
}

type CaptionPipeline = dvd_p4_playback::captions::Pipeline<crate::psram::PsramCaptionDecoder>;

/// Immutable packed RGBA pixels in native picture coordinates.
pub(super) struct SubtitlePixels {
    pub(super) rectangle: dvd_p4_companion_protocol::overlay::OverlayRect,
    pub(super) pixels: PsramBuffer,
}
impl AsRef<[u8]> for SubtitlePixels {
    fn as_ref(&self) -> &[u8] {
        self.pixels.as_ref()
    }
}
impl SubtitlePixels {
    pub(super) fn visible_bounds(
        &self,
        size: (u16, u16),
    ) -> Result<Option<dvd_p4_companion_protocol::overlay::OverlayRect>, BackendError> {
        use dvd_p4_companion_protocol::overlay::OverlayRect;
        if !self.rectangle.fits(size.0, size.1) || self.as_ref().len() != self.rectangle.byte_len()
        {
            return Err(BackendError::InvalidState(
                "DVD overlay rectangle or length",
            ));
        }
        Ok(
            OverlayRect::bounds(self.as_ref(), self.rectangle.width, self.rectangle.height)?.map(
                |mut rect| {
                    rect.x += self.rectangle.x;
                    rect.y += self.rectangle.y;
                    rect
                },
            ),
        )
    }
}

/// Decoded frame handed from the decode task to the link transmitter, keyed by
/// its presentation timestamp so the link task can stamp the current epoch.
pub(super) struct FrameToSend {
    pub(super) overlay: Option<Arc<SubtitlePixels>>,
    pub(super) overlay_generation: Option<u64>,
    pub(super) captions: Option<PsramCaptionScreens>,
    pub(super) pts_90khz: u64,
    pub(super) duration_90khz: u32,
    pub(super) layout: FrameLayout,
    pub(super) picture_flags: u16,
    pub(super) data_len: u32,
    pub(super) pooled: PooledFrame<PsramBuffer>,
}

/// Interleaved PCM produced from one selected audio packet.
struct AudioToSend {
    buffer: PsramBuffer,
    offset: usize,
    len: usize,
    first_sample: u64,
    first_timestamp_720khz: u64,
    frame_bytes: usize,
    sample_rate_hz: u32,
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
    let skip = dvd_p4_playback::preroll::audio_skip_rate(
        audio.first_timestamp_720khz,
        audio.len / audio.frame_bytes,
        target,
        audio.sample_rate_hz,
    );
    if skip == audio.len / audio.frame_bytes {
        return Ok(false);
    }
    let bytes = skip * audio.frame_bytes;
    audio.offset += bytes;
    audio.len -= bytes;
    audio.first_timestamp_720khz = audio
        .first_timestamp_720khz
        .checked_add(skip as u64 * 720_000 / u64::from(audio.sample_rate_hz))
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
    NewFormat(VideoFormat, Option<AudioStream>),
    /// Drain the old A/V epoch, then configure a changed continuous-cell format.
    ContinueFormat(VideoFormat, Option<AudioStream>),
    /// Transmit decoded LPCM under receiver credit, then recycle its buffer.
    Audio(AudioToSend),
    Ac3Packet {
        payload: Vec<u8>,
        pts_90khz: Option<u64>,
        channels: u8,
    },
    Ac3Reset,
    Ac3ClockSegment,
    DtsPacket {
        payload: Vec<u8>,
        pts_90khz: Option<u64>,
    },
    DtsReset,
    /// All selected PCM has been produced for the current epoch.
    AudioEnd,
    /// Close the current audio prefix after a navigation action.
    CancelRoute,
    /// Transmit a decoded frame under receiver credit.
    Frame(FrameToSend),
    MenuOverlay {
        size: (u16, u16),
        pixels: Option<Arc<SubtitlePixels>>,
        forced: bool,
        count: u8,
        selected: u8,
    },
    MenuState {
        count: u8,
        selected: u8,
    },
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
    prohibited: u32,
    root_menu_bit: u8,
}

#[derive(Clone, Copy)]
struct NavigationRead {
    sector: u32,
    cell: Cell,
    clock_reset: bool,
}

const PTS_MASK: u64 = (1 << 33) - 1;

fn shift_pts(pts: u64, offset: u64) -> u64 {
    pts.wrapping_add(offset) & PTS_MASK
}

#[derive(Clone, Copy)]
struct ClockSegment {
    output_start: u64,
    offset: u64,
    sector: u32,
}

#[derive(Default)]
struct SubtitleState {
    output_pts_offset: u64,
    continuation_format: Option<VideoFormat>,
    clock_segments: Vec<ClockSegment>,
    single_reference_end: Option<u32>,
    route: Option<SubtitleRoute>,
    pipeline: Option<dvd_p4_playback::overlay::SubtitlePipeline>,
    codes: Option<dvd_p4_playback::overlay::SpuCodeCache<PsramBuffer>>,
    current: Option<Arc<SubtitlePixels>>,
    generation: u64,
    live: Vec<Weak<SubtitlePixels>>,
    forced_action: Option<[u8; 8]>,
    menu_button_count: u8,
    last_picture: Option<(u64, (u16, u16))>,
    action_pending: bool,
    live_inputs: Option<Arc<Mutex<VecDeque<dvd_p4_companion_protocol::NavInput>>>>,
    nav_paused: Option<Arc<AtomicBool>>,
    action_interrupt: Option<Arc<AtomicBool>>,
    root_interrupt: Option<Arc<AtomicBool>>,
    root_menu_allowed: Option<Arc<AtomicBool>>,
    last_menu_state: Option<(u8, u8)>,
}
struct LiveMenuUpdate {
    pixels: Option<Arc<SubtitlePixels>>,
    forced: bool,
    count: u8,
    selected: u8,
    action: Option<[u8; 8]>,
    size: (u16, u16),
}
impl SubtitleState {
    fn interrupted(&self) -> bool {
        self.action_interrupt
            .as_ref()
            .is_some_and(|signal| signal.load(Ordering::Acquire))
            || self
                .root_interrupt
                .as_ref()
                .is_some_and(|signal| signal.load(Ordering::Acquire))
    }
    fn poll_live_menu(
        &mut self,
        pts: u64,
        size: (u16, u16),
    ) -> Result<Option<LiveMenuUpdate>, SessionFailure> {
        use dvd_p4_companion_protocol::NavAction;
        use dvd_p4_playback::overlay::{MenuDirection, MenuInput, MenuInputContext};
        if self.interrupted() {
            return Ok(None);
        }
        let Some(queue) = &self.live_inputs else {
            return Ok(None);
        };
        let Some(input) = queue.lock().expect("navigation queue").front().copied() else {
            return Ok(None);
        };
        if input.action == NavAction::RootMenu
            || self
                .nav_paused
                .as_ref()
                .is_some_and(|paused| paused.load(Ordering::Acquire))
        {
            return Ok(None);
        }
        let Some(navigation) = self.route.and_then(|route| route.navigation) else {
            return Ok(None);
        };
        let Some(pipeline) = self.pipeline.as_mut() else {
            return Ok(None);
        };
        if !pipeline.highlight_active(pts) {
            return Ok(None);
        }
        let previous_button = pipeline.selected_button();
        let action = match input.action {
            NavAction::Up => MenuInput::Move(MenuDirection::Up),
            NavAction::Down => MenuInput::Move(MenuDirection::Down),
            NavAction::Left => MenuInput::Move(MenuDirection::Left),
            NavAction::Right => MenuInput::Move(MenuDirection::Right),
            NavAction::Activate => MenuInput::Activate,
            NavAction::Select(button) => MenuInput::Select {
                button,
                activate: true,
            },
            NavAction::Numeric(number) => MenuInput::Numeric {
                number,
                activate: true,
            },
            NavAction::Point { x, y, activate } => MenuInput::Point {
                x: f64::from(x),
                y: f64::from(y),
                activate,
            },
            NavAction::RootMenu => unreachable!(),
        };
        let selection = pipeline.menu_input(
            MenuInputContext {
                pts_90khz: pts,
                pgc_prohibited: navigation.prohibited,
                paused: false,
                action_pending: self.action_pending,
            },
            action,
        );
        queue.lock().expect("navigation queue").pop_front();
        let Some(selection) = selection else {
            return Ok(None);
        };
        if selection.button == previous_button && selection.action.is_none() {
            return Ok(None);
        }
        self.action_pending = selection.action.is_some();
        let (pixels, forced) = self.picture(pts, size)?;
        Ok(Some(LiveMenuUpdate {
            pixels,
            forced,
            count: self.menu_button_count,
            selected: selection.button,
            action: selection.action,
            size,
        }))
    }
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
            dvd_p4_playback::overlay::SubtitlePipeline::new(route.stream, 128 * 1024)
                .map_err(|e| format!("subtitle route: {e}"))?,
        );
        self.route = Some(route);
        if let Some(codes) = &mut self.codes {
            codes.invalidate();
        }
        self.current = None;
        self.last_menu_state = None;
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
            self.single_reference_end = nav.single_reference_end;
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
                if let Some(interrupt) = &self.action_interrupt {
                    interrupt.store(true, Ordering::Release);
                }
            }
            if let Some(navigation) = self.route.and_then(|route| route.navigation)
                && let Some(allowed) = &self.root_menu_allowed
            {
                allowed.store(
                    (navigation.prohibited | pipeline.menu_prohibited(pts))
                        & (1 << navigation.root_menu_bit)
                        == 0,
                    Ordering::Release,
                );
            }
        }
        Ok(())
    }

    fn picture(
        &mut self,
        pts: u64,
        size: (u16, u16),
    ) -> Result<(Option<Arc<SubtitlePixels>>, bool), SessionFailure> {
        self.last_picture = Some((pts, size));
        #[cfg(feature = "playback-timing")]
        let phase_started = Instant::now();
        self.advance(pts)?;
        #[cfg(feature = "playback-timing")]
        SUBTITLE_UPDATE_MICROS.fetch_add(
            u32::try_from(phase_started.elapsed().as_micros()).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        let Some(pipeline) = &mut self.pipeline else {
            return Ok((None, false));
        };
        #[cfg(feature = "playback-timing")]
        let phase_started = Instant::now();
        let visible = pipeline
            .visible(pts)
            .map_err(|e| format!("subtitle state: {e}"))?;
        #[cfg(feature = "playback-timing")]
        SUBTITLE_VISIBLE_MICROS.fetch_add(
            u32::try_from(phase_started.elapsed().as_micros()).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        if !visible {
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
        #[cfg(feature = "playback-timing")]
        let phase_started = Instant::now();
        let needs_render = self.current.is_none()
            || pipeline
                .needs_render(pts, size, &palette, self.action_pending, enabled)
                .map_err(|e| format!("subtitle cache: {e}"))?;
        #[cfg(feature = "playback-timing")]
        SUBTITLE_CHECK_MICROS.fetch_add(
            u32::try_from(phase_started.elapsed().as_micros()).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
        if needs_render {
            #[cfg(feature = "playback-timing")]
            let phase_started = Instant::now();
            #[cfg(feature = "playback-timing")]
            SUBTITLE_RENDER_COUNT.fetch_add(1, Ordering::Relaxed);
            if self.codes.is_none() {
                self.codes = Some(dvd_p4_playback::overlay::SpuCodeCache::new(
                    PsramBuffer::try_allocate(720 * 576)
                        .map_err(|e| format!("subtitle scratch: {e}"))?,
                ));
            }
            #[cfg(feature = "playback-timing")]
            let wait_started = Instant::now();
            loop {
                self.live.retain(|buffer| buffer.strong_count() != 0);
                if self.live.len() < 4 {
                    break;
                }
                // The link task releases queued pictures independently. A closed
                // command receiver drops those references and also ends this wait.
                thread::sleep(Duration::from_millis(1));
            }
            #[cfg(feature = "playback-timing")]
            SUBTITLE_WAIT_MICROS.fetch_add(
                u32::try_from(wait_started.elapsed().as_micros()).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            let Some(area) = pipeline
                .render_area(pts, size, enabled)
                .map_err(|e| format!("subtitle area: {e}"))?
            else {
                self.current = None;
                return Ok((None, false));
            };
            let rectangle = dvd_p4_companion_protocol::overlay::OverlayRect {
                x: area.left,
                y: area.top,
                width: area.right - area.left + 1,
                height: area.bottom - area.top + 1,
            };
            let mut pixels = PsramBuffer::try_allocate(rectangle.byte_len())
                .map_err(|e| format!("subtitle canvas: {e}"))?;
            #[cfg(feature = "playback-timing")]
            let draw_started = Instant::now();
            pipeline
                .render_cropped_into(
                    pts,
                    size,
                    &palette,
                    self.action_pending,
                    enabled,
                    pixels.as_mut(),
                    self.codes.as_mut().expect("subtitle scratch allocated"),
                )
                .map_err(|e| SessionFailure::Stream(format!("subtitle render: {e}")))?;
            #[cfg(feature = "playback-timing")]
            SUBTITLE_DRAW_MICROS.fetch_add(
                u32::try_from(draw_started.elapsed().as_micros()).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            let pixels = Arc::new(SubtitlePixels { rectangle, pixels });
            self.live.push(Arc::downgrade(&pixels));
            self.generation = self.generation.wrapping_add(1);
            self.current = Some(pixels);
            #[cfg(feature = "playback-timing")]
            SUBTITLE_RENDER_MICROS.fetch_add(
                u32::try_from(phase_started.elapsed().as_micros()).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
        }
        #[cfg(feature = "playback-timing")]
        let phase_started = Instant::now();
        let forced = pipeline
            .forced(pts)
            .map_err(|e| format!("subtitle forced state: {e}"))?;
        #[cfg(feature = "playback-timing")]
        SUBTITLE_FORCED_MICROS.fetch_add(
            u32::try_from(phase_started.elapsed().as_micros()).unwrap_or(u32::MAX),
            Ordering::Relaxed,
        );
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
    audio_queue_min_total: Option<u32>,
    audio_queue_below_reserve_total: u64,
}

/// Decode-task tallies folded into the combined report.
#[derive(Default)]
struct DecodeReport {
    decoded_frames: u64,
    private_packets: u64,
    forced_action: Option<[u8; 8]>,
    menu_button_count: u8,
    subtitles: Option<SubtitleState>,
}

/// Current A/V epoch kept on the link task.
#[derive(Default)]
struct AvState {
    epoch: u32,
    end_sample: u64,
    /// Source sample index at the start of this output epoch.
    sample_base: u64,
    audio_ended: bool,
    ac3: Option<LinkAc3State>,
    dts: Option<LinkDtsState>,
}

struct LinkAc3State {
    decoder: Option<PsramBox<Ac3Packets<Ac3Workspace, PsramF32Buffer, PsramBuffer>>>,
    free: Vec<PsramBuffer>,
    pending: Vec<AudioToSend>,
    allocated: usize,
    resume_tick: Option<u64>,
    first_kept_sample: Option<u64>,
    end_seen: bool,
}

impl LinkAc3State {
    fn new(resume_tick: Option<u64>) -> Self {
        Self {
            decoder: None,
            free: Vec::new(),
            pending: Vec::with_capacity(AUDIO_PACKET_BUFFER_COUNT),
            allocated: 0,
            resume_tick,
            first_kept_sample: None,
            end_seen: false,
        }
    }

    fn reset(&mut self) {
        self.decoder = None;
        self.first_kept_sample = None;
        self.end_seen = false;
        for audio in self.pending.drain(..) {
            self.free.push(audio.buffer);
        }
    }

    fn push<B: PlaybackBackend>(
        &mut self,
        transport: &mut B,
        payload: &[u8],
        pts_90khz: Option<u64>,
        channels: u8,
        av: &mut AvState,
        report: &mut LinkReport,
    ) -> Result<(), SessionFailure> {
        let output_channels = if channels == 6 && transport.supports_surround(48_000, 16) {
            6
        } else {
            2
        };
        let frame_bytes = usize::from(output_channels) * 2;
        if self.decoder.is_none() {
            self.decoder = Some(allocate_ac3(channels, output_channels)?);
        }
        let decoder = self.decoder.as_mut().expect("AC-3 decoder initialized");
        let free = &mut self.free;
        let pending = &mut self.pending;
        let allocated = &mut self.allocated;
        let first_kept_sample = &mut self.first_kept_sample;
        let resume_tick = self.resume_tick;
        let mut delivery_error = None;
        #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
        let decode_started = Instant::now();
        #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
        let mut delivery_time = Duration::ZERO;
        let result = decoder.push(payload, pts_90khz, &mut |metadata, samples| {
            #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
            let delivery_started = Instant::now();
            let delivery = (|| {
                let mut buffer = if let Some(buffer) = free.pop() {
                    buffer
                } else if *allocated < AUDIO_PACKET_BUFFER_COUNT {
                    let buffer =
                        PsramBuffer::try_allocate(1536 * frame_bytes).map_err(|error| {
                            SessionFailure::Media(format!("AC-3 packet buffer: {error}"))
                        })?;
                    *allocated += 1;
                    buffer
                } else {
                    return Err(SessionFailure::Media(
                        "AC-3 data preceded video format beyond the bounded packet pool".into(),
                    ));
                };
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
                    frame_bytes,
                    sample_rate_hz: AUDIO_SAMPLE_RATE,
                };
                if !trim_audio(&mut audio, resume_tick, first_kept_sample)? {
                    free.push(audio.buffer);
                    return Ok(());
                }
                if av.epoch == 0 {
                    pending.push(audio);
                } else {
                    let frames = send_lpcm_audio(transport, &audio, av.sample_base)?;
                    av.end_sample = audio
                        .first_sample
                        .checked_sub(av.sample_base)
                        .and_then(|first| first.checked_add(frames))
                        .ok_or(BackendError::InvalidState("final audio sample overflow"))?;
                    report.audio_frames = report.audio_frames.saturating_add(frames);
                    free.push(audio.buffer);
                }
                Ok(())
            })();
            #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
            {
                delivery_time += delivery_started.elapsed();
            }
            if let Err(error) = delivery {
                delivery_error = Some(error);
                return Err(io::Error::other("AC-3 output cancelled"));
            }
            Ok(())
        });
        #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
        {
            let micros = u32::try_from(
                decode_started
                    .elapsed()
                    .saturating_sub(delivery_time)
                    .as_micros(),
            )
            .unwrap_or(u32::MAX);
            let _ = AC3_DECODE_MICROS.try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.saturating_add(micros))
            });
        }
        if let Some(error) = delivery_error {
            return Err(error);
        }
        result.map_err(|error| SessionFailure::Stream(format!("DVD AC-3: {error}")))
    }

    fn flush_pending<B: PlaybackBackend>(
        &mut self,
        transport: &mut B,
        av: &mut AvState,
        report: &mut LinkReport,
    ) -> Result<(), SessionFailure> {
        for audio in self.pending.drain(..) {
            let frames = send_lpcm_audio(transport, &audio, av.sample_base)?;
            av.end_sample = audio
                .first_sample
                .checked_sub(av.sample_base)
                .and_then(|first| first.checked_add(frames))
                .ok_or(BackendError::InvalidState("final audio sample overflow"))?;
            report.audio_frames = report.audio_frames.saturating_add(frames);
            self.free.push(audio.buffer);
        }
        if self.end_seen {
            finish_link_audio(transport, av)?;
            self.end_seen = false;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), SessionFailure> {
        let decoder = self
            .decoder
            .as_ref()
            .ok_or_else(|| SessionFailure::Media("no selected AC-3 stream".into()))?;
        if decoder.pending_bytes() != 0 {
            return Err(SessionFailure::Media("incomplete final AC-3 frame".into()));
        }
        self.end_seen = true;
        Ok(())
    }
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
            let buffer = PsramBuffer::try_allocate(MAX_UNIT_BYTES * 2).map_err(|error| {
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
fn allocate_ac3(
    channels: u8,
    output_channels: u8,
) -> Result<PsramBox<Ac3Packets<Ac3Workspace, PsramF32Buffer, PsramBuffer>>, SessionFailure> {
    let work = Ac3Workspace::try_allocate().map_err(|e| format!("AC-3 workspace: {e}"))?;
    let native =
        PsramF32Buffer::try_allocate(9216).map_err(|e| format!("AC-3 native samples: {e}"))?;
    let pcm = PsramBuffer::try_allocate(1536 * usize::from(output_channels) * 2)
        .map_err(|e| format!("AC-3 PCM samples: {e}"))?;
    let packets = Ac3Packets::with_storage(channels, output_channels, work, native, pcm)
        .map_err(|e| format!("AC-3 buffers: {e}"))?;
    PsramBox::try_new(packets)
        .map_err(|error| SessionFailure::Media(format!("AC-3 packet storage: {error}")))
}

/// Selected MP2 decoder and caller-owned PSRAM work buffers.
struct Mp2DecodeState {
    packets: Mp2PacketStream<PsramBuffer>,
    decoder: PsramArray<Mp2Decoder>,
    work: PsramArray<Mp2Workspace>,
    native: PsramF32Buffer,
}

impl Mp2DecodeState {
    #[inline(never)]
    fn new(channels: u8) -> Result<Self, SessionFailure> {
        let encoded = PsramBuffer::try_allocate(MP2_MAX_FRAME_LEN)
            .map_err(|error| SessionFailure::Media(format!("MP2 frame buffer: {error}")))?;
        let mut decoder = PsramArray::try_allocate(1)
            .map_err(|error| SessionFailure::Media(format!("MP2 decoder: {error}")))?;
        decoder
            .push(Mp2Decoder::new())
            .map_err(|_| SessionFailure::Media("MP2 decoder slot".into()))?;
        #[cfg(feature = "playback-profile")]
        decoder.as_mut()[0].set_profile_clock(crate::cycles::cycle_count);
        let mut work = PsramArray::try_allocate(1)
            .map_err(|error| SessionFailure::Media(format!("MP2 workspace: {error}")))?;
        work.push(Mp2Workspace::default())
            .map_err(|_| SessionFailure::Media("MP2 workspace slot".into()))?;
        Ok(Self {
            packets: Mp2PacketStream::with_storage(channels, encoded)
                .map_err(|error| SessionFailure::Selection(format!("MP2 stream: {error}")))?,
            decoder,
            work,
            native: PsramF32Buffer::try_allocate(MP2_SAMPLES_PER_FRAME * 2)
                .map_err(|error| SessionFailure::Media(format!("MP2 PCM: {error}")))?,
        })
    }
}

/// Selected LPCM or MP2 decoder plus packets awaiting the first video configuration.
struct LpcmDecodeState<'a> {
    decoder: Option<LpcmDecoder>,
    mp2: Option<Mp2DecodeState>,

    buffers: AudioBufferPool<'a>,
    pending: Vec<AudioToSend>,
    discarded_unanchored_frames: u64,
    header_disagreements: u64,
    selected: Option<AudioStream>,
    output_channels: u8,
    resume_tick: Option<u64>,
    first_kept_sample: Option<u64>,
    end_seen: bool,
    end_sent: bool,
}

impl<'a> LpcmDecodeState<'a> {
    fn new(
        returned: &'a Receiver<PsramBuffer>,
        resume_tick: Option<u64>,
        output_channels: u8,
    ) -> Self {
        Self {
            decoder: None,
            mp2: None,

            buffers: AudioBufferPool::new(returned),
            pending: Vec::with_capacity(AUDIO_PACKET_BUFFER_COUNT),
            discarded_unanchored_frames: 0,
            header_disagreements: 0,
            selected: None,
            output_channels,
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
        self.mp2 = None;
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
        if selected.codec == AudioCodec::Mp2 {
            return Ok(());
        }
        if selected.codec == AudioCodec::Ac3 {
            if payload.first().copied() != Some(0x80 + selected.stream_number) {
                return Ok(());
            }
            let mut encoded = Vec::new();
            encoded.try_reserve_exact(payload.len()).map_err(|error| {
                SessionFailure::Media(format!("AC-3 handoff allocation: {error}"))
            })?;
            encoded.extend_from_slice(payload);
            return send_command(
                command_tx,
                LinkCommand::Ac3Packet {
                    payload: encoded,
                    pts_90khz,
                    channels: selected.channels,
                },
            );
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
            let header = LpcmPacketHeader::parse(payload).map_err(|error| {
                SessionFailure::Stream(format!("DVD LPCM header failed: {error:?}"))
            })?;
            if header.format.channels != selected.channels
                || selected.lpcm.is_some_and(|expected| {
                    header.format.sample_rate_hz != expected.sample_rate_hz
                        || header.format.bits_per_sample != expected.bits_per_sample
                })
            {
                return Err(SessionFailure::Stream(
                    "DVD LPCM PES format differs from IFO".into(),
                ));
            }
            self.decoder = Some(
                LpcmDecoder::new(substream_id - 0xa0)
                    .map_err(|error| format!("DVD LPCM selection failed: {error:?}"))?,
            );
            log::info!(
                "playback_proxy lpcm_selected substream=0x{substream_id:02x} rate={} bits={} channels={}",
                header.format.sample_rate_hz,
                header.format.bits_per_sample,
                header.format.channels
            );
        }
        let decoder = self.decoder.as_mut().expect("LPCM decoder initialized");
        if decoder.substream_id() != substream_id {
            return Ok(());
        }

        let format = LpcmPacketHeader::parse(payload)
            .map_err(|error| SessionFailure::Stream(format!("DVD LPCM header failed: {error:?}")))?
            .format;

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

        let sample_bytes = if format.bits_per_sample == 16 { 2 } else { 3 };
        let output_channels: u8 = if format.channels == 6 && self.output_channels == 6 {
            6
        } else {
            2
        };
        let frame_bytes = sample_bytes * usize::from(output_channels);
        if output_channels == 2 && format.channels != 2 {
            dvd_p4_playback::audio::fold_lpcm_stereo(
                buffer.as_mut(),
                output.sample_frames,
                format.channels,
                format.bits_per_sample,
            );
        }
        let decoded_bytes = output.sample_frames * frame_bytes;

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
            .checked_mul(frame_bytes)
            .ok_or_else(|| "DVD LPCM output offset overflow".to_owned())?;
        let len = decoded_bytes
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
            frame_bytes,
            sample_rate_hz: format.sample_rate_hz,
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

    #[allow(clippy::cast_possible_truncation)]
    fn push_mpeg(
        &mut self,
        stream_id: u8,
        payload: &[u8],
        pts_90khz: Option<u64>,
        video_configured: bool,
        command_tx: &SyncSender<LinkCommand>,
    ) -> Result<(), SessionFailure> {
        let Some(selected) = self.selected.filter(|selected| {
            selected.codec == AudioCodec::Mp2 && selected.substream_id() == stream_id
        }) else {
            return Ok(());
        };
        if self.mp2.is_none() {
            self.mp2 = Some(Mp2DecodeState::new(selected.channels)?);
            log::info!(
                "playback_proxy mp2_selected stream=0x{stream_id:02x} channels={}",
                selected.channels
            );
        }
        let Mp2DecodeState {
            packets,
            decoder,
            work,
            native,
        } = self.mp2.as_mut().expect("MP2 initialized");
        let buffers = &mut self.buffers;
        let pending = &mut self.pending;
        let first_kept_sample = &mut self.first_kept_sample;
        let resume_tick = self.resume_tick;
        let mut delivery_error = None;
        #[cfg(feature = "playback-profile")]
        let push_started = crate::cycles::cycle_count();
        let result = packets.push_packet(payload, pts_90khz, |frame, start| {
            let info = decoder.as_mut()[0]
                .decode_frame(frame, native.as_mut(), &mut work.as_mut()[0])
                .map_err(|error| io::Error::other(format!("MP2 decode: {error:?}")))?;
            #[cfg(feature = "playback-profile")]
            {
                let profile = decoder.as_mut()[0].take_profile();
                record_mp2_cycles(&MP2_UNPACK_CYCLES, profile.unpack);
                record_mp2_cycles(&MP2_HISTORY_CYCLES, profile.history);
                record_mp2_cycles(&MP2_MATRIX_CYCLES, profile.matrix);
                record_mp2_cycles(&MP2_WINDOW_CYCLES, profile.window);
                MP2_PROFILE_FRAMES.fetch_add(
                    u32::try_from(profile.frames).unwrap_or(u32::MAX),
                    Ordering::Relaxed,
                );
            }
            let Some(start) = start else {
                return Ok(());
            };
            let delivery = (|| {
                #[cfg(feature = "playback-profile")]
                let buffer_started = crate::cycles::cycle_count();
                let buffer = buffers.take(video_configured);
                #[cfg(feature = "playback-profile")]
                MP2_BUFFER_CYCLES.fetch_add(
                    crate::cycles::elapsed_since(buffer_started),
                    Ordering::Relaxed,
                );
                let mut buffer = buffer?;
                #[cfg(feature = "playback-profile")]
                let pcm_started = crate::cycles::cycle_count();
                for (index, samples) in native.as_mut()[..info.samples_written]
                    .chunks_exact(usize::from(selected.channels))
                    .enumerate()
                {
                    for side in 0..2 {
                        let value = *samples.get(side).unwrap_or(&samples[0]);
                        let value = (value * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
                        let offset = index * BYTES_PER_SAMPLE_FRAME + side * 2;
                        buffer.as_mut()[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
                    }
                }
                #[cfg(feature = "playback-profile")]
                MP2_PCM_CYCLES
                    .fetch_add(crate::cycles::elapsed_since(pcm_started), Ordering::Relaxed);
                let mut audio = AudioToSend {
                    buffer,
                    offset: 0,
                    len: MP2_SAMPLES_PER_FRAME * BYTES_PER_SAMPLE_FRAME,
                    first_sample: start.first_sample,
                    first_timestamp_720khz: start.first_tick_720khz,
                    frame_bytes: BYTES_PER_SAMPLE_FRAME,
                    sample_rate_hz: AUDIO_SAMPLE_RATE,
                };
                if !trim_audio(&mut audio, resume_tick, first_kept_sample)? {
                    buffers.put(audio.buffer);
                } else if video_configured {
                    send_command(command_tx, LinkCommand::Audio(audio))?;
                } else {
                    pending.push(audio);
                }
                Ok(())
            })();
            match delivery {
                Ok(()) => Ok(()),
                Err(error) => {
                    delivery_error = Some(error);
                    Err(io::Error::other("MP2 output cancelled"))
                }
            }
        });
        #[cfg(feature = "playback-profile")]
        MP2_PUSH_CYCLES.fetch_add(
            crate::cycles::elapsed_since(push_started),
            Ordering::Relaxed,
        );
        if let Some(error) = delivery_error {
            return Err(error);
        }
        result.map_err(|error| SessionFailure::Stream(format!("DVD MP2: {error}")))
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
        if matches!(selected.codec, AudioCodec::Ac3 | AudioCodec::Dts) {
            return Ok(());
        }
        if selected.codec == AudioCodec::Mp2 {
            return self
                .mp2
                .as_ref()
                .ok_or_else(|| SessionFailure::Media("no selected MP2 stream".into()))?
                .packets
                .finish(false)
                .map(|_| ())
                .map_err(|error| SessionFailure::Stream(format!("DVD MP2 end: {error}")));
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

/// Reads one resolved unit at a time, bounded by the VOB file and sector buffer.
struct VobReader<'a> {
    continuous: bool,
    subtitles: SubtitleRoute,
    vobs: &'a [Option<UdfFile>; 9],
    cells: &'a [Cell],
    cell: usize,
    sector: u64,
    audio: Option<AudioStream>,
    cursor: dvd_p4_playback::angle::Cursor<'a>,
    span: Option<Cell>,
}
impl<'a> VobReader<'a> {
    fn new(
        vobs: &'a [Option<UdfFile>; 9],
        cells: &'a [Cell],
        audio: Option<AudioStream>,
        subtitles: SubtitleRoute,
    ) -> io::Result<Self> {
        let total = vobs
            .iter()
            .flatten()
            .map(|file| file.information_length / 2048)
            .sum();
        Ok(Self {
            continuous: false,
            subtitles,
            vobs,
            cells,
            audio,
            cell: 0,
            sector: u64::from(
                cells
                    .first()
                    .ok_or_else(|| io::Error::other("empty route"))?
                    .first_sector
                    .0,
            ),
            cursor: dvd_p4_playback::angle::Cursor::new(cells, total)?,
            span: None,
        })
    }
    fn start_at(&mut self, sector: u32) -> Result<(), SessionFailure> {
        self.cursor
            .start_at(sector)
            .map_err(|error| SessionFailure::Selection(error.to_string()))?;
        self.span = None;
        Ok(())
    }
    fn navigation_read(&self, blocks: u32) -> Option<NavigationRead> {
        (self.subtitles.navigation.is_some() || self.continuous).then_some(NavigationRead {
            sector: (self.sector - u64::from(blocks)) as u32,
            cell: self.cells[self.cell],
            clock_reset: self.continuous
                && self.cell != 0
                && self.cells[self.cell].category & 0x0200 != 0,
        })
    }
    fn next(
        &mut self,
        angles: &mut dvd_p4_playback::angle::Cache,
        read: impl FnMut(u32, &mut [u8; 2048]) -> io::Result<()>,
    ) -> io::Result<Option<(usize, UdfFile, u32, u32)>> {
        if self
            .span
            .is_none_or(|span| self.sector > u64::from(span.last_sector.0))
        {
            self.cell = self.cursor.cell_index();
            self.span = self.cursor.next(angles, read)?;
            let Some(span) = self.span else {
                return Ok(None);
            };
            self.sector = u64::from(span.first_sector.0);
        }
        let span = self.span.expect("resolved span");
        let remaining = u64::from(span.last_sector.0) + 1 - self.sector;
        let part = locate_vob(
            self.vobs
                .iter()
                .flatten()
                .map(|file| file.information_length / 2048),
            self.sector,
            remaining.min(u64::from(VOB_READ_SECTORS)),
        )
        .ok_or_else(|| io::Error::other("angle read outside VOB set"))?;
        self.sector += u64::from(part.blocks);
        Ok(Some((
            part.file,
            self.vobs[part.file].ok_or_else(|| io::Error::other("missing VOB"))?,
            part.block,
            part.blocks,
        )))
    }
}

/// Metadata storage is platform-owned and limited to two MiB per IFO.
fn read_proxy_ifo<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    name: &str,
    resolved: Option<UdfFile>,
) -> Result<(PsramBuffer, usize), SessionFailure> {
    let file = match resolved {
        Some(file) => file,
        None => udf
            .find(&["VIDEO_TS", name])
            .map_err(|e| udf_failure("IFO lookup", e))?,
    };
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

fn with_drive<B: PlaybackBackend, R>(
    transport: &mut B,
    metadata: &mut playback_metadata::Cache,
    operation: impl FnOnce(
        &mut LinkUdf<'_, B>,
        &mut playback_metadata::Cache,
    ) -> Result<R, SessionFailure>,
) -> Result<R, SessionFailure> {
    let cached = transport.take_css_state();
    let mut drive =
        DvdMmcDevice::probe(transport).map_err(|error| device_failure("drive probe", error))?;
    if !cached.is_some_and(|state| drive.restore_css_state(state)) {
        drive
            .configure_css(
                option_env!("DVD_P4_CSS_TITLE_KEYS").unwrap_or(""),
                option_env!("DVD_P4_CSS_DISC_KEY"),
                option_env!("DVD_P4_CSS_PLAYER_KEY"),
            )
            .map_err(|error| SessionFailure::Protection(format!("configuration: {error:?}")))?;
    }
    // Keep the readiness/capacity probe: it observes unit attention before
    // any retained addresses are used on a later route.
    let generation = drive.transport_mut().media_generation();
    metadata.prepare(
        generation,
        dvd_p4_media_io::BlockDevice::block_count(&drive),
    );
    let mut udf = match metadata.mount {
        Some(mount) => UdfReader::from_mount_metadata(drive, mount),
        None => UdfReader::mount(drive),
    }
    .map_err(|error| udf_failure("UDF mount", error))?;
    metadata.mount = Some(udf.mount_metadata());
    let result = operation(&mut udf, metadata);
    if udf.device_mut().transport_mut().media_generation() != generation {
        metadata.clear();
    }
    let (transport, state) = udf.into_inner().into_css_parts();
    let retained = transport.retain_css_state(state);
    match result {
        Err(error) => Err(error),
        Ok(value) => {
            retained?;
            Ok(value)
        }
    }
}

fn register_css_scope<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    domain: Domain,
    files: &[Option<UdfFile>; 9],
) -> Result<(), SessionFailure> {
    let scope = match domain {
        Domain::Manager => 0,
        Domain::Menu(n) | Domain::Title(n) => n,
    };
    let ranges: Vec<_> = files
        .iter()
        .flatten()
        .map(|file| {
            let start = u64::from(file.first_lba.0);
            (start, start + u64::from(file.extent_blocks()))
        })
        .collect();
    udf.device_mut()
        .set_css_scope(scope, &ranges)
        .map_err(|error| SessionFailure::Selection(format!("CSS VOB extents: {error:?}")))
}

/// A route resolved by the shared navigator from one media generation.
/// The caller owns VM state, input, still timing, and completion transitions.
struct ResolvedRoute {
    preferred_button: u8,
    generation: u64,
    root_menu_available: bool,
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
    let live_inputs = transport.backend.nav_input_queue();
    let nav_paused = transport.backend.nav_paused();
    let root_interrupt = transport.backend.menu_interrupt_signal();
    let root_menu_allowed = transport.backend.root_menu_allowed();
    let action_interrupt = Arc::new(AtomicBool::new(false));
    let link_action_interrupt = Arc::clone(&action_interrupt);
    let seek_at_start = true;
    let (start_tx, start_rx) = mpsc::sync_channel::<DecodeStart>(1);
    let (sector_tx, sector_rx) = mpsc::sync_channel::<SectorBatch>(SECTOR_CHANNEL_DEPTH);
    let decoder_waiting = Arc::new(AtomicBool::new(false));
    let link_decoder_waiting = Arc::clone(&decoder_waiting);
    let (return_tx, return_rx) = mpsc::channel::<PsramBuffer>();
    let (audio_return_tx, audio_return_rx) = mpsc::channel::<PsramBuffer>();
    let (command_tx, command_rx) = mpsc::sync_channel::<LinkCommand>(COMMAND_CHANNEL_DEPTH);

    #[cfg(target_os = "espidf")]
    crate::memory::sample("before_link_spawn");
    #[cfg(target_os = "espidf")]
    let link_thread_defaults = {
        // SAFETY: configure only this task's next pthread creation.
        #[allow(unsafe_code)]
        unsafe {
            let original = esp_idf_svc::sys::esp_pthread_get_default_config();
            let mut config = original;
            config.pin_to_core = 1;
            assert_eq!(esp_idf_svc::sys::esp_pthread_set_cfg(&config), 0);
            original
        }
    };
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
                &link_decoder_waiting,
                &link_action_interrupt,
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
            #[cfg(target_os = "espidf")]
            {
                crate::memory::sample("link_exit");
                log::info!(
                    "playback_proxy link_stack_free_min={}",
                    crate::memory::task_stack_free_min_bytes()
                );
            }
            (transport, result)
        });
    #[cfg(target_os = "espidf")]
    {
        // SAFETY: restore the creator's defaults before any further spawn.
        #[allow(unsafe_code)]
        unsafe {
            assert_eq!(
                esp_idf_svc::sys::esp_pthread_set_cfg(&link_thread_defaults),
                0
            );
        }
    }
    let link_handle = link_handle.unwrap_or_else(|error| {
            #[cfg(target_os = "espidf")]
            {
                let snapshot = crate::memory::snapshot();
                eprintln!(
                    "link_spawn_failed error={error} internal_free={} internal_largest={} psram_free={} psram_largest={}",
                    snapshot.internal_free,
                    snapshot.internal_largest,
                    snapshot.psram_free,
                    snapshot.psram_largest
                );
            }
        panic!("spawn link thread: {error}");
    });

    let decode_result = match start_rx.recv() {
        Ok(resume_tick) => decode_run_with_signal(
            &sector_rx,
            &command_tx,
            &return_tx,
            &audio_return_rx,
            seek_at_start,
            resume_tick,
            &decoder_waiting,
            live_inputs,
            nav_paused,
            action_interrupt,
            root_interrupt,
            root_menu_allowed,
        ),
        Err(_) => Err(SessionFailure::Selection(
            "route setup did not complete".into(),
        )),
    };
    drop(command_tx);
    drop(return_tx);
    drop(sector_rx);

    let (transport, link_result) = link_handle.join().expect("link thread panicked");
    #[cfg(target_os = "espidf")]
    {
        crate::memory::sample("after_link_join");
        log::info!(
            "playback_proxy decode_stack_free_min={}",
            crate::memory::task_stack_free_min_bytes()
        );
    }
    let result = match (link_result, decode_result) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(link), Ok(decode)) => Ok(VideoPlaybackReport {
            vob_files: link.vob_files,
            seek_anchor: link.seek_anchor,
            frames: link.frames,
            decoded_frames: decode.decoded_frames,
            dropped_frames: link.dropped_frames,
            private_packets: decode.private_packets,
            audio_frames: link.audio_frames,
            video_credit_wait_ms: link.video_credit_wait_ms,
            audio_queue_min: link.audio_queue_min_total,
            audio_queue_below_reserve: link.audio_queue_below_reserve_total,
            forced_action: decode.forced_action,
            menu_button_count: decode.menu_button_count,
            subtitles: decode.subtitles,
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
) -> Result<Option<u64>, SessionFailure> {
    let mut input =
        PsramBuffer::try_allocate(VOB_READ_BYTES).map_err(|e| format!("audio end input: {e}"))?;
    let mut parser =
        PsramBuffer::try_allocate(MAX_UNIT_BYTES).map_err(|e| format!("audio end parser: {e}"))?;
    let generation = udf.device_mut().transport_mut().media_generation();
    let mut failure = None;
    let found = dvd_p4_playback::audio_end::locate(
        cells,
        if audio.codec == AudioCodec::Mp2 {
            dvd_p4_playback::audio_end::AudioPacket::Mpeg(audio.substream_id())
        } else {
            dvd_p4_playback::audio_end::AudioPacket::Private(audio.substream_id())
        },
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
    found.map_err(|e| SessionFailure::Selection(e.to_string()))
}

/// Link task: probes the drive, reads the VOB set ahead of the decoder, and
/// transmits decoded video and LPCM under receiver credit.
#[allow(clippy::too_many_arguments)]
// Keep route setup out of the thread trampoline; its CSS/UDF temporaries
// must not overlap the trampoline's session return slots on the link stack.
#[inline(never)]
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
    decoder_waiting: &AtomicBool,
    action_interrupt: &AtomicBool,
) -> Result<LinkReport, SessionFailure> {
    set_task_priority(LINK_TASK_PRIORITY);
    let navigation_menu = resolved
        .as_ref()
        .map(|resolved| !matches!(resolved.route.position.domain, Domain::Title(_)));
    let continuous_title = resolved.as_ref().is_some_and(|resolved| {
        matches!(resolved.route.position.domain, Domain::Title(_))
            && resolved
                .route
                .cells
                .iter()
                .skip(1)
                .any(|cell| cell.category & 0x0200 != 0)
    });
    let mut free = Vec::with_capacity(SECTOR_BUFFER_COUNT);
    for _ in 0..SECTOR_BUFFER_COUNT {
        free.push(PsramBuffer::try_allocate(VOB_READ_BYTES).map_err(|error| {
            SessionFailure::Media(format!("sector buffer allocation failed: {error}"))
        })?);
    }

    with_drive(transport, metadata, |udf, metadata| {
        let selection = udf.device_mut().transport_mut().control().selection();
        let audio_number = udf.device_mut().transport_mut().control().audio_track();
        let (cells, vobs, mut selected_audio, subtitles, allow_local, map_hints, map_rate) =
            if let Some(resolved) = resolved {
                if udf.device_mut().transport_mut().media_generation() != resolved.generation {
                    return Err(SessionFailure::Selection(
                        "navigation route media generation changed".into(),
                    ));
                }
                let route = resolved.route;
                let vobs = cached_route_vobs(udf, metadata, route.position.domain, &route.cells)?;
                register_css_scope(udf, route.position.domain, &vobs)?;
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
                let root_menu_bit = if route.position.domain == Domain::Manager {
                    10
                } else {
                    11
                };
                udf.device_mut().transport_mut().set_root_menu_allowed(
                    resolved.root_menu_available && route.prohibited & (1 << root_menu_bit) == 0,
                );
                (
                    route.cells,
                    vobs,
                    route.audio,
                    SubtitleRoute {
                        navigation: Some(NavigationOverlay {
                            preferred_button: resolved.preferred_button,
                            // Title subtitle display remains a host preference.
                            subtitles_enabled: route.subtitles_enabled
                                || matches!(route.position.domain, Domain::Title(_)),
                            prohibited: route.prohibited,
                            root_menu_bit,
                        }),
                        stream: route.subpicture,
                        palette: route.palette,
                    },
                    false,
                    [None; 4],
                    None,
                )
            } else {
                let manager_bytes = metadata.load(udf, 0)?;
                let title = VideoManager::parse(manager_bytes.as_ref())
                    .and_then(|manager| manager.title(selection.title))
                    .map_err(|e| SessionFailure::Selection(format!("VMG selection: {e:?}")))?;
                drop(manager_bytes);
                if title.chapters > 1024 {
                    return Err(SessionFailure::Selection(
                        "title exceeds 1024 chapters".into(),
                    ));
                }
                let set_bytes = metadata.load(udf, title.title_set)?;
                let set = TitleSet::parse(set_bytes.as_ref())
                    .map_err(|e| SessionFailure::Selection(format!("VTS: {e:?}")))?;
                let route =
                    LinearTitle::select_audio(title, set, selection.chapter, None, audio_number)
                        .map_err(|e| SessionFailure::Selection(format!("chapter route: {e:?}")))?;
                let cells = (route.first_cell()..=route.last_cell())
                    .map(|n| route.cell(n).map_err(|e| format!("route cell: {e:?}")))
                    .collect::<Result<Vec<_>, _>>()?;
                let vobs =
                    cached_route_vobs(udf, metadata, Domain::Title(title.title_set), &cells)?;
                register_css_scope(udf, Domain::Title(title.title_set), &vobs)?;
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
        let generation = udf.device_mut().transport_mut().media_generation();
        seek_cache.angles.bind(
            generation,
            vobs.iter()
                .flatten()
                .map(|file| (u64::from(file.first_lba.0), file.information_length)),
        );
        let requested_tick = udf.device_mut().transport_mut().control().resume_tick();
        let (mut start, anchor) = playback_seek::prepare(
            udf,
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
            start.audio_end = locate_audio_end(udf, &vobs, &cells, audio)?;
            if start.audio_end.is_none() && navigation_menu.is_some() {
                selected_audio = None;
                udf.device_mut()
                    .transport_mut()
                    .control_mut()
                    .install_navigation_route(false)
                    .map_err(|_| {
                        SessionFailure::Selection("pending input during silent route setup".into())
                    })?;
            }
        }
        let resume_tick = start.tick;
        let transport: &mut B = udf.device_mut().transport_mut();
        start.audio_output_channels = selected_output_channels(transport, selected_audio);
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
        let mut reader = VobReader::new(&vobs, &cells, selected_audio, subtitles)
            .map_err(|error| SessionFailure::Selection(format!("angle route: {error}")))?;
        reader.continuous = continuous_title;
        if let Some(sector) = anchor {
            reader.start_at(sector)?;
        }
        let mut av = AvState::default();
        if selected_audio.is_some_and(|audio| audio.codec == AudioCodec::Ac3) {
            av.ac3 = Some(LinkAc3State::new(resume_tick));
        }
        if let Some(audio) = selected_audio.filter(|audio| audio.codec == AudioCodec::Dts) {
            av.dts = Some(LinkDtsState::new(
                audio.stream_number,
                audio.channels,
                resume_tick,
            ));
        }
        let mut sector_tx = Some(sector_tx);
        let mut pending: Option<SectorBatch> = None;
        #[cfg(feature = "playback-profile")]
        let mut pending_since: Option<Instant> = None;
        let mut deferred_commands = VecDeque::with_capacity(COMMAND_CHANNEL_DEPTH);

        // Fill the read-ahead pipe before waiting on the decoder, then transmit one
        // frame per wake-up and top the pipe back up. The link never polls: it
        // blocks on the command channel, which the decoder feeds as it produces
        // frames, so decode and the link overlap without spinning on the tick.
        top_up_reads(
            udf,
            &mut reader,
            &mut seek_cache.angles,
            &mut free,
            &mut sector_tx,
            &mut pending,
            #[cfg(feature = "playback-profile")]
            &mut pending_since,
            command_rx,
            &mut deferred_commands,
            &mut av,
            &mut report,
            audio_return_tx,
            decoder_waiting,
            None,
        )?;
        loop {
            udf.device_mut().transport_mut().check_selection()?;
            if udf.device_mut().transport_mut().menu_interrupt_requested()
                || action_interrupt.load(Ordering::Acquire)
            {
                sector_tx = None;
                pending = None;
            }
            while let Ok(buffer) = return_rx.try_recv() {
                free.push(buffer);
            }
            // Keep a bounded input batch ahead even when output work remains.
            top_up_reads(
                udf,
                &mut reader,
                &mut seek_cache.angles,
                &mut free,
                &mut sector_tx,
                &mut pending,
                #[cfg(feature = "playback-profile")]
                &mut pending_since,
                command_rx,
                &mut deferred_commands,
                &mut av,
                &mut report,
                audio_return_tx,
                decoder_waiting,
                Some(1),
            )?;
            match next_link_command(command_rx, None, &mut deferred_commands, || {
                let transport: &B = udf.device_mut().transport_mut();
                (transport.audio_reserve(), transport.video_capacity())
            }) {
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
                        let format = matches!(
                            command,
                            LinkCommand::NewFormat(_, _) | LinkCommand::ContinueFormat(_, _)
                        );
                        handle_command(transport, command, &mut av, &mut report, audio_return_tx)?;
                        if format && let Some(menu) = navigation_menu {
                            let epoch = transport
                                .control()
                                .result(true)
                                .map_err(|error| {
                                    SessionFailure::Selection(format!(
                                        "menu state epoch: {error:?}"
                                    ))
                                })?
                                .epoch;
                            transport.menu_state(dvd_p4_companion_protocol::MenuState {
                                epoch,
                                menu,
                                waiting: false,
                                unsupported: false,
                                count: 0,
                                selected: 0,
                            })?;
                        }
                    }
                }
                None => break,
            }
        }
        Ok(report)
    })
}

/// Waits for video credit and writer completion while draining decoded audio
/// ahead of the pending frame.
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
    let mut credit_waited = Duration::ZERO;
    let mut next_diagnostic = Instant::now() + Duration::from_secs(5);
    loop {
        let credit_ready = transport.video_capacity() != 0;
        let writer_ready = transport.poll_video_writer()?;
        if credit_ready && writer_ready {
            break;
        }
        if Instant::now() >= next_diagnostic {
            log::warn!(
                "playback_proxy video_wait credit_ready={credit_ready} writer_ready={writer_ready} audio_credit={} deferred={}",
                transport.audio_capacity(),
                deferred.len()
            );
            next_diagnostic = Instant::now() + Duration::from_secs(5);
        }
        let iteration_started = Instant::now();
        while deferred.len() < COMMAND_CHANNEL_DEPTH {
            let Ok(command) = command_rx.try_recv() else {
                break;
            };
            deferred.push_back(command);
        }
        let barrier = deferred
            .iter()
            .position(link_order_barrier)
            .unwrap_or(deferred.len());
        if let Some(index) = deferred.iter().take(barrier).position(audio_link_command) {
            let audio = deferred
                .remove(index)
                .expect("selected deferred audio exists");
            handle_command(transport, audio, av, report, audio_return_tx)?;
        } else if credit_ready {
            // The writer can finish without another host control frame.
            thread::sleep(Duration::from_millis(1));
        } else {
            transport.receive_async()?;
        }
        if !credit_ready {
            credit_waited += iteration_started.elapsed();
        }
    }
    report.video_credit_wait_ms = report
        .video_credit_wait_ms
        .saturating_add(u64::try_from(credit_waited.as_millis()).unwrap_or(u64::MAX));
    handle_command(
        transport,
        LinkCommand::Frame(frame),
        av,
        report,
        audio_return_tx,
    )
}

// Keep two 32 ms AC-3 frames of estimated host PCM before preferring video.
// This is a scheduling threshold, not a queue-size or prebuffer requirement.
const AUDIO_DISPATCH_RESERVE: Duration = Duration::from_millis(64);

/// Selects video when the host has PCM reserve and a video credit. Otherwise,
/// audio has priority. Format and decoder resets remain ordering barriers.
/// Sample output state after receiving commands: waiting can age clock reports.
fn next_link_command(
    command_rx: &Receiver<LinkCommand>,
    seed: Option<LinkCommand>,
    deferred: &mut VecDeque<LinkCommand>,
    output_state: impl FnOnce() -> (Option<Duration>, u32),
) -> Option<LinkCommand> {
    if let Some(command) = seed {
        debug_assert!(deferred.is_empty());
        deferred.push_back(command);
    }
    if deferred.is_empty() {
        loop {
            match command_rx.recv_timeout(Duration::from_secs(5)) {
                Ok(command) => {
                    deferred.push_back(command);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    log::warn!("playback_proxy link_waiting_for_decode");
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            }
        }
    }
    while deferred.len() < COMMAND_CHANNEL_DEPTH {
        let Ok(command) = command_rx.try_recv() else {
            break;
        };
        deferred.push_back(command);
    }

    let barrier = deferred
        .iter()
        .position(link_order_barrier)
        .unwrap_or(deferred.len());
    let (reserve, video_credit) = output_state();
    let prefer_video =
        video_credit != 0 && reserve.is_some_and(|remaining| remaining >= AUDIO_DISPATCH_RESERVE);
    let selected = if barrier == 0 {
        0
    } else {
        deferred
            .iter()
            .take(barrier)
            .position(|command| prefer_video && matches!(command, LinkCommand::Frame(_)))
            .or_else(|| deferred.iter().take(barrier).position(audio_link_command))
            .unwrap_or(0)
    };
    deferred.remove(selected)
}

/// One urgent packet per input service point. Decoder starvation wins; output
/// credit must cover the whole packet while the input response owns the reader.
#[allow(clippy::too_many_arguments)]
fn service_urgent_audio<B: PlaybackBackend>(
    transport: &mut B,
    commands: &Receiver<LinkCommand>,
    deferred: &mut VecDeque<LinkCommand>,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return: &Sender<PsramBuffer>,
    decoder_waiting: &AtomicBool,
    receiving: bool,
) -> Result<(), SessionFailure> {
    if decoder_waiting.load(Ordering::Acquire)
        || transport
            .audio_reserve()
            .is_some_and(|reserve| reserve >= AUDIO_DISPATCH_RESERVE)
    {
        return Ok(());
    }
    while deferred.len() < COMMAND_CHANNEL_DEPTH {
        let Ok(command) = commands.try_recv() else {
            break;
        };
        deferred.push_back(command);
    }
    let barrier = deferred
        .iter()
        .position(link_order_barrier)
        .unwrap_or(deferred.len());
    // Keep audio order: if the first audio cannot run, do not skip to a later one.
    if let Some(index) = deferred.iter().take(barrier).position(audio_link_command)
        && (!receiving
            || audio_receive_safe(&deferred[index], transport.audio_capacity(), av.epoch))
    {
        let command = deferred.remove(index).expect("selected audio exists");
        handle_command(transport, command, av, report, audio_return)?;
    }
    Ok(())
}

fn audio_receive_safe(command: &LinkCommand, credit: u32, epoch: u32) -> bool {
    if epoch == 0 {
        return false;
    }
    let frames = match command {
        LinkCommand::Audio(audio) => audio.len / audio.frame_bytes,
        // ETSI TS 102 366 V1.3.1, 4.4.1.4 (frmsizecod): at least 64 words.
        // Include one partly assembled frame. Excess credit is only a bound,
        // never allocated storage or a prefill requirement.
        LinkCommand::Ac3Packet { payload, .. } => (payload.len() / 128 + 1) * 1536,
        // DTS output sizing and audio-end flushes can need additional receives.
        _ => return false,
    };
    usize::try_from(credit).is_ok_and(|credit| credit >= frames)
}

fn link_order_barrier(command: &LinkCommand) -> bool {
    matches!(
        command,
        LinkCommand::NewFormat(_, _)
            | LinkCommand::ContinueFormat(_, _)
            | LinkCommand::Ac3Reset
            | LinkCommand::Ac3ClockSegment
            | LinkCommand::DtsReset
    )
}

fn audio_link_command(command: &LinkCommand) -> bool {
    matches!(
        command,
        LinkCommand::Audio(_)
            | LinkCommand::AudioEnd
            | LinkCommand::Ac3Packet { .. }
            | LinkCommand::DtsPacket { .. }
    )
}

/// Reads VOB batches into the sector channel until it is full, no free buffer
/// remains, or the set is exhausted. Dropping `sector_tx` on exhaustion tells
/// the decoder no more sectors are coming.
#[allow(clippy::too_many_arguments)]
fn top_up_reads<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    reader: &mut VobReader<'_>,
    angles: &mut dvd_p4_playback::angle::Cache,
    free: &mut Vec<PsramBuffer>,
    sector_tx: &mut Option<SyncSender<SectorBatch>>,
    pending: &mut Option<SectorBatch>,
    #[cfg(feature = "playback-profile")] pending_since: &mut Option<Instant>,
    command_rx: &Receiver<LinkCommand>,
    deferred_commands: &mut VecDeque<LinkCommand>,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
    decoder_waiting: &AtomicBool,
    max_handoffs: Option<usize>,
) -> Result<(), SessionFailure> {
    let mut handoffs = 0;
    loop {
        udf.device_mut().transport_mut().check_selection()?;
        if let Some(batch) = pending.take() {
            match sector_tx.as_ref() {
                Some(sender) => match sender.try_send(batch) {
                    Ok(()) => {
                        #[cfg(feature = "playback-profile")]
                        if let Some(started) = pending_since.take() {
                            record_profile_elapsed(&BATCH_HANDOFF_MICROS, started);
                            BATCH_HANDOFF_CALLS.fetch_add(1, Ordering::Relaxed);
                        }
                        handoffs += 1;
                        if max_handoffs.is_some_and(|limit| handoffs >= limit) {
                            return Ok(());
                        }
                    }
                    Err(TrySendError::Full(batch)) => {
                        #[cfg(feature = "playback-profile")]
                        BATCH_HANDOFF_FULL.fetch_add(1, Ordering::Relaxed);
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
        if free.is_empty() {
            return Ok(());
        }
        service_urgent_audio(
            *udf.device_mut().transport_mut(),
            command_rx,
            deferred_commands,
            av,
            report,
            audio_return_tx,
            decoder_waiting,
            false,
        )?;
        let buffer = free.pop().expect("free input buffer checked");
        let mut failure = None;
        let vobs = reader.vobs;
        let next = reader
            .next(angles, |sector, bytes| {
                udf.device_mut()
                    .transport_mut()
                    .check_selection()
                    .map_err(|error| {
                        failure = Some(SessionFailure::from(error));
                        io::Error::other("angle route interrupted")
                    })?;
                let part = locate_vob(
                    vobs.iter()
                        .flatten()
                        .map(|file| file.information_length / 2048),
                    u64::from(sector),
                    1,
                )
                .ok_or_else(|| io::Error::other("angle NAV outside VOB set"))?;
                let file = vobs[part.file].ok_or_else(|| io::Error::other("angle VOB absent"))?;
                let result = (|| {
                    if u64::from(part.block) >= u64::from(file.extent_blocks()) {
                        return Err(SessionFailure::Media("angle NAV outside file".into()));
                    }
                    let lba =
                        file.first_lba.0.checked_add(part.block).ok_or_else(|| {
                            SessionFailure::Media("angle NAV LBA overflow".into())
                        })?;
                    let request = MmcRequest::new(
                        commands::read_12(lba, 1),
                        DataDirection::FromDrive,
                        2_048,
                        30_000,
                    );
                    let completion = read_playback_mmc(
                        *udf.device_mut().transport_mut(),
                        request,
                        bytes,
                        "angle NAV read",
                        command_rx,
                        deferred_commands,
                        av,
                        report,
                        audio_return_tx,
                        decoder_waiting,
                    )?;
                    udf.device_mut()
                        .complete_read(u64::from(lba), bytes, completion)
                        .map_err(|error| device_failure("angle NAV read", error))
                })();
                result.map_err(|error| {
                    failure = Some(error);
                    io::Error::other("angle NAV read failed")
                })
            })
            .map_err(|error| {
                failure
                    .unwrap_or_else(|| SessionFailure::Selection(format!("angle route: {error}")))
            })?;
        match next {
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
                    reader.navigation_read(blocks),
                    vob_index,
                    vob,
                    block,
                    blocks,
                    buffer,
                    command_rx,
                    deferred_commands,
                    av,
                    report,
                    audio_return_tx,
                    decoder_waiting,
                )?);
                #[cfg(feature = "playback-profile")]
                {
                    *pending_since = Some(Instant::now());
                }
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

// The same receive-safe audio policy applies to NAV probes and bulk VOB reads.
#[allow(clippy::too_many_arguments)]
fn read_playback_mmc<B: PlaybackBackend>(
    transport: &mut B,
    request: MmcRequest,
    read: &mut [u8],
    context: &str,
    command_rx: &Receiver<LinkCommand>,
    deferred_commands: &mut VecDeque<LinkCommand>,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
    decoder_waiting: &AtomicBool,
) -> Result<MmcCompletion, SessionFailure> {
    #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
    let begin_started = Instant::now();
    let id = transport
        .begin_mmc(request, read)
        .map_err(|error| device_failure(context, MmcDeviceError::Transport(error)))?;
    #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
    record_profile_elapsed(&MMC_BEGIN_MICROS, begin_started);

    #[cfg(feature = "playback-profile")]
    if decoder_waiting.load(Ordering::Acquire) {
        MMC_INPUT_WAIT_READS.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
    let finish_started = Instant::now();
    let mut progress = MmcReadProgress::default();
    let completion = loop {
        // No nested receive is permitted while an MMC response is outstanding.
        // Only audio with enough existing credit for its entire output may run.
        service_urgent_audio(
            transport,
            command_rx,
            deferred_commands,
            av,
            report,
            audio_return_tx,
            decoder_waiting,
            true,
        )?;
        if let Some(completion) = transport
            .advance_mmc(id, request, read, &mut progress)
            .map_err(|error| device_failure(context, MmcDeviceError::Transport(error)))?
        {
            break completion;
        }
    };
    service_urgent_audio(
        transport,
        command_rx,
        deferred_commands,
        av,
        report,
        audio_return_tx,
        decoder_waiting,
        false,
    )?;
    #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
    record_profile_elapsed(&MMC_FINISH_MICROS, finish_started);
    Ok(completion)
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
    deferred_commands: &mut VecDeque<LinkCommand>,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
    decoder_waiting: &AtomicBool,
) -> Result<SectorBatch, SessionFailure> {
    #[cfg(feature = "playback-profile")]
    let read_started = Instant::now();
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
    let completion = read_playback_mmc(
        *udf.device_mut().transport_mut(),
        request,
        read,
        &format!("VTS_01_{}.VOB read at block {block}", vob_index + 1),
        command_rx,
        deferred_commands,
        av,
        report,
        audio_return_tx,
        decoder_waiting,
    )?;
    #[cfg(feature = "playback-profile")]
    {
        let elapsed = u32::try_from(read_started.elapsed().as_micros()).unwrap_or(u32::MAX);
        MMC_READ_MAX_MICROS.fetch_max(elapsed, Ordering::Relaxed);
        if elapsed >= 50_000 {
            MMC_READ_OVER_50MS.fetch_add(1, Ordering::Relaxed);
        }
    }
    // A successful sector transfer can still fail during CSS key acquisition.
    // These errors must end playback; treating them as a media gap hides missing
    // ISO keys and authentication transport failures.
    let css_operation = (completion.is_good() && completion.residual == 0)
        || MmcCommandFailure::from(completion).asc == Some(0x6f);
    #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
    let css_started = Instant::now();
    #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
    CSS_SCRAMBLED_SECTORS.fetch_add(
        u32::try_from(
            read.as_chunks::<2_048>()
                .0
                .iter()
                .filter(|sector| dvd_p4_css::is_scrambled(sector))
                .count(),
        )
        .unwrap_or(u32::MAX),
        Ordering::Relaxed,
    );
    let completed = udf
        .device_mut()
        .complete_read(u64::from(lba), read, completion);
    #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
    record_profile_elapsed(&CSS_COMPLETE_MICROS, css_started);
    if let Err(error) = completed {
        if css_operation
            || matches!(
                &error,
                MmcDeviceError::CssAuthentication
                    | MmcDeviceError::CssRegion
                    | MmcDeviceError::CssResponse
                    | MmcDeviceError::CssProtection
                    | MmcDeviceError::CssDiscKey
                    | MmcDeviceError::CssKey(_)
            )
        {
            return Err(device_failure("CSS VOB read", error));
        }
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
    #[cfg(feature = "playback-profile")]
    {
        record_profile_elapsed(&MMC_READ_TOTAL_MICROS, read_started);
        MMC_READ_CALLS.fetch_add(1, Ordering::Relaxed);
        MMC_READ_BYTES.fetch_add(u32::try_from(len).unwrap_or(u32::MAX), Ordering::Relaxed);
    }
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
    av.audio_ended = true;
    Ok(())
}

fn selected_output_channels<B: OutputBackend>(transport: &B, audio: Option<AudioStream>) -> u8 {
    let Some(source) = audio.filter(|source| source.channels == 6) else {
        return 2;
    };
    let rate = source
        .lpcm
        .map_or(AUDIO_SAMPLE_RATE, |lpcm| lpcm.sample_rate_hz);
    let bits = if source.lpcm.is_some_and(|lpcm| lpcm.bits_per_sample != 16) {
        24
    } else {
        16
    };
    if transport.supports_surround(rate, bits) {
        6
    } else {
        2
    }
}

fn handle_command<B: PlaybackBackend>(
    transport: &mut B,
    command: LinkCommand,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
) -> Result<(), SessionFailure> {
    let continuing = matches!(command, LinkCommand::ContinueFormat(_, _));
    match command {
        LinkCommand::InputConsumed => {}
        LinkCommand::AudioEnd => {
            if let Some(ac3) = av.ac3.as_mut() {
                ac3.finish()?;
            }
            if let Some(dts) = av.dts.as_mut() {
                dts.finish()?;
            }
            if av.epoch == 0 && (av.ac3.is_some() || av.dts.is_some()) {
                return Ok(());
            }
            finish_link_audio(transport, av)?;
            if let Some(ac3) = av.ac3.as_mut() {
                ac3.end_seen = false;
            }
            if let Some(dts) = av.dts.as_mut() {
                dts.clear_end();
            }
        }
        LinkCommand::CancelRoute => {
            if let Some(ac3) = av.ac3.as_mut() {
                ac3.reset();
            }
            if let Some(dts) = av.dts.as_mut() {
                dts.reset();
            }
            if av.epoch != 0 {
                finish_link_audio(transport, av)?;
            }
        }
        LinkCommand::NewFormat(format, selected_audio)
        | LinkCommand::ContinueFormat(format, selected_audio) => {
            let sample_base = if continuing {
                if !av.audio_ended {
                    finish_link_audio(transport, av)?;
                }
                transport.drain_output()?;
                log::info!(
                    "playback_proxy format_output_drained epoch={} audio_frames={}",
                    av.epoch,
                    av.end_sample
                );
                av.sample_base
                    .checked_add(av.end_sample)
                    .ok_or(BackendError::InvalidState(
                        "audio epoch sample base overflow",
                    ))?
            } else {
                0
            };
            let epoch = transport.next_av_epoch()?;
            // Validate after the old pictures drain, before changing either sink.
            let output = video_config(epoch, format)?;
            let lpcm = selected_audio.and_then(|selected| selected.lpcm);
            let sample_rate = lpcm.map_or(AUDIO_SAMPLE_RATE, |source| source.sample_rate_hz);
            let bits = if lpcm.is_some_and(|source| source.bits_per_sample != 16) {
                24
            } else {
                16
            };
            let channels = selected_output_channels(transport, selected_audio);
            let audio_config = AudioConfig {
                epoch,
                sample_rate,
                channels,
                format: if bits == 24 {
                    SampleFormat::Signed24LittleEndian
                } else {
                    SampleFormat::Signed16LittleEndian
                },
            };
            if transport.control().has_audio() {
                transport.configure_audio(audio_config)?;
                transport.control_mut().configure_output_clock(audio_config);
            } else {
                transport.configure_silent(epoch)?;
                transport.control_mut().configure_silent_clock();
            }
            transport.configure_video(output)?;
            av.epoch = epoch;
            av.end_sample = 0;
            av.sample_base = sample_base;
            av.audio_ended = false;
            transport
                .control_mut()
                .commit_epoch(epoch)
                .map_err(|_| BackendError::InvalidState("invalid playback epoch"))?;
            let token = transport.control_mut().take_acknowledgement();
            transport.report_selection(token, true)?;
            log::info!(
                "playback_proxy video_config epoch={epoch} width={} height={} fps={}/{} audio={}",
                format.layout.visible_width,
                format.layout.visible_height,
                format.frame_rate.numerator,
                format.frame_rate.denominator,
                if transport.control().has_audio() {
                    "configured"
                } else {
                    "none"
                }
            );
            if let Some(mut ac3) = av.ac3.take() {
                let result = ac3.flush_pending(transport, av, report);
                av.ac3 = Some(ac3);
                result?;
            }
            if let Some(mut dts) = av.dts.take() {
                let result = dts.flush_pending(transport, av, report);
                av.dts = Some(dts);
                result?;
            }
        }
        LinkCommand::Ac3Packet {
            payload,
            pts_90khz,
            channels,
        } => {
            let mut ac3 = av
                .ac3
                .take()
                .ok_or_else(|| SessionFailure::Media("AC-3 packet without AC-3 route".into()))?;
            let result = ac3.push(transport, &payload, pts_90khz, channels, av, report);
            av.ac3 = Some(ac3);
            result?;
        }
        LinkCommand::Ac3ClockSegment => {
            if let Some(decoder) = av.ac3.as_mut().and_then(|audio| audio.decoder.as_mut()) {
                decoder.begin_clock_segment();
            }
        }
        LinkCommand::Ac3Reset => {
            if let Some(ac3) = av.ac3.as_mut() {
                ac3.reset();
            }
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
            let frames = send_lpcm_audio(transport, &audio, av.sample_base)?;
            #[cfg(feature = "playback-profile")]
            record_profile_elapsed(&AUDIO_TRANSMIT_MICROS, started);
            av.end_sample = audio
                .first_sample
                .checked_sub(av.sample_base)
                .and_then(|first| first.checked_add(frames))
                .ok_or(BackendError::InvalidState("final audio sample overflow"))?;
            report.audio_frames = report.audio_frames.saturating_add(frames);
            let _ = audio_return_tx.send(audio.buffer);
        }
        LinkCommand::MenuOverlay {
            size,
            pixels,
            forced,
            count,
            selected,
        } => {
            transport.menu_state(dvd_p4_companion_protocol::MenuState {
                epoch: av.epoch,
                menu: count != 0,
                waiting: false,
                unsupported: false,
                count,
                selected,
            })?;
            let pixels = pixels.as_deref();
            transport.menu_overlay(size, pixels, forced)?;
        }
        LinkCommand::MenuState { count, selected } => {
            transport.menu_state(dvd_p4_companion_protocol::MenuState {
                epoch: av.epoch,
                menu: count != 0,
                waiting: false,
                unsupported: false,
                count,
                selected,
            })?;
        }
        LinkCommand::Frame(frame) => {
            // Give disc reads and PCM delivery time on the shared link task.
            // Decoding still advances, so the next picture stays current.
            let processed = report.frames.saturating_add(report.dropped_frames);
            if processed != 0 && processed.is_multiple_of(300) {
                #[cfg(target_os = "espidf")]
                crate::memory::sample("link_300");
                #[cfg(target_os = "espidf")]
                let stack_free = crate::memory::task_stack_free_min_bytes();
                #[cfg(not(target_os = "espidf"))]
                let stack_free = 0;
                log::info!(
                    "playback_proxy link frames={} skipped={} audio_frames={} dts_core_frames={} dts_decode_us={} dts_header_us={} dts_parse_us={} dts_dequant_us={} dts_recon_us={} dts_synth_us={} dts_mix_us={} queue_now={} queue_min={} below_reserve={} writer_wait_us={} credit_wait_ms={} stack_free_min={} uart_dropped={} uart_peak={}",
                    report.frames,
                    report.dropped_frames,
                    report.audio_frames,
                    report.dts_core_frames,
                    report.dts_decode_us,
                    report.dts_header_us,
                    report.dts_parse_us,
                    report.dts_dequantize_us,
                    report.dts_reconstruction_us,
                    report.dts_synthesis_us,
                    report.dts_mix_us,
                    transport.audio_buffered_frames().unwrap_or(0),
                    report.audio_queue_min_total.unwrap_or(0),
                    report.audio_queue_below_reserve_total,
                    crate::playback_proxy::take_video_sender_wait_us(),
                    report.video_credit_wait_ms,
                    stack_free,
                    crate::async_log::dropped(),
                    crate::async_log::peak_pending()
                );
            }
            // AC-3 decode and USB writes can keep CPU 1 busy for longer than
            // its idle-task watchdog interval. Give IDLE1 one tick per second.
            if processed.is_multiple_of(30) {
                thread::sleep(Duration::from_millis(1));
            }
            if let Some(queued) = transport.audio_buffered_frames() {
                report.audio_queue_min_total = Some(
                    report
                        .audio_queue_min_total
                        .map_or(queued, |old| old.min(queued)),
                );
                report.audio_queue_below_reserve_total += u64::from(queued < 24_000);
            }
            let metadata = VideoFrame {
                epoch: av.epoch,
                pts_90khz: frame.pts_90khz,
                duration_90khz: frame.duration_90khz,
                data_len: frame.data_len,
                picture_flags: frame.picture_flags,
            };
            #[cfg(feature = "playback-profile")]
            let started = std::time::Instant::now();
            transport.queue_video(metadata, frame)?;
            #[cfg(feature = "playback-profile")]
            record_profile_elapsed(&VIDEO_TRANSMIT_MICROS, started);
            report.frames = report.frames.saturating_add(1);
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
    send_command(command_tx, LinkCommand::Ac3Reset)?;
    send_command(command_tx, LinkCommand::DtsReset)?;
    Ok(())
}

/// Offset of the first sequence header start code in `payload`.
fn sequence_header_offset(payload: &[u8]) -> Option<usize> {
    payload
        .windows(4)
        .position(|window| window == [0x00, 0x00, 0x01, 0xb3])
}

type PipelineVideoDecoder = Mpeg2Decoder<
    FramePool<PsramFrameFactory>,
    PlaybackProfiler,
    PieQ15InverseDct,
    PieInverseQuantization,
    PieMotionCompensation,
>;

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn finish_video_segment(
    decoder: &mut PipelineVideoDecoder,
    command_tx: &SyncSender<LinkCommand>,
    timeline: &mut VideoTimeline,
    timestamps: &mut VideoPtsAssociator<PTS_ASSOCIATION_CAPACITY>,
    current_format: &mut Option<VideoFormat>,
    lpcm: &mut LpcmDecodeState<'_>,
    captions: &mut CaptionPipeline,
    subtitles: &mut SubtitleState,
    resume_tick: Option<u64>,
) -> Result<u64, SessionFailure> {
    let mut frames = 0;
    let mut waits = 0;
    loop {
        let status = decoder
            .finish_step()
            .map_err(|error| format!("video finish failed: {error:?}"))?;
        match status {
            FinishProgress::Event(event) => {
                let is_frame = matches!(&event, VideoEvent::Frame(_));
                emit_frame(
                    event,
                    command_tx,
                    timeline,
                    timestamps,
                    current_format,
                    lpcm,
                    captions,
                    subtitles,
                    resume_tick,
                )?;
                frames += u64::from(is_frame);
                waits = 0;
            }
            FinishProgress::NeedFrame(layout) => wait_for_frame(&mut waits, layout)?,
            FinishProgress::Finished => break,
        }
    }
    Ok(frames)
}

// Keep NAV parsing storage out of the decode task's large stack frame.
#[inline(never)]
fn nav_clock(
    bytes: &[u8],
    context: Option<NavigationRead>,
    index: usize,
) -> Result<Option<(u64, u64)>, SessionFailure> {
    let nav = match dvd_p4_dvd_menu::nav::Nav::sector(bytes) {
        Ok(Some(nav)) => nav,
        _ => return Ok(None),
    };
    if let Some(context) = context
        && (nav.sector != context.sector + index as u32
            || nav.end_sector > context.cell.last_sector.0
            || nav.vob != context.cell.vob_id
            || nav.cell != context.cell.cell_id)
    {
        return Err(SessionFailure::Selection(
            "NAV/IFO cell address mismatch".into(),
        ));
    }
    Ok(Some((u64::from(nav.start), u64::from(nav.end))))
}

#[cfg(test)]
fn decode_run(
    sector_rx: &Receiver<SectorBatch>,
    command_tx: &SyncSender<LinkCommand>,
    return_tx: &Sender<PsramBuffer>,
    audio_return_rx: &Receiver<PsramBuffer>,
    seek_at_start: bool,
    start: DecodeStart,
) -> Result<DecodeReport, SessionFailure> {
    decode_run_with_signal(
        sector_rx,
        command_tx,
        return_tx,
        audio_return_rx,
        seek_at_start,
        start,
        &AtomicBool::new(false),
        None,
        None,
        Arc::new(AtomicBool::new(false)),
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_run_with_signal(
    sector_rx: &Receiver<SectorBatch>,
    command_tx: &SyncSender<LinkCommand>,
    return_tx: &Sender<PsramBuffer>,
    audio_return_rx: &Receiver<PsramBuffer>,
    seek_at_start: bool,
    start: DecodeStart,
    decoder_waiting: &AtomicBool,
    live_inputs: Option<Arc<Mutex<VecDeque<dvd_p4_companion_protocol::NavInput>>>>,
    nav_paused: Option<Arc<AtomicBool>>,
    action_interrupt: Arc<AtomicBool>,
    root_interrupt: Option<Arc<AtomicBool>>,
    root_menu_allowed: Option<Arc<AtomicBool>>,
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
    let mut ps_storage = PsramBuffer::try_allocate(MAX_UNIT_BYTES).map_err(|error| {
        SessionFailure::Media(format!("program stream parser storage: {error}"))
    })?;
    let mut parser = ProgramStreamParser::new(ps_storage.as_mut());
    let mut timestamps = VideoPtsAssociator::<PTS_ASSOCIATION_CAPACITY>::new();
    let mut timeline = VideoTimeline::new();
    let mut initial_nav_pts = None;
    let mut nav_clock_end = None;
    let mut video_started = false;
    let mut current_format = None;
    let mut report = DecodeReport::default();
    let mut selected_video_stream = None;
    let mut lpcm = LpcmDecodeState::new(audio_return_rx, resume_tick, start.audio_output_channels);
    let mut captions =
        CaptionPipeline::with_decoder(crate::psram::PsramCaptionDecoder::try_allocate);
    let mut subtitles = start.subtitles;
    subtitles.live_inputs = live_inputs;
    subtitles.nav_paused = nav_paused;
    subtitles.action_interrupt = Some(action_interrupt);
    subtitles.root_interrupt = root_interrupt;
    subtitles.root_menu_allowed = root_menu_allowed;
    let mut worker_attempted = false;
    let mut decoded_frames = 0_u64;
    #[cfg(feature = "playback-timing")]
    let mut timing_window = Instant::now();
    let mut faults = VecDeque::<Instant>::new();
    // Video bytes before the next sequence header are dropped after a seek
    // or a resync: the decoder must start on a sequence, not mid-GOP.
    let mut seek_sequence_header = seek_at_start;
    let mut skipped_video_bytes = 0_u64;

    loop {
        if subtitles.interrupted() {
            break;
        }
        #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
        let input_started = Instant::now();
        decoder_waiting.store(true, Ordering::Release);
        let batch = loop {
            match sector_rx.recv_timeout(Duration::from_secs(5)) {
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    log::warn!("playback_proxy decode_waiting_for_sectors");
                }
                result => break result,
            }
        };
        decoder_waiting.store(false, Ordering::Release);
        #[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
        record_profile_elapsed(&INPUT_WAIT_MICROS, input_started);
        let Ok(batch) = batch else {
            break;
        };
        if !worker_attempted {
            worker_attempted = true;
            // Multichannel AC-3 needs CPU1 time for audio and drive delivery.
            // Stereo gives CPU1 seven rows in fifteen; other codecs keep
            // the picture-dependent split.
            let row_pattern: Option<&'static [bool]> = batch
                .audio
                .filter(|audio| audio.codec == AudioCodec::Ac3)
                .map(|audio| {
                    if audio.channels > 2 {
                        &[true, false, false][..]
                    } else {
                        &[
                            true, false, true, false, true, false, true, false, true, false, true,
                            false, true, false, false,
                        ][..]
                    }
                });
            match crate::parallel_slices::ReusableSliceWorker::try_new(row_pattern) {
                Ok(worker) => {
                    decoder.set_parallel_slice_worker(Box::new(worker));
                    log::info!(
                        "playback_proxy parallel_slice_worker=ready row_pattern={row_pattern:?}"
                    );
                }
                Err(error) => {
                    log::warn!("playback_proxy parallel_slice_worker=unavailable {error}")
                }
            }
        }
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
                // Read NAV in stream order, including title routes without overlays.
                // After startup, keep the normal bulk demux path for those routes.
                let chunk_size = if batch.navigation.is_some() || !video_started {
                    2048
                } else {
                    significant.max(1)
                };
                for (index, bytes) in bytes.chunks(chunk_size).enumerate() {
                    let clock_reset = video_started
                        && batch.navigation.is_some_and(|context| {
                            index == 0
                                && context.sector == context.cell.first_sector.0
                                && context.clock_reset
                        });
                    let clock = nav_clock(bytes, batch.navigation, index)?;
                    if clock_reset {
                        let (start, _) = clock.ok_or_else(|| {
                            SessionFailure::Selection("clock-reset cell has no initial NAV".into())
                        })?;
                        let previous_end = nav_clock_end.ok_or_else(|| {
                            SessionFailure::Selection(
                                "clock-reset cell has no previous NAV end".into(),
                            )
                        })?;
                        parser
                            .finish()
                            .map_err(|error| format!("segment PS end: {error:?}"))?;
                        decoded_frames += finish_video_segment(
                            &mut decoder,
                            command_tx,
                            &mut timeline,
                            &mut timestamps,
                            &mut current_format,
                            &mut lpcm,
                            &mut captions,
                            &mut subtitles,
                            resume_tick,
                        )?;
                        let output_start = shift_pts(previous_end, subtitles.output_pts_offset);
                        let offset = output_start.wrapping_sub(start) & PTS_MASK;
                        subtitles.continuation_format = current_format;
                        subtitles.output_pts_offset = offset;
                        subtitles.clock_segments.push(ClockSegment {
                            output_start,
                            offset,
                            sector: batch.navigation.expect("clock-reset context").sector,
                        });
                        log::info!(
                            "playback_proxy clock_segment sector={} native_start={} output_start={} offset={} decoded_frames={}",
                            batch.navigation.expect("clock-reset context").sector,
                            start,
                            output_start,
                            offset,
                            decoded_frames
                        );
                        send_command(command_tx, LinkCommand::Ac3ClockSegment)?;
                        decoder.reset();
                        parser.reset();
                        timestamps = VideoPtsAssociator::new();
                        timeline = VideoTimeline::new();
                        captions.restart_input();
                        subtitles.reset()?;
                        seek_sequence_header = true;
                        video_started = false;
                    }
                    if let Some((start, end)) = clock {
                        nav_clock_end = Some(end);
                        if !video_started {
                            initial_nav_pts = Some(start);
                        }
                    }
                    if let Some(context) = batch
                        .navigation
                        .filter(|_| batch.subtitles.navigation.is_some())
                    {
                        subtitles.navigation_sector(
                            bytes,
                            context.sector + index as u32,
                            context.cell,
                        )?;
                    }
                    let significant = bytes.len();
                    let mut offset = 0_usize;
                    while offset < significant {
                        if subtitles.interrupted() {
                            break;
                        }
                        #[cfg(feature = "playback-timing")]
                        let demux_started = Instant::now();
                        let progress = parser.push(&bytes[offset..significant]);
                        #[cfg(feature = "playback-timing")]
                        DEMUX_MICROS.fetch_add(
                            u32::try_from(demux_started.elapsed().as_micros()).unwrap_or(u32::MAX),
                            Ordering::Relaxed,
                        );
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
                                if !video_started {
                                    if let Some(pts) = initial_nav_pts.take() {
                                        timeline = VideoTimeline::with_initial_pts(pts).map_err(
                                            |error| format!("initial NAV time: {error:?}"),
                                        )?;
                                    }
                                    video_started = true;
                                }
                                #[cfg(feature = "playback-timing")]
                                let prep_started = Instant::now();
                                let association = if captions.is_disabled() {
                                    timestamps.push_packet(pts_90khz, payload)
                                } else {
                                    // The caption assembler already finds every video
                                    // start code. Reuse those positions for PTS binding.
                                    // A caption-only error falls back to the independent
                                    // PTS scan for this packet and later packets.
                                    let saved = timestamps.clone();
                                    timestamps.begin_packet(pts_90khz).map_err(|error| {
                                        SessionFailure::Stream(format!(
                                            "video PTS association failed: {error:?}"
                                        ))
                                    })?;
                                    if let Err(error) =
                                        captions.push_with_start_codes(payload, |code| {
                                            timestamps
                                                .observe_start_code(code.prefix_offset, code.code);
                                        })
                                    {
                                        log::warn!("caption extraction disabled: {error}");
                                        timestamps = saved;
                                        timestamps.push_packet(pts_90khz, payload)
                                    } else {
                                        timestamps.end_packet(payload)
                                    }
                                };
                                #[cfg(feature = "playback-timing")]
                                {
                                    CAPTION_PUSH_MICROS.fetch_add(
                                        u32::try_from(prep_started.elapsed().as_micros())
                                            .unwrap_or(u32::MAX),
                                        Ordering::Relaxed,
                                    );
                                }
                                #[cfg(feature = "playback-timing")]
                                let pts_started = Instant::now();
                                association.map_err(|error| {
                                    SessionFailure::Stream(format!(
                                        "video PTS association failed: {error:?}"
                                    ))
                                })?;
                                #[cfg(feature = "playback-timing")]
                                {
                                    PTS_PUSH_MICROS.fetch_add(
                                        u32::try_from(pts_started.elapsed().as_micros())
                                            .unwrap_or(u32::MAX),
                                        Ordering::Relaxed,
                                    );
                                }
                                #[cfg(feature = "playback-timing")]
                                VIDEO_PREP_MICROS.fetch_add(
                                    u32::try_from(prep_started.elapsed().as_micros())
                                        .unwrap_or(u32::MAX),
                                    Ordering::Relaxed,
                                );
                                let mut remaining = payload;
                                let mut waits = 0;
                                loop {
                                    #[cfg(feature = "playback-timing")]
                                    let decode_started = Instant::now();
                                    #[cfg(all(
                                        not(feature = "playback-profile"),
                                        not(feature = "playback-frame-budget")
                                    ))]
                                    decoder.profiler_mut().decode_call_started();
                                    let decoded = decoder.step(remaining);
                                    #[cfg(all(
                                        not(feature = "playback-profile"),
                                        not(feature = "playback-frame-budget")
                                    ))]
                                    decoder.profiler_mut().decode_call_ended();
                                    let decoded = decoded.map_err(|error| {
                                        SessionFailure::Stream(format!(
                                            "video decode failed: {error:?}"
                                        ))
                                    })?;
                                    #[cfg(feature = "playback-timing")]
                                    MPEG_DECODE_MICROS.fetch_add(
                                        u32::try_from(decode_started.elapsed().as_micros())
                                            .unwrap_or(u32::MAX),
                                        Ordering::Relaxed,
                                    );
                                    remaining = &remaining[decoded.consumed..];
                                    match decoded.status {
                                        DecodeStatus::Event(event) => {
                                            let is_frame = matches!(&event, VideoEvent::Frame(_));
                                            #[cfg(feature = "playback-timing")]
                                            let emit_started = Instant::now();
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
                                            #[cfg(feature = "playback-timing")]
                                            FRAME_EMIT_MICROS.fetch_add(
                                                u32::try_from(emit_started.elapsed().as_micros())
                                                    .unwrap_or(u32::MAX),
                                                Ordering::Relaxed,
                                            );
                                            if is_frame {
                                                decoded_frames = decoded_frames.saturating_add(1);
                                                if decoded_frames.is_multiple_of(300) {
                                                    let (unit_address, unit_capacity) = decoder
                                                        .unit_storage_address_and_capacity()
                                                        .unwrap_or((0, 0));
                                                    let unit_external = unit_address
                                                        >= esp_idf_svc::sys::SOC_EXTRAM_LOW
                                                            as usize
                                                        && unit_address
                                                            < esp_idf_svc::sys::SOC_EXTRAM_HIGH
                                                                as usize;
                                                    #[cfg(all(
                                                        not(feature = "playback-profile"),
                                                        not(feature = "playback-frame-budget")
                                                    ))]
                                                    {
                                                        let headroom =
                                                            decoder.profiler_mut().drain();
                                                        log::info!(
                                                            "playback_proxy decode frames={} packets={} coded={} step_total_us={} work_total_us={} over_i={} over_p={} over_b={} max_excess_i_us={} max_excess_p_us={} max_excess_b_us={} min_head_us={} min_head_cycles={} work_over_i={} work_over_p={} work_over_b={} max_work_excess_i_us={} max_work_excess_p_us={} max_work_excess_b_us={} min_work_head_us={} work_src={} unit_addr={:#x} unit_cap={} unit_external={}",
                                                            decoded_frames,
                                                            report.private_packets,
                                                            headroom.frames,
                                                            headroom.total_step_us,
                                                            headroom.total_work_us,
                                                            headroom.span_over[0],
                                                            headroom.span_over[1],
                                                            headroom.span_over[2],
                                                            headroom.span_max_excess_us[0],
                                                            headroom.span_max_excess_us[1],
                                                            headroom.span_max_excess_us[2],
                                                            headroom.min_span_head_us,
                                                            headroom.min_span_head_cycles,
                                                            headroom.work_over[0],
                                                            headroom.work_over[1],
                                                            headroom.work_over[2],
                                                            headroom.work_max_excess_us[0],
                                                            headroom.work_max_excess_us[1],
                                                            headroom.work_max_excess_us[2],
                                                            headroom.min_work_head_us,
                                                            headroom.worst_work_source,
                                                            unit_address,
                                                            unit_capacity,
                                                            unit_external,
                                                        );
                                                    }
                                                    #[cfg(any(
                                                        feature = "playback-profile",
                                                        feature = "playback-frame-budget"
                                                    ))]
                                                    log::info!(
                                                        "playback_proxy decode frames={} packets={} unit_addr={:#x} unit_cap={} unit_external={}",
                                                        decoded_frames,
                                                        report.private_packets,
                                                        unit_address,
                                                        unit_capacity,
                                                        unit_external,
                                                    );
                                                }
                                                // Let the input task refill PCM after each
                                                // 30-frame decode interval.
                                                if decoded_frames.is_multiple_of(30) {
                                                    thread::yield_now();
                                                }
                                                #[cfg(feature = "playback-profile")]
                                                if decoded_frames.is_multiple_of(30) {
                                                    log_decode_profile(
                                                        decoder.profiler(),
                                                        decoded_frames,
                                                    );
                                                }
                                                #[cfg(feature = "playback-timing")]
                                                if decoded_frames.is_multiple_of(30) {
                                                    #[cfg(not(feature = "playback-profile"))]
                                                    log_io_profile(
                                                        decoded_frames,
                                                        INPUT_WAIT_MICROS
                                                            .swap(0, Ordering::Relaxed),
                                                    );
                                                    log::info!(
                                                        "playback_timing frames={} wall_us={} mpeg_us={} ac3_us={} demux_us={} prep_us={} caption_push_us={} pts_push_us={} emit_us={} caption_us={} subtitle_us={}",
                                                        decoded_frames,
                                                        timing_window.elapsed().as_micros() / 30,
                                                        MPEG_DECODE_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        AC3_DECODE_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        DEMUX_MICROS.swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        VIDEO_PREP_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        CAPTION_PUSH_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        PTS_PUSH_MICROS.swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        FRAME_EMIT_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        CAPTION_PICTURE_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        SUBTITLE_PICTURE_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                    );
                                                    log::info!(
                                                        "playback_timing_overlay frames={} sub_update_us={} sub_visible_us={} sub_check_us={} sub_render_us={} sub_forced_us={} sub_renders={} sub_wait_us={} sub_draw_us={}",
                                                        decoded_frames,
                                                        SUBTITLE_UPDATE_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        SUBTITLE_VISIBLE_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        SUBTITLE_CHECK_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        SUBTITLE_RENDER_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        SUBTITLE_FORCED_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        SUBTITLE_RENDER_COUNT
                                                            .swap(0, Ordering::Relaxed),
                                                        SUBTITLE_WAIT_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                        SUBTITLE_DRAW_MICROS
                                                            .swap(0, Ordering::Relaxed)
                                                            / 30,
                                                    );
                                                    timing_window = Instant::now();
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
                                        pts_90khz
                                            .map(|pts| shift_pts(pts, subtitles.output_pts_offset)),
                                        current_format.is_some(),
                                        command_tx,
                                    )?;
                                }
                                let sector_bytes = (index * chunk_size) as u64;
                                if audio_end
                                    == Some(batch.source_offset + sector_bytes + offset as u64)
                                {
                                    lpcm.finish_output(current_format.is_some(), command_tx)?;
                                }
                            }
                            PsStatus::Event(PsEvent::Audio {
                                stream_id,
                                pts_90khz,
                                payload,
                            }) => {
                                lpcm.push_mpeg(
                                    stream_id,
                                    payload,
                                    pts_90khz,
                                    current_format.is_some(),
                                    command_tx,
                                )?;
                                let sector_bytes = (index * chunk_size) as u64;
                                if audio_end
                                    == Some(batch.source_offset + sector_bytes + offset as u64)
                                {
                                    lpcm.finish_output(current_format.is_some(), command_tx)?;
                                }
                            }
                            PsStatus::Event(
                                PsEvent::Pack { .. } | PsEvent::Skipped { .. } | PsEvent::End,
                            ) => {}
                            PsStatus::Error(error) => {
                                return Err(SessionFailure::Stream(format!(
                                    "program stream failed: {error:?}"
                                )));
                            }
                        }
                    }
                    if batch.navigation.is_some_and(|context| {
                        subtitles.single_reference_end == Some(context.sector + index as u32)
                    }) {
                        subtitles.single_reference_end = None;
                        let mut emitted = Ok(());
                        decoder
                            .release_intra_picture(|event| {
                                if emitted.is_ok() {
                                    let is_frame = matches!(&event, VideoEvent::Frame(_));
                                    emitted = emit_frame(
                                        event,
                                        command_tx,
                                        &mut timeline,
                                        &mut timestamps,
                                        &mut current_format,
                                        &mut lpcm,
                                        &mut captions,
                                        &mut subtitles,
                                        resume_tick,
                                    );
                                    decoded_frames += u64::from(is_frame);
                                }
                            })
                            .map_err(|error| {
                                SessionFailure::Stream(format!("menu picture boundary: {error:?}"))
                            })?;
                        emitted?;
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
                initial_nav_pts = None;
                nav_clock_end = None;
                video_started = false;
                subtitles.output_pts_offset = 0;
                subtitles.continuation_format = None;
                subtitles.clock_segments.clear();
            }
            Err(error) => return Err(error),
        }
    }

    if subtitles.interrupted() {
        if !lpcm.end_sent {
            send_command(command_tx, LinkCommand::CancelRoute)?;
        }
        report.forced_action = subtitles.forced_action;
        report.decoded_frames = decoded_frames;
        report.menu_button_count = subtitles.menu_button_count;
        report.subtitles = Some(subtitles);
        return Ok(report);
    }

    parser
        .finish()
        .map_err(|error| format!("program stream finish failed: {error:?}"))?;
    lpcm.finish()?;
    decoded_frames += finish_video_segment(
        &mut decoder,
        command_tx,
        &mut timeline,
        &mut timestamps,
        &mut current_format,
        &mut lpcm,
        &mut captions,
        &mut subtitles,
        resume_tick,
    )?;
    #[cfg(feature = "playback-frame-budget")]
    decoder.profiler_mut().finish();
    if current_format.is_none() && !lpcm.pending.is_empty() {
        return Err(SessionFailure::Media(
            "DVD LPCM data was decoded but no video format was found".into(),
        ));
    }
    if !lpcm.end_sent {
        send_command(command_tx, LinkCommand::AudioEnd)?;
    }
    report.forced_action = subtitles.forced_action;
    report.decoded_frames = decoded_frames;
    report.menu_button_count = subtitles.menu_button_count;
    report.subtitles = Some(subtitles);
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
            if let Some(previous) = subtitles.continuation_format.take() {
                // Source labels alone do not change storage or presentation.
                let previous_output = video_format::video_config(0, previous);
                let next_output = video_format::video_config(0, format);
                if previous.layout != format.layout
                    || previous_output != next_output
                    || next_output.is_err()
                {
                    log::info!("playback_proxy format_boundary old_output={previous_output:?}");
                    log::info!("playback_proxy format_boundary new_output={next_output:?}");
                    log::info!(
                        "playback_proxy format_boundary old_layout={:?}",
                        previous.layout
                    );
                    log::info!(
                        "playback_proxy format_boundary new_layout={:?}",
                        format.layout
                    );
                    send_command(
                        command_tx,
                        LinkCommand::ContinueFormat(format, lpcm.selected),
                    )?;
                    // An audio end belongs to an epoch, not to the entire route.
                    lpcm.end_sent = false;
                    lpcm.flush_pending(command_tx)?;
                }
                *current_format = Some(format);
                return Ok(());
            }
            if current_format.is_some() {
                captions.clear_memories();
                subtitles.reset()?;
                *timeline = VideoTimeline::new();
            }
            // The first format must preserve a NAV startup hint.
            *current_format = Some(format);
            send_command(command_tx, LinkCommand::NewFormat(format, lpcm.selected))?;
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
                        send_command(command_tx, LinkCommand::NewFormat(format, lpcm.selected))?;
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
            #[cfg(feature = "playback-timing")]
            let caption_started = Instant::now();
            let snapshot = match captions.picture_with(
                frame.syntax.first_picture().header.position.byte_offset,
                frame.syntax.first_picture().header.temporal_reference,
                frame.presentation,
                PsramCaptionScreens::try_snapshot,
            ) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    log::warn!("caption output disabled: {error}");
                    None
                }
            };
            #[cfg(feature = "playback-timing")]
            CAPTION_PICTURE_MICROS.fetch_add(
                u32::try_from(caption_started.elapsed().as_micros()).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            if !dvd_p4_playback::preroll::present_video(timestamp.pts_90khz, resume_tick) {
                subtitles.advance(timestamp.pts_90khz)?;
                return Ok(());
            }
            let data_len = visible_frame_bytes(frame.layout)
                .map_err(|error| format!("video layout failed: {error}"))?;
            #[cfg(feature = "playback-timing")]
            let subtitle_started = Instant::now();
            let (mut overlay, mut forced) = subtitles.picture(
                timestamp.pts_90khz,
                (frame.layout.visible_width, frame.layout.visible_height),
            )?;
            let live_update = subtitles.poll_live_menu(
                timestamp.pts_90khz,
                (frame.layout.visible_width, frame.layout.visible_height),
            )?;
            if let Some(update) = &live_update {
                overlay = update.pixels.clone();
                forced = update.forced;
            }
            #[cfg(feature = "playback-timing")]
            SUBTITLE_PICTURE_MICROS.fetch_add(
                u32::try_from(subtitle_started.elapsed().as_micros()).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            let overlay_generation = overlay.as_ref().map(|_| subtitles.generation);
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
                    overlay_generation,
                    captions: snapshot,
                    pts_90khz: shift_pts(timestamp.pts_90khz, subtitles.output_pts_offset),
                    duration_90khz: timestamp.duration_90khz,
                    layout: frame.layout,
                    picture_flags,
                    data_len,
                    pooled: frame.frame,
                }),
            )?;
            if subtitles.route.and_then(|route| route.navigation).is_some() {
                let state = (
                    subtitles.menu_button_count,
                    subtitles
                        .pipeline
                        .as_ref()
                        .map_or(
                            0,
                            dvd_p4_playback::overlay::SubtitlePipeline::selected_button,
                        )
                        .min(subtitles.menu_button_count),
                );
                if subtitles.last_menu_state != Some(state) {
                    subtitles.last_menu_state = Some(state);
                    if live_update.is_none() {
                        send_command(
                            command_tx,
                            LinkCommand::MenuState {
                                count: state.0,
                                selected: state.1,
                            },
                        )?;
                    }
                }
            }
            if let Some(update) = live_update {
                send_command(
                    command_tx,
                    LinkCommand::MenuOverlay {
                        size: update.size,
                        pixels: update.pixels,
                        forced: update.forced,
                        count: update.count,
                        selected: update.selected,
                    },
                )?;
                if let Some(command) = update.action {
                    thread::sleep(Duration::from_millis(
                        dvd_p4_playback::overlay::BUTTON_ACTION_DELAY_MS,
                    ));
                    subtitles.forced_action = Some(command);
                    if let Some(interrupt) = &subtitles.action_interrupt {
                        interrupt.store(true, Ordering::Release);
                    }
                }
            }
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
        LinkCommand::Audio(_) => Some(&AUDIO_COMMAND_WAIT_MICROS),
        LinkCommand::Ac3Packet { .. } | LinkCommand::DtsPacket { .. } => {
            Some(&AUDIO_COMMAND_WAIT_MICROS)
        }
        LinkCommand::Frame(_) => Some(&VIDEO_COMMAND_WAIT_MICROS),
        LinkCommand::NewFormat(_, _)
        | LinkCommand::ContinueFormat(_, _)
        | LinkCommand::InputConsumed
        | LinkCommand::AudioEnd
        | LinkCommand::CancelRoute
        | LinkCommand::MenuOverlay { .. }
        | LinkCommand::MenuState { .. } => None,
        LinkCommand::Ac3Reset | LinkCommand::Ac3ClockSegment | LinkCommand::DtsReset => None,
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

// Retain one domain's file locations. Recheck every route's cell bounds,
// including when its files came from the previous route.
fn cached_route_vobs<B: PlaybackBackend>(
    udf: &mut LinkUdf<'_, B>,
    metadata: &mut playback_metadata::Cache,
    domain: Domain,
    cells: &[Cell],
) -> Result<[Option<UdfFile>; 9], SessionFailure> {
    let generation = udf.device_mut().transport_mut().media_generation();
    metadata.prepare(
        generation,
        dvd_p4_media_io::BlockDevice::block_count(udf.device_mut()),
    );
    if let Some((previous, files)) = metadata.vobs
        && previous == domain
    {
        validate_route_vobs(&files, cells)?;
        return Ok(files);
    }
    let files = find_route_vobs(udf, domain, cells)?;
    if udf.device_mut().transport_mut().media_generation() != generation {
        metadata.clear();
        return Err(SessionFailure::Media(
            "media changed during VOB lookup".into(),
        ));
    }
    metadata.vobs = Some((domain, files));
    Ok(files)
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
    validate_route_vobs(&vobs, cells)?;
    Ok(vobs)
}

fn validate_route_vobs(vobs: &[Option<UdfFile>; 9], cells: &[Cell]) -> Result<(), SessionFailure> {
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
    Ok(())
}

fn find_title_vobs<D>(
    udf: &mut UdfReader<D>,
    title_set: u8,
) -> Result<[Option<UdfFile>; 9], SessionFailure>
where
    D: dvd_p4_media_io::BlockDevice<Error = MmcDeviceError<BackendError>>,
{
    let directory = udf
        .find(&["VIDEO_TS"])
        .map_err(|error| udf_failure("VIDEO_TS lookup", error))?;
    let names: [String; 9] =
        std::array::from_fn(|part| format!("VTS_{title_set:02}_{}.VOB", part + 1));
    let mut files = udf
        .find_children(directory, &names.each_ref().map(String::as_str))
        .map_err(|error| udf_failure("selected-title VOB lookup", error))?
        .into_iter();
    vob_route::title_vobs(title_set, |_| {
        Ok(files
            .next()
            .flatten()
            .map(|file| (file, file.information_length, file.is_directory())))
    })
    .map_err(|error| match error {
        vob_route::TitleVobError::Lookup(error) => error,
        other => SessionFailure::Media(format!("selected-title VOB set: {other:?}")),
    })
}

fn send_lpcm_audio<B: PlaybackBackend>(
    transport: &mut B,
    audio: &AudioToSend,
    sample_base: u64,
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
    if samples.is_empty() || !samples.len().is_multiple_of(audio.frame_bytes) {
        return Err(SessionFailure::Media(
            "DVD LPCM packet contains an incomplete sample group".into(),
        ));
    }
    let total_frames = samples.len() / audio.frame_bytes;
    let mut sent_frames = 0_usize;
    while sent_frames < total_frames {
        let frames = (total_frames - sent_frames).min(transport.audio_packet_frames());
        let byte_start = sent_frames
            .checked_mul(audio.frame_bytes)
            .ok_or_else(|| "DVD LPCM chunk offset overflow".to_owned())?;
        let byte_len = frames
            .checked_mul(audio.frame_bytes)
            .ok_or_else(|| "DVD LPCM chunk length overflow".to_owned())?;
        let byte_end = byte_start
            .checked_add(byte_len)
            .ok_or_else(|| "DVD LPCM chunk end overflow".to_owned())?;
        let sample_offset =
            u64::try_from(sent_frames).map_err(|_| "DVD LPCM sample offset overflow".to_owned())?;
        let timestamp = sample_offset
            .checked_mul(720_000)
            .map(|ticks| ticks / u64::from(audio.sample_rate_hz))
            .and_then(|delta| audio.first_timestamp_720khz.checked_add(delta))
            .ok_or_else(|| "DVD LPCM chunk timestamp overflow".to_owned())?;
        let first_sample = audio
            .first_sample
            .checked_sub(sample_base)
            .and_then(|first| first.checked_add(sample_offset))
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

// Elapsed microseconds per decoded picture over each 30-picture window.
// CSS completion includes lookup and authentication; encrypted sector count is
// a raw window total. Link and decode run concurrently, so do not sum their
// elapsed times. Detailed profiling owns its input-wait counter drain.
#[cfg(any(feature = "playback-profile", feature = "playback-timing"))]
fn log_io_profile(frames: u64, input: u32) {
    log::info!(
        "playback_profile_io end={} input_us={} mmc_begin_us={} mmc_finish_us={} css_us={} css_sectors={} writer_us={} writer_frames={}",
        frames,
        input / 30,
        MMC_BEGIN_MICROS.swap(0, Ordering::Relaxed) / 30,
        MMC_FINISH_MICROS.swap(0, Ordering::Relaxed) / 30,
        CSS_COMPLETE_MICROS.swap(0, Ordering::Relaxed) / 30,
        CSS_SCRAMBLED_SECTORS.swap(0, Ordering::Relaxed),
        VIDEO_WRITER_MICROS.swap(0, Ordering::Relaxed) / 30,
        VIDEO_WRITER_FRAMES.swap(0, Ordering::Relaxed),
    );
}

#[cfg(feature = "playback-profile")]
fn log_decode_profile(profiler: &PlaybackProfiler, frames: u64) {
    const WINDOW_FRAMES: u32 = 30;
    const CYCLES_PER_MICROSECOND: u32 = 400;
    let counters = profiler.drain();
    // The timing report owns this drain when both diagnostic features are on.
    #[cfg(feature = "playback-timing")]
    let ac3_decode = AC3_DECODE_MICROS.load(Ordering::Relaxed);
    #[cfg(not(feature = "playback-timing"))]
    let ac3_decode = AC3_DECODE_MICROS.swap(0, Ordering::Relaxed);
    let mp2_frames = MP2_PROFILE_FRAMES.swap(0, Ordering::Relaxed);
    let mp2_unpack = MP2_UNPACK_CYCLES.swap(0, Ordering::Relaxed);
    let mp2_history = MP2_HISTORY_CYCLES.swap(0, Ordering::Relaxed);
    let mp2_matrix = MP2_MATRIX_CYCLES.swap(0, Ordering::Relaxed);
    let mp2_window = MP2_WINDOW_CYCLES.swap(0, Ordering::Relaxed);
    let mp2_buffer = MP2_BUFFER_CYCLES.swap(0, Ordering::Relaxed);
    let mp2_pcm = MP2_PCM_CYCLES.swap(0, Ordering::Relaxed);
    let mp2_push = MP2_PUSH_CYCLES.swap(0, Ordering::Relaxed);
    let input_wait = INPUT_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let audio_buffer_wait = AUDIO_BUFFER_WAIT_MICROS.swap(0, Ordering::Relaxed);
    log::debug!(
        "playback_profile decode_wait_us input={} audio_buffer={}",
        input_wait / WINDOW_FRAMES,
        audio_buffer_wait / WINDOW_FRAMES
    );
    log::debug!(
        "playback_profile ac3_decode_us_per_video_frame={}",
        ac3_decode / WINDOW_FRAMES
    );
    if mp2_frames != 0 {
        log::info!(
            "playback_profile_mp2 end={} frames={} unpack_us={} history_us={} matrix_us={} window_us={} buffer_us={} pcm_us={} push_us={}",
            frames,
            mp2_frames,
            mp2_unpack / CYCLES_PER_MICROSECOND,
            mp2_history / CYCLES_PER_MICROSECOND,
            mp2_matrix / CYCLES_PER_MICROSECOND,
            mp2_window / CYCLES_PER_MICROSECOND,
            mp2_buffer / CYCLES_PER_MICROSECOND,
            mp2_pcm / CYCLES_PER_MICROSECOND,
            mp2_push / CYCLES_PER_MICROSECOND,
        );
    }
    log_io_profile(frames, input_wait);
    let density = profiler.drain_non_intra_density();
    let inter_residual = profiler.drain_inter_residual_density();
    let (source_first, source_last, source_frames) = profiler.drain_source_range();
    let (predicted_intra_macroblocks, predicted_inter_macroblocks) =
        profiler.drain_predicted_macroblock_counts();
    let (
        slice_units,
        slice_bytes,
        slice_max_bytes,
        slices_over_2k,
        slices_over_4k,
        slice_first_address,
        slice_last_address,
        slices_external,
        slices_internal,
    ) = profiler.drain_slice_lengths();
    let (even_slices, odd_slices, even_cycles, odd_cycles, peak_side_cycles, peak_imbalance_cycles) =
        profiler.drain_slice_balance();
    let video_wait = VIDEO_COMMAND_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let audio_wait = AUDIO_COMMAND_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let frame_wait = FRAME_BUFFER_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let video_transmit = VIDEO_TRANSMIT_MICROS.swap(0, Ordering::Relaxed);
    let audio_transmit = AUDIO_TRANSMIT_MICROS.swap(0, Ordering::Relaxed);
    let video_credit_wait = VIDEO_CREDIT_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let audio_credit_wait = AUDIO_CREDIT_WAIT_MICROS.swap(0, Ordering::Relaxed);
    let micros_per_frame =
        |index: usize| counters[index].cycles / CYCLES_PER_MICROSECOND / WINDOW_FRAMES;
    log::log!(
        if cfg!(feature = "playback-timing") {
            log::Level::Debug
        } else {
            log::Level::Info
        },
        "playback_profile_slice_balance end={} even_slices={} odd_slices={} even_us_per_picture={} odd_us_per_picture={} peak_side_us={} peak_imbalance_us={}",
        frames,
        even_slices,
        odd_slices,
        even_cycles / u64::from(CYCLES_PER_MICROSECOND) / u64::from(WINDOW_FRAMES),
        odd_cycles / u64::from(CYCLES_PER_MICROSECOND) / u64::from(WINDOW_FRAMES),
        peak_side_cycles / u64::from(CYCLES_PER_MICROSECOND),
        peak_imbalance_cycles / u64::from(CYCLES_PER_MICROSECOND),
    );
    log::info!(
        "playback_profile_core end={} input_us={} ac3_us={} intra_us={} pred_us={} coeff_us={} idct_us={} motion_us={} unit_us={} header_us={} matrix_us={} video_cmd_us={} frame_wait_us={} mmc_us={} mmc_max_us={} mmc_calls={} mmc_bytes={} batch_us={} batch_full={} video_tx_us={} audio_tx_us={} src_first={} src_last={} src_frames={} blocks={} dense9={}",
        frames,
        input_wait / WINDOW_FRAMES,
        ac3_decode / WINDOW_FRAMES,
        micros_per_frame(0),
        micros_per_frame(5),
        micros_per_frame(10),
        micros_per_frame(11),
        micros_per_frame(14),
        micros_per_frame(24),
        micros_per_frame(25),
        micros_per_frame(26),
        video_wait / WINDOW_FRAMES,
        frame_wait / WINDOW_FRAMES,
        MMC_READ_TOTAL_MICROS.swap(0, Ordering::Relaxed) / WINDOW_FRAMES,
        MMC_READ_MAX_MICROS.swap(0, Ordering::Relaxed),
        MMC_READ_CALLS.swap(0, Ordering::Relaxed),
        MMC_READ_BYTES.swap(0, Ordering::Relaxed),
        BATCH_HANDOFF_MICROS.swap(0, Ordering::Relaxed) / WINDOW_FRAMES,
        BATCH_HANDOFF_FULL.swap(0, Ordering::Relaxed),
        video_transmit / WINDOW_FRAMES,
        audio_transmit / WINDOW_FRAMES,
        source_first,
        source_last,
        source_frames,
        density.iter().sum::<u32>(),
        density[9..].iter().sum::<u32>(),
    );
    log::debug!(
        "playback_profile_detail end={} residual_us={} block_loop_us={} coded_dispatch_us={} uncoded_dispatch_us={} rebase_us={} inverse_quant_us={} reconstruction_us={} prediction_plan_us={} prediction_kernel_us={} residual_add_us={} mb_mode_us={} motion_vector_us={} coded_pattern_us={} slice_end_us={} address_increment_us={} intra_coeff_us={} intra_idct_us={} intra_place_us={} pred_intra_mb={} pred_inter_mb={}",
        frames,
        micros_per_frame(9),
        micros_per_frame(22),
        micros_per_frame(20),
        micros_per_frame(21),
        micros_per_frame(19),
        micros_per_frame(23),
        micros_per_frame(12),
        micros_per_frame(13),
        micros_per_frame(14),
        micros_per_frame(15),
        micros_per_frame(6),
        micros_per_frame(8),
        micros_per_frame(7),
        micros_per_frame(16),
        micros_per_frame(17),
        micros_per_frame(1),
        micros_per_frame(3),
        micros_per_frame(4),
        predicted_intra_macroblocks,
        predicted_inter_macroblocks,
    );
    log::log!(
        if cfg!(feature = "playback-timing") {
            log::Level::Debug
        } else {
            log::Level::Info
        },
        "playback_profile_slices end={} units={} bytes={} max={} over_2k={} over_4k={} first_ptr={:#x} last_ptr={:#x} external={} internal={}",
        frames,
        slice_units,
        slice_bytes,
        slice_max_bytes,
        slices_over_2k,
        slices_over_4k,
        slice_first_address,
        slice_last_address,
        slices_external,
        slices_internal,
    );
    log::debug!(
        "playback_profile_intra end={} coeff_us={} clear_us={} dc_vlc_us={} dc_diff_us={} ac_vlc_us={} ac_payload_us={} place_us={} ac_calls={} place_calls={}",
        frames,
        micros_per_frame(1),
        micros_per_frame(27),
        micros_per_frame(28),
        micros_per_frame(29),
        micros_per_frame(30),
        micros_per_frame(31),
        micros_per_frame(32),
        counters[30].calls,
        counters[32].calls,
    );
    log::debug!(
        "playback_profile frames={} intra_slice_us={} predicted_slice_us={} intra_calls={} predicted_calls={}",
        frames,
        micros_per_frame(0),
        micros_per_frame(5),
        counters[0].calls,
        counters[5].calls
    );
    log::debug!(
        "playback_profile backpressure_us video_command={} audio_command={} frame_buffer={}",
        video_wait / WINDOW_FRAMES,
        audio_wait / WINDOW_FRAMES,
        frame_wait / WINDOW_FRAMES,
    );
    log::debug!(
        "playback_profile link_us video_transmit={} video_credit={} audio_transmit={} audio_credit={}",
        video_transmit / WINDOW_FRAMES,
        video_credit_wait / WINDOW_FRAMES,
        audio_transmit / WINDOW_FRAMES,
        audio_credit_wait / WINDOW_FRAMES,
    );
    log::debug!(
        "playback_profile mmc_us total={} begin={} finish={} calls={} bytes={} max={} over_50ms={}",
        MMC_READ_TOTAL_MICROS.swap(0, Ordering::Relaxed) / WINDOW_FRAMES,
        MMC_BEGIN_MICROS.swap(0, Ordering::Relaxed) / WINDOW_FRAMES,
        MMC_FINISH_MICROS.swap(0, Ordering::Relaxed) / WINDOW_FRAMES,
        MMC_READ_CALLS.swap(0, Ordering::Relaxed),
        MMC_READ_BYTES.swap(0, Ordering::Relaxed),
        MMC_READ_MAX_MICROS.swap(0, Ordering::Relaxed),
        MMC_READ_OVER_50MS.swap(0, Ordering::Relaxed)
    );
    log::debug!(
        "playback_profile batch_us handoff={} calls={} full={} reads_while_waiting={}",
        BATCH_HANDOFF_MICROS.swap(0, Ordering::Relaxed) / WINDOW_FRAMES,
        BATCH_HANDOFF_CALLS.swap(0, Ordering::Relaxed),
        BATCH_HANDOFF_FULL.swap(0, Ordering::Relaxed),
        MMC_INPUT_WAIT_READS.swap(0, Ordering::Relaxed),
    );
    let (write_us, wait_us, calls, short, bytes) = crate::usb_cdc::UsbCdc::take_write_profile();
    log::debug!(
        "playback_profile usb_write_us total={} wait={} calls={} short={} bytes={}",
        write_us / WINDOW_FRAMES,
        wait_us / WINDOW_FRAMES,
        calls,
        short,
        bytes
    );
    log::debug!(
        "playback_profile residual_us={} residual_coeff_us={} residual_idct_us={} reconstruction_us={} prediction_plan_us={} prediction_kernel_us={} residual_add_us={}",
        micros_per_frame(9),
        micros_per_frame(10),
        micros_per_frame(11),
        micros_per_frame(12),
        micros_per_frame(13),
        micros_per_frame(14),
        micros_per_frame(15)
    );
    log::debug!(
        "playback_profile residual_detail_us init={} rebase={} coded_dispatch={} uncoded_dispatch={} block_loop={} inverse_quant={}",
        micros_per_frame(18),
        micros_per_frame(19),
        micros_per_frame(20),
        micros_per_frame(21),
        micros_per_frame(22),
        micros_per_frame(23)
    );
    log::debug!(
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
    log::debug!(
        "playback_profile non_intra_blocks={} density_1={} density_2={} density_3_4={} density_5_8={} density_9_plus={}",
        density.iter().sum::<u32>(),
        density[1],
        density[2],
        density[3..=4].iter().sum::<u32>(),
        density[5..=8].iter().sum::<u32>(),
        density[9..].iter().sum::<u32>()
    );
    log::debug!(
        "playback_profile inter_residual frame_none={} frame_partial={} frame_all={} field_none={} field_partial={} field_all={}",
        inter_residual[0][0],
        inter_residual[0][1..6].iter().sum::<u32>(),
        inter_residual[0][6],
        inter_residual[1][0],
        inter_residual[1][1..6].iter().sum::<u32>(),
        inter_residual[1][6]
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
