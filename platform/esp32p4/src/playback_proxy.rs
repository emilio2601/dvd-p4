//! Version-2 P4 endpoint for the unified host companion session.

#[cfg(feature = "playback-profile")]
use std::sync::atomic::{AtomicU32, Ordering};
use std::{
    collections::VecDeque,
    fmt,
    io::{self, Read, Write},
    sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError},
    thread,
    time::{Duration, Instant},
};

use dvd_p4_companion_protocol::{
    AudioConfig, AudioData, Capabilities, Clock, ColourMatrix, Credit, CreditStream,
    ERROR_PREFIX_LEN, EndReason, EndStream, ErrorCode, FLAG_END, FrameHeader, FrameKind,
    HEADER_LEN, MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES, MAX_MMC_TRANSFER, MmcWireError, PixelFormat,
    ProtocolError, SampleFormat, StartPosition, StartUnit, VideoConfig, VideoFrame, VideoRange,
    WireMmcRequest, decode_error, decode_mmc_completion, decode_mmc_data, encode_audio_data,
    encode_error, encode_mmc_data,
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
    AspectRatio, DecodeLimits, DecodeProfiler, DecodeStatus, DecodedFrame, FinishProgress,
    FrameLayout, FrameStore, InverseDctKernel, InverseQuantizationKernel, MatrixCoefficients,
    MotionCompensationKernel, Mpeg2Decoder, VideoEvent, VideoFormat,
};
use dvd_p4_player_core::{PresentationError, VideoTimeline};
use dvd_p4_udf::{UdfError, UdfFile, UdfReader};

use crate::{
    idct_pie::PieQ15InverseDct,
    motion_pie::PieMotionCompensation,
    psram::{PsramBuffer, PsramFrameFactory},
    quant_pie::PieInverseQuantization,
    usb_cdc::UsbCdc,
};

#[cfg(not(feature = "playback-profile"))]
type PlaybackProfiler = dvd_p4_mpeg2::NoopDecodeProfiler;
#[cfg(feature = "playback-profile")]
type PlaybackProfiler = crate::cycles::PlaybackProfiler;

#[cfg(feature = "playback-profile")]
static VIDEO_COMMAND_WAIT_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static AUDIO_COMMAND_WAIT_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static FRAME_BUFFER_WAIT_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static VIDEO_TRANSMIT_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static AUDIO_TRANSMIT_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static VIDEO_CREDIT_WAIT_CYCLES: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "playback-profile")]
static AUDIO_CREDIT_WAIT_CYCLES: AtomicU32 = AtomicU32::new(0);

// The decoder holds its own reference/reorder working set plus every frame in
// flight to the transmit thread, so the pool must cover both.
const FRAME_POOL_CAPACITY: usize = 40;
const PTS_ASSOCIATION_CAPACITY: usize = 16;
const AUDIO_SAMPLE_RATE: u32 = 48_000;
const AUDIO_PACKET_BUFFER_COUNT: usize = COMMAND_CHANNEL_DEPTH + 2;
const AUDIO_WIRE_MAX_FRAMES: usize =
    (MAX_FRAME_PAYLOAD as usize - AudioData::PREFIX_LEN) / BYTES_PER_SAMPLE_FRAME;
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
const LINK_THREAD_STACK: usize = 32 * 1024;
// Decode outranks the link task so the decoder keeps its core and the floating
// link task is scheduled onto the other core, giving true overlap. Both stay
// low enough to yield to system and USB service tasks.
const DECODE_TASK_PRIORITY: u32 = 2;
const LINK_TASK_PRIORITY: u32 = 1;
// The decoder yields while a pooled frame buffer is in flight to the transmit
// task; it sleeps only as a rare fallback because the 100 Hz tick rounds a
// sub-tick sleep up to 10 ms.
const FRAME_WAIT_MAX_ITERS: u32 = 200_000;
const FRAME_WAIT_SLEEP_EVERY: u32 = 64;
const FRAME_WAIT_SLEEP: Duration = Duration::from_millis(2);

/// Installs the unified link and runs the pipelined A/V integration
/// path through its version-2 MMC and A/V substreams.
///
/// A link or protocol failure ends the session generation: the firmware waits
/// for the host to drop DTR, then renegotiates from a clean input stream. A
/// media failure retries on the same session.
///
/// The pipeline runs on two tasks. The main task decodes MPEG-2 into pooled
/// YUV frames on core 0; a lower-priority link thread reads the disc ahead of
/// the decoder and transmits finished frames. The decode task outranks the link
/// task and owns core 0, so the scheduler runs the link on core 1 and the two
/// overlap. (Measured: the link runs on core 1 about 94% of the time.)
pub(crate) fn run() -> ! {
    set_task_priority(DECODE_TASK_PRIORITY);
    let link = UsbCdc::install().expect("install USB-OTG TinyUSB playback link");
    let report = loop {
        log::info!("playback_proxy waiting_for_host protocol=2 interface=usb-otg-tinyusb-cdc");
        link.wait_connected();
        match link.discard_input() {
            Ok(discarded) => log::info!("playback_proxy link_ready discarded_bytes={discarded}"),
            Err(error) => {
                log::warn!("playback_proxy link_reset_failed error={error}");
                link.wait_session_end();
                continue;
            }
        }
        let mut transport = RemoteMmcTransportV2::new(link);
        let outcome = match transport.handshake() {
            Ok(()) => run_session(transport),
            Err(error) => Err(SessionFailure::Link(error)),
        };
        match outcome {
            Ok(report) => break report,
            Err(error) => {
                log::warn!("playback_proxy session_lost error={error}");
                report_failure(link, &error);
                link.discard_output();
                link.wait_session_end();
            }
        }
    };
    log::info!(
        "playback_proxy V2_AV_COMPLETE vob_files={} frames={} dropped_frames={} private_packets={} audio_frames={} status=complete",
        report.vob_files,
        report.frames,
        report.dropped_frames,
        report.private_packets,
        report.audio_frames
    );
    loop {
        thread::sleep(Duration::from_secs(60));
    }
}

/// Why a session attempt stopped, split by whether the link can be reused.
#[derive(Debug)]
enum SessionFailure {
    /// The host link or protocol failed; this session generation is over.
    Link(RemoteError),
    /// The disc or its contents could not be played over an intact link.
    Media(String),
    /// One unit of the stream was unreadable or corrupt; the pipeline can
    /// resume at the next sequence header.
    Stream(String),
}

impl fmt::Display for SessionFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link(error) => write!(formatter, "link: {error}"),
            Self::Stream(error) => write!(formatter, "stream: {error}"),
            Self::Media(error) => write!(formatter, "media: {error}"),
        }
    }
}

impl From<RemoteError> for SessionFailure {
    fn from(error: RemoteError) -> Self {
        Self::Link(error)
    }
}

impl From<String> for SessionFailure {
    fn from(error: String) -> Self {
        Self::Media(error)
    }
}

fn device_failure(context: &str, error: MmcDeviceError<RemoteError>) -> SessionFailure {
    match error {
        MmcDeviceError::Transport(error) => SessionFailure::Link(error),
        error => SessionFailure::Media(format!("{context}: {error:?}")),
    }
}

fn udf_failure(context: &str, error: UdfError<MmcDeviceError<RemoteError>>) -> SessionFailure {
    match error {
        UdfError::Device(error) => device_failure(context, error),
        error => SessionFailure::Media(format!("{context}: {error:?}")),
    }
}

fn run_session(
    mut transport: RemoteMmcTransportV2<UsbCdc>,
) -> Result<VideoPlaybackReport, SessionFailure> {
    loop {
        let (returned, result) = run_pipeline(transport);
        transport = returned;
        match result {
            Ok(report) => {
                transport.finish()?;
                return Ok(report);
            }
            Err(SessionFailure::Media(error) | SessionFailure::Stream(error)) => {
                log::warn!("playback_proxy waiting_for_media error={error}");
                thread::sleep(MEDIA_RETRY_INTERVAL);
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct VideoPlaybackReport {
    vob_files: u8,
    frames: u64,
    dropped_frames: u64,
    private_packets: u64,
    audio_frames: u64,
}

/// Decoded frame handed from the decode task to the link transmitter, keyed by
/// its presentation timestamp so the link task can stamp the current epoch.
struct FrameToSend {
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

/// One-way instruction from the decode task to the link task.
enum LinkCommand {
    /// Open a new A/V epoch for this format (first format or a discontinuity).
    NewFormat(VideoFormat),
    /// Transmit decoded LPCM under receiver credit, then recycle its buffer.
    Audio(AudioToSend),
    /// Transmit a decoded frame under receiver credit.
    Frame(FrameToSend),
}

/// One read-ahead batch of VOB sectors carried on a recycled PSRAM buffer.
struct SectorBatch {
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
    frames: u64,
    dropped_frames: u64,
    audio_frames: u64,
    video_credit_wait_ms: u64,
}

/// A single video-credit wait this long is reported.
const VIDEO_CREDIT_WAIT_REPORT: Duration = Duration::from_secs(1);

/// Decode-task tallies folded into the combined report.
#[derive(Clone, Copy, Debug, Default)]
struct DecodeReport {
    private_packets: u64,
}

/// Current A/V epoch kept on the link task.
#[derive(Clone, Copy, Debug, Default)]
struct AvState {
    epoch: u32,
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
        self.returned
            .recv()
            .map_err(|_| SessionFailure::Media("LPCM buffer recycler closed".into()))
    }

    fn put(&mut self, buffer: PsramBuffer) {
        self.free.push(buffer);
    }
}

/// Selected LPCM decoder plus packets awaiting the first video configuration.
struct LpcmDecodeState<'a> {
    decoder: Option<LpcmDecoder>,
    buffers: AudioBufferPool<'a>,
    pending: Vec<AudioToSend>,
    discarded_unanchored_frames: u64,
    header_disagreements: u64,
}

impl<'a> LpcmDecodeState<'a> {
    fn new(returned: &'a Receiver<PsramBuffer>) -> Self {
        Self {
            decoder: None,
            buffers: AudioBufferPool::new(returned),
            pending: Vec::with_capacity(AUDIO_PACKET_BUFFER_COUNT),
            discarded_unanchored_frames: 0,
            header_disagreements: 0,
        }
    }

    /// Forgets the selected substream and any audio held back for a video
    /// configuration that never came, returning its buffers to the pool.
    fn discard(&mut self) {
        self.decoder = None;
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
        let substream_id = *payload
            .first()
            .ok_or_else(|| SessionFailure::Media("empty private_stream_1 payload".into()))?;
        if self.decoder.is_none() {
            if !(0xa0..=0xa7).contains(&substream_id) {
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
        let audio = AudioToSend {
            buffer,
            offset,
            len,
            first_sample,
            first_timestamp_720khz: timestamp,
        };
        if video_configured {
            send_command(command_tx, LinkCommand::Audio(audio))
        } else {
            self.pending.push(audio);
            Ok(())
        }
    }

    fn flush_pending(
        &mut self,
        command_tx: &SyncSender<LinkCommand>,
    ) -> Result<(), SessionFailure> {
        for audio in self.pending.drain(..) {
            send_command(command_tx, LinkCommand::Audio(audio))?;
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), SessionFailure> {
        let decoder = self.decoder.as_ref().ok_or_else(|| {
            SessionFailure::Media("no DVD LPCM substream found in first title".into())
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

/// Sequential reader over the contiguous first-title VOB set.
struct VobReader<'a> {
    vobs: &'a [Option<UdfFile>; 9],
    vob_index: usize,
    block: u32,
}

impl<'a> VobReader<'a> {
    /// Positions the reader `start` into the set. A position at or past the
    /// end leaves nothing to read.
    fn starting_at(vobs: &'a [Option<UdfFile>; 9], start: StartPosition) -> Self {
        let extents: Vec<u64> = vobs
            .iter()
            .flatten()
            .map(|vob| u64::from(vob.extent_blocks()))
            .collect();
        let total: u64 = extents.iter().sum();
        let mut sectors = match start.unit {
            StartUnit::Sectors => u64::from(start.position),
            StartUnit::PerMille => total * u64::from(start.position) / 1_000,
        };
        let mut vob_index = 0;
        while extents
            .get(vob_index)
            .is_some_and(|extent| sectors >= *extent)
        {
            sectors -= extents[vob_index];
            vob_index += 1;
        }
        if start != StartPosition::BEGINNING {
            log::info!(
                "playback_proxy start_position vob={} block={sectors} total_sectors={total}",
                vob_index + 1
            );
        }
        Self {
            vobs,
            vob_index,
            block: u32::try_from(sectors).unwrap_or(u32::MAX),
        }
    }

    /// Next `(vob_index, file, first_block, blocks)` read unit, or `None` when
    /// the set is exhausted. The set is contiguous, so the first empty slot ends
    /// it.
    fn next(&mut self) -> Option<(usize, UdfFile, u32, u32)> {
        loop {
            let vob = (*self.vobs.get(self.vob_index)?)?;
            let extent = vob.extent_blocks();
            if self.block >= extent {
                self.vob_index += 1;
                self.block = 0;
                continue;
            }
            let blocks = (extent - self.block).min(VOB_READ_SECTORS);
            let unit = (self.vob_index, vob, self.block, blocks);
            self.block += blocks;
            return Some(unit);
        }
    }
}

type LinkUdf<'a> = UdfReader<DvdMmcDevice<&'a mut RemoteMmcTransportV2<UsbCdc>>>;

/// Runs one full pipeline attempt: reads and transmits on a pinned link task,
/// decodes on the calling (main) task, and returns the transport for reuse.
fn run_pipeline(
    transport: RemoteMmcTransportV2<UsbCdc>,
) -> (
    RemoteMmcTransportV2<UsbCdc>,
    Result<VideoPlaybackReport, SessionFailure>,
) {
    let seek_at_start = transport.start != StartPosition::BEGINNING;
    let (sector_tx, sector_rx) = mpsc::sync_channel::<SectorBatch>(SECTOR_CHANNEL_DEPTH);
    let (return_tx, return_rx) = mpsc::channel::<PsramBuffer>();
    let (audio_return_tx, audio_return_rx) = mpsc::channel::<PsramBuffer>();
    let (command_tx, command_rx) = mpsc::sync_channel::<LinkCommand>(COMMAND_CHANNEL_DEPTH);

    let link_handle = thread::Builder::new()
        .stack_size(LINK_THREAD_STACK)
        .spawn(move || {
            let mut transport = transport;
            let result = link_run(
                &mut transport,
                sector_tx,
                &command_rx,
                &return_rx,
                &audio_return_tx,
            );
            (transport, result)
        })
        .expect("spawn link thread");

    let decode_result = decode_run(
        &sector_rx,
        &command_tx,
        &return_tx,
        &audio_return_rx,
        seek_at_start,
    );
    drop(command_tx);
    drop(return_tx);
    drop(sector_rx);

    let (transport, link_result) = link_handle.join().expect("link thread panicked");
    let result = match (link_result, decode_result) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
        (Ok(link), Ok(decode)) => Ok(VideoPlaybackReport {
            vob_files: link.vob_files,
            frames: link.frames,
            dropped_frames: link.dropped_frames,
            private_packets: decode.private_packets,
            audio_frames: link.audio_frames,
        }),
    };
    (transport, result)
}

/// Link task: probes the drive, reads the VOB set ahead of the decoder, and
/// transmits decoded video and LPCM under receiver credit.
fn link_run(
    transport: &mut RemoteMmcTransportV2<UsbCdc>,
    sector_tx: SyncSender<SectorBatch>,
    command_rx: &Receiver<LinkCommand>,
    return_rx: &Receiver<PsramBuffer>,
    audio_return_tx: &Sender<PsramBuffer>,
) -> Result<LinkReport, SessionFailure> {
    set_task_priority(LINK_TASK_PRIORITY);
    let mut free = Vec::with_capacity(SECTOR_BUFFER_COUNT);
    for _ in 0..SECTOR_BUFFER_COUNT {
        free.push(PsramBuffer::try_allocate(VOB_READ_BYTES).map_err(|error| {
            SessionFailure::Media(format!("sector buffer allocation failed: {error}"))
        })?);
    }

    let start = transport.start;
    let drive = DvdMmcDevice::probe(&mut *transport)
        .map_err(|error| device_failure("drive probe", error))?;
    let mut udf = UdfReader::mount(drive).map_err(|error| udf_failure("UDF mount", error))?;
    for required in ["VIDEO_TS.IFO", "VTS_01_0.IFO"] {
        let file = udf.find(&["VIDEO_TS", required]).map_err(|error| {
            udf_failure(&format!("required DVD metadata {required} lookup"), error)
        })?;
        if file.is_directory() {
            return Err(format!("required DVD metadata {required} is a directory").into());
        }
    }
    let vobs = find_first_title_vobs(&mut udf)?;

    let mut report = LinkReport {
        vob_files: u8::try_from(vobs.iter().flatten().count()).unwrap_or(u8::MAX),
        ..LinkReport::default()
    };
    let mut reader = VobReader::starting_at(&vobs, start);
    let mut av = AvState::default();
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
                let transport: &mut RemoteMmcTransportV2<UsbCdc> = udf.device_mut().transport_mut();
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
fn send_frame_without_starving_audio(
    transport: &mut RemoteMmcTransportV2<UsbCdc>,
    frame: FrameToSend,
    command_rx: &Receiver<LinkCommand>,
    deferred: &mut VecDeque<LinkCommand>,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
) -> Result<(), SessionFailure> {
    let wait_started = Instant::now();
    while transport.video_credit == 0 {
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
        if let Some(index) = deferred
            .iter()
            .take(barrier)
            .position(|command| matches!(command, LinkCommand::Audio(_)))
        {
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
            .position(|command| matches!(command, LinkCommand::Audio(_)))
            .unwrap_or(0)
    };
    deferred.remove(selected)
}

/// Reads VOB batches into the sector channel until it is full, no free buffer
/// remains, or the set is exhausted. Dropping `sector_tx` on exhaustion tells
/// the decoder no more sectors are coming.
#[allow(clippy::too_many_arguments)]
fn top_up_reads(
    udf: &mut LinkUdf<'_>,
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
fn set_task_priority(priority: u32) {
    // SAFETY: sets only the calling task's FreeRTOS priority; a null handle
    // denotes the current task.
    unsafe {
        esp_idf_svc::sys::vTaskPrioritySet(core::ptr::null_mut(), priority);
    }
}

#[allow(clippy::too_many_arguments)]
fn read_batch(
    udf: &mut LinkUdf<'_>,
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
    let transport = udf.device_mut().transport_mut();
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
        (completion.residual != 0).then(|| MmcDeviceError::<RemoteError>::ShortTransfer {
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
        buffer,
        len,
        gap: false,
    })
}

fn command_can_run_without_input(
    transport: &RemoteMmcTransportV2<UsbCdc>,
    command: &LinkCommand,
) -> bool {
    match command {
        LinkCommand::NewFormat(_) => true,
        LinkCommand::Audio(audio) => u32::try_from(audio.len / BYTES_PER_SAMPLE_FRAME)
            .is_ok_and(|frames| transport.audio_credit >= frames),
        LinkCommand::Frame(_) => transport.video_credit != 0,
    }
}

fn handle_command(
    transport: &mut RemoteMmcTransportV2<UsbCdc>,
    command: LinkCommand,
    av: &mut AvState,
    report: &mut LinkReport,
    audio_return_tx: &Sender<PsramBuffer>,
) -> Result<(), SessionFailure> {
    match command {
        LinkCommand::NewFormat(format) => {
            let epoch = transport.next_av_epoch()?;
            transport.configure_audio(AudioConfig {
                epoch,
                sample_rate: AUDIO_SAMPLE_RATE,
                channels: 2,
                format: SampleFormat::Signed16LittleEndian,
            })?;
            transport.configure_video(video_config(epoch, format)?)?;
            av.epoch = epoch;
            log::info!(
                "playback_proxy video_config epoch={epoch} width={} height={} fps={}/{} audio=dvd-lpcm-48k-stereo-s16le",
                format.layout.visible_width,
                format.layout.visible_height,
                format.frame_rate.numerator,
                format.frame_rate.denominator
            );
        }
        LinkCommand::Audio(audio) => {
            #[cfg(feature = "playback-profile")]
            let started = crate::cycles::cycle_count();
            let frames = send_lpcm_audio(transport, &audio)?;
            #[cfg(feature = "playback-profile")]
            AUDIO_TRANSMIT_CYCLES
                .fetch_add(crate::cycles::elapsed_since(started), Ordering::Relaxed);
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
            let started = crate::cycles::cycle_count();
            transport.send_video(metadata, frame.layout, frame.pooled.as_ref())?;
            #[cfg(feature = "playback-profile")]
            VIDEO_TRANSMIT_CYCLES
                .fetch_add(crate::cycles::elapsed_since(started), Ordering::Relaxed);
            report.frames = report.frames.saturating_add(1);
            let processed_frames = report.frames.saturating_add(report.dropped_frames);
            if processed_frames.is_multiple_of(300) {
                log::info!(
                    "playback_proxy progress frames={} dropped_frames={} audio_frames={} \
                     credit_wait_ms={} usb_stall_ms={}",
                    report.frames,
                    report.dropped_frames,
                    report.audio_frames,
                    report.video_credit_wait_ms,
                    UsbCdc::stall_millis()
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
) -> Result<DecodeReport, SessionFailure> {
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
    let mut lpcm = LpcmDecodeState::new(audio_return_rx);
    let mut decoded_frames = 0_u64;
    let mut faults = VecDeque::<Instant>::new();
    // Video bytes before the next sequence header are dropped after a seek
    // or a resync: the decoder must start on a sequence, not mid-GOP.
    let mut seek_sequence_header = seek_at_start;
    let mut skipped_video_bytes = 0_u64;

    loop {
        let Ok(batch) = sector_rx.recv() else {
            break;
        };
        let significant = batch.len.min(batch.buffer.as_ref().len());
        let outcome: Result<(), SessionFailure> = if batch.gap {
            Err(SessionFailure::Stream("read gap".into()))
        } else {
            (|| {
                let bytes = &batch.buffer.as_ref()[..significant];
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
                            lpcm.push_packet(
                                payload,
                                pts_90khz,
                                current_format.is_some(),
                                command_tx,
                            )?;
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
                Ok(())
            })()
        };
        let _ = return_tx.send(batch.buffer);
        match outcome {
            Ok(()) => {}
            Err(SessionFailure::Stream(reason)) => resync_pipeline(
                &reason,
                &mut faults,
                &mut decoder,
                &mut parser,
                &mut timestamps,
                &mut timeline,
                &mut current_format,
                &mut selected_video_stream,
                &mut lpcm,
            )
            .map(|()| seek_sequence_header = true)?,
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
    Ok(report)
}

/// Waits for the link task to recycle a pooled frame buffer, yielding rather
/// than sleeping so the 100 Hz tick does not stall the common case, and failing
/// only if the transmit side stalls far past the frame budget.
fn wait_for_frame(waits: &mut u32, layout: FrameLayout) -> Result<(), SessionFailure> {
    #[cfg(feature = "playback-profile")]
    let started = crate::cycles::cycle_count();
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
    FRAME_BUFFER_WAIT_CYCLES.fetch_add(crate::cycles::elapsed_since(started), Ordering::Relaxed);
    Ok(())
}

fn emit_frame(
    event: VideoEvent<PooledFrame<PsramBuffer>>,
    command_tx: &SyncSender<LinkCommand>,
    timeline: &mut VideoTimeline,
    timestamps: &mut VideoPtsAssociator<PTS_ASSOCIATION_CAPACITY>,
    current_format: &mut Option<VideoFormat>,
    lpcm: &mut LpcmDecodeState<'_>,
) -> Result<(), SessionFailure> {
    match event {
        VideoEvent::FormatChanged(format) => {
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
            let data_len = visible_frame_bytes(frame.layout)
                .map_err(|error| format!("video layout failed: {error}"))?;
            let picture_flags = picture_flags(&frame);
            send_command(
                command_tx,
                LinkCommand::Frame(FrameToSend {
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
        LinkCommand::Audio(_) => Some(&AUDIO_COMMAND_WAIT_CYCLES),
        LinkCommand::Frame(_) => Some(&VIDEO_COMMAND_WAIT_CYCLES),
        LinkCommand::NewFormat(_) => None,
    };
    #[cfg(feature = "playback-profile")]
    let started = crate::cycles::cycle_count();
    let result = command_tx
        .send(command)
        .map_err(|_| SessionFailure::Media("link transmitter closed".into()));
    #[cfg(feature = "playback-profile")]
    if let Some(counter) = wait_counter {
        counter.fetch_add(crate::cycles::elapsed_since(started), Ordering::Relaxed);
    }
    result
}

fn find_first_title_vobs<D>(udf: &mut UdfReader<D>) -> Result<[Option<UdfFile>; 9], SessionFailure>
where
    D: dvd_p4_media_io::BlockDevice<Error = MmcDeviceError<RemoteError>>,
{
    let mut vobs = [None; 9];
    let mut found_gap = false;
    for (slot, part) in vobs.iter_mut().zip(1_u8..=9) {
        let name = format!("VTS_01_{part}.VOB");
        match udf.find(&["VIDEO_TS", name.as_str()]) {
            Ok(file) => {
                if found_gap {
                    return Err(format!("noncontiguous first-title VOB set at {name}").into());
                }
                if file.is_directory() {
                    return Err(format!("first-title VOB {name} is a directory").into());
                }
                *slot = Some(file);
            }
            Err(UdfError::NotFound) => found_gap = true,
            Err(error) => {
                return Err(udf_failure(
                    &format!("first-title VOB {name} lookup"),
                    error,
                ));
            }
        }
    }
    if vobs[0].is_none() {
        return Err(SessionFailure::Media(
            "first-title VOB set is absent".into(),
        ));
    }
    Ok(vobs)
}

fn send_lpcm_audio(
    transport: &mut RemoteMmcTransportV2<UsbCdc>,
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
        let frames = (total_frames - sent_frames).min(AUDIO_WIRE_MAX_FRAMES);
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
        sent_frames += frames;
    }

    u64::try_from(total_frames)
        .map_err(|_| SessionFailure::Media("DVD LPCM frame count overflow".into()))
}

fn video_config(epoch: u32, format: VideoFormat) -> Result<VideoConfig, String> {
    if format.sequence_display.is_some_and(|display| {
        display.colour_description.is_some_and(|description| {
            !matches!(
                description.matrix_coefficients,
                MatrixCoefficients::Unspecified
                    | MatrixCoefficients::Bt470SystemsBg
                    | MatrixCoefficients::Smpte170M
            )
        })
    }) {
        return Err("video declares a non-BT.601 colour matrix".into());
    }
    let (display_aspect_num, display_aspect_den) = match format.aspect_ratio {
        AspectRatio::Square => (format.layout.visible_width, format.layout.visible_height),
        AspectRatio::Ratio4By3 => (4, 3),
        AspectRatio::Ratio16By9 => (16, 9),
        AspectRatio::Ratio221By1 => (221, 100),
    };
    Ok(VideoConfig {
        epoch,
        width: format.layout.visible_width,
        height: format.layout.visible_height,
        pixel_format: PixelFormat::Yuv420Planar,
        range: VideoRange::Limited,
        matrix: ColourMatrix::Bt601,
        frame_rate_num: format.frame_rate.numerator,
        frame_rate_den: format.frame_rate.denominator,
        display_aspect_num,
        display_aspect_den,
    })
}

fn picture_flags<B>(frame: &DecodedFrame<B>) -> u16 {
    let flags = frame.syntax.first_picture().coding.flags;
    let mut result = 0;
    if flags.top_field_first() {
        result |= VideoFrame::TOP_FIELD_FIRST;
    }
    if flags.repeat_first_field() {
        result |= VideoFrame::REPEAT_FIRST_FIELD;
    }
    if flags.progressive_frame() {
        result |= VideoFrame::PROGRESSIVE_FRAME;
    }
    result
}

#[cfg(feature = "playback-profile")]
fn log_decode_profile(profiler: &PlaybackProfiler, frames: u64) {
    const WINDOW_FRAMES: u32 = 30;
    const CYCLES_PER_MICROSECOND: u32 = 400;
    let counters = profiler.drain();
    let density = profiler.drain_non_intra_density();
    let video_wait = VIDEO_COMMAND_WAIT_CYCLES.swap(0, Ordering::Relaxed);
    let audio_wait = AUDIO_COMMAND_WAIT_CYCLES.swap(0, Ordering::Relaxed);
    let frame_wait = FRAME_BUFFER_WAIT_CYCLES.swap(0, Ordering::Relaxed);
    let video_transmit = VIDEO_TRANSMIT_CYCLES.swap(0, Ordering::Relaxed);
    let audio_transmit = AUDIO_TRANSMIT_CYCLES.swap(0, Ordering::Relaxed);
    let video_credit_wait = VIDEO_CREDIT_WAIT_CYCLES.swap(0, Ordering::Relaxed);
    let audio_credit_wait = AUDIO_CREDIT_WAIT_CYCLES.swap(0, Ordering::Relaxed);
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
        video_wait / CYCLES_PER_MICROSECOND / WINDOW_FRAMES,
        audio_wait / CYCLES_PER_MICROSECOND / WINDOW_FRAMES,
        frame_wait / CYCLES_PER_MICROSECOND / WINDOW_FRAMES,
    );
    log::info!(
        "playback_profile link_us video_transmit={} video_credit={} audio_transmit={} audio_credit={}",
        video_transmit / CYCLES_PER_MICROSECOND / WINDOW_FRAMES,
        video_credit_wait / CYCLES_PER_MICROSECOND / WINDOW_FRAMES,
        audio_transmit / CYCLES_PER_MICROSECOND / WINDOW_FRAMES,
        audio_credit_wait / CYCLES_PER_MICROSECOND / WINDOW_FRAMES,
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

#[derive(Debug)]
enum RemoteError {
    Io(io::Error),
    Protocol(ProtocolError),
    MmcWire(MmcWireError),
    InvalidState(&'static str),
    Host { code: ErrorCode, diagnostic: String },
}

impl fmt::Display for RemoteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "P4 link I/O failed: {error}"),
            Self::Protocol(error) => write!(formatter, "invalid host frame: {error:?}"),
            Self::MmcWire(error) => write!(formatter, "invalid host MMC payload: {error:?}"),
            Self::InvalidState(message) => write!(formatter, "host protocol violation: {message}"),
            Self::Host { code, diagnostic } => {
                write!(formatter, "host error ({code:?}): {diagnostic}")
            }
        }
    }
}

impl std::error::Error for RemoteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Protocol(_) | Self::MmcWire(_) | Self::InvalidState(_) | Self::Host { .. } => {
                None
            }
        }
    }
}

impl From<io::Error> for RemoteError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ProtocolError> for RemoteError {
    fn from(error: ProtocolError) -> Self {
        Self::Protocol(error)
    }
}

impl From<MmcWireError> for RemoteError {
    fn from(error: MmcWireError) -> Self {
        Self::MmcWire(error)
    }
}

struct RemoteMmcTransportV2<L> {
    link: L,
    next_mmc_id: u32,
    next_audio_id: u32,
    next_video_id: u32,
    last_clock: Option<Clock>,
    audio_credit: u32,
    video_credit: u32,
    audio_epoch: Option<u32>,
    video_epoch: Option<u32>,
    /// Where the host asked playback to start.
    start: StartPosition,
}

impl<L: Read + Write> RemoteMmcTransportV2<L> {
    const fn new(link: L) -> Self {
        Self {
            link,
            next_mmc_id: 1,
            next_audio_id: 1,
            next_video_id: 1,
            last_clock: None,
            audio_credit: 0,
            video_credit: 0,
            audio_epoch: None,
            video_epoch: None,
            start: StartPosition::BEGINNING,
        }
    }

    fn handshake(&mut self) -> Result<(), RemoteError> {
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::Hello,
                flags: FLAG_END,
                id: 0,
                payload_len: u32::try_from(Capabilities::LEN)
                    .map_err(|_| RemoteError::InvalidState("capability length overflow"))?,
            },
            &Capabilities::M3.encode(),
        )?;
        let capabilities = read_frame(&mut self.link)?;
        if capabilities.header.kind == FrameKind::Error {
            return Err(remote_host_error(&capabilities.payload)?);
        }
        if capabilities.header.kind != FrameKind::Capabilities
            || capabilities.header.flags != FLAG_END
            || capabilities.header.id != 0
        {
            return Err(RemoteError::InvalidState("expected CAPABILITIES"));
        }
        let capabilities = Capabilities::decode(&capabilities.payload)?;
        if capabilities.features & dvd_p4_companion_protocol::features::M3
            != dvd_p4_companion_protocol::features::M3
            || capabilities.max_frame_payload < MAX_FRAME_PAYLOAD
            || capabilities.max_mmc_transfer < MAX_MMC_TRANSFER
        {
            return Err(RemoteError::InvalidState("host limits do not support M3"));
        }
        self.start = capabilities.start;
        Ok(())
    }

    fn allocate_mmc_id(&mut self) -> u32 {
        allocate_id(&mut self.next_mmc_id)
    }

    fn begin_mmc(&mut self, request: MmcRequest, data: &[u8]) -> Result<u32, RemoteError> {
        if usize::try_from(request.transfer_len).ok() != Some(data.len())
            || request.transfer_len > MAX_MMC_TRANSFER
            || ((request.direction == DataDirection::None) != data.is_empty())
        {
            return Err(RemoteError::InvalidState("invalid local MMC request"));
        }
        let id = self.allocate_mmc_id();
        let payload = WireMmcRequest { lun: 0, request }.encode();
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::MmcRequest,
                flags: FLAG_END,
                id,
                payload_len: u32::try_from(payload.len())
                    .map_err(|_| RemoteError::InvalidState("request payload overflow"))?,
            },
            &payload,
        )?;
        if request.direction == DataDirection::ToDrive {
            send_data(&mut self.link, id, data)?;
        }
        Ok(id)
    }

    fn finish_mmc(
        &mut self,
        id: u32,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, RemoteError> {
        let mut received = 0_usize;
        let mut saw_data_end = false;
        loop {
            let frame = read_frame(&mut self.link)?;
            if self.accept_async(&frame)? {
                continue;
            }
            if frame.header.kind == FrameKind::Error {
                return Err(remote_host_error(&frame.payload)?);
            }
            if frame.header.id != id {
                return Err(RemoteError::InvalidState("response identifier mismatch"));
            }
            match frame.header.kind {
                FrameKind::MmcData if request.direction == DataDirection::FromDrive => {
                    if saw_data_end {
                        return Err(RemoteError::InvalidState("MMC data arrived after END"));
                    }
                    let chunk = decode_mmc_data(&frame.payload)?;
                    if usize::try_from(chunk.offset).ok() != Some(received) {
                        return Err(RemoteError::InvalidState(
                            "MMC data offset is not contiguous",
                        ));
                    }
                    if chunk.data.is_empty() || chunk.data.len() > data.len() - received {
                        return Err(RemoteError::InvalidState("invalid MMC data chunk length"));
                    }
                    let next = received + chunk.data.len();
                    data[received..next].copy_from_slice(chunk.data);
                    received = next;
                    saw_data_end = frame.header.flags == FLAG_END;
                }
                FrameKind::MmcComplete => {
                    if frame.header.flags != FLAG_END {
                        return Err(RemoteError::InvalidState("MMC completion must set END"));
                    }
                    let completion = decode_mmc_completion(&frame.payload)?;
                    if completion.residual > request.transfer_len {
                        return Err(RemoteError::InvalidState(
                            "completion residual exceeds request",
                        ));
                    }
                    let valid_len = usize::try_from(request.transfer_len - completion.residual)
                        .map_err(|_| {
                            RemoteError::InvalidState("valid length does not fit target")
                        })?;
                    if request.direction == DataDirection::FromDrive
                        && (received != valid_len || (received != 0 && !saw_data_end))
                    {
                        return Err(RemoteError::InvalidState(
                            "MMC data length disagrees with completion",
                        ));
                    }
                    if request.direction != DataDirection::FromDrive && received != 0 {
                        return Err(RemoteError::InvalidState("unexpected response data"));
                    }
                    return Ok(completion);
                }
                _ => return Err(RemoteError::InvalidState("unexpected response frame")),
            }
        }
    }

    fn next_av_epoch(&self) -> Result<u32, RemoteError> {
        self.audio_epoch
            .into_iter()
            .chain(self.video_epoch)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(RemoteError::InvalidState("A/V epoch overflow"))
    }

    fn configure_audio(&mut self, config: AudioConfig) -> Result<(), RemoteError> {
        if self.audio_epoch.is_some_and(|epoch| config.epoch <= epoch) {
            return Err(RemoteError::InvalidState("audio epoch did not advance"));
        }
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::AudioConfig,
                flags: FLAG_END,
                id: 0,
                payload_len: AudioConfig::LEN as u32,
            },
            &config.encode(),
        )?;
        self.audio_epoch = Some(config.epoch);
        self.audio_credit = 0;
        self.next_audio_id = 1;
        self.last_clock = None;
        Ok(())
    }

    fn send_audio(
        &mut self,
        pts_90khz: u64,
        first_sample: u64,
        samples_le: &[u8],
    ) -> Result<(), RemoteError> {
        let epoch = self
            .audio_epoch
            .ok_or(RemoteError::InvalidState("audio data before configuration"))?;
        let frames = u32::try_from(samples_le.len() / 4)
            .map_err(|_| RemoteError::InvalidState("audio packet is too large"))?;
        if !samples_le.len().is_multiple_of(4) || frames == 0 {
            return Err(RemoteError::InvalidState("invalid stereo audio byte count"));
        }
        #[cfg(feature = "playback-profile")]
        let credit_started = crate::cycles::cycle_count();
        self.wait_for_credit(CreditStream::Audio, frames)?;
        #[cfg(feature = "playback-profile")]
        AUDIO_CREDIT_WAIT_CYCLES.fetch_add(
            crate::cycles::elapsed_since(credit_started),
            Ordering::Relaxed,
        );
        let mut payload = vec![0; MAX_FRAME_PAYLOAD as usize];
        let length = encode_audio_data(
            epoch,
            pts_90khz,
            first_sample,
            frames,
            samples_le,
            &mut payload,
        )?;
        let id = allocate_id(&mut self.next_audio_id);
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::AudioData,
                flags: FLAG_END,
                id,
                payload_len: u32::try_from(length)
                    .map_err(|_| RemoteError::InvalidState("audio payload overflow"))?,
            },
            &payload[..length],
        )?;
        self.audio_credit -= frames;
        Ok(())
    }

    fn configure_video(&mut self, config: VideoConfig) -> Result<(), RemoteError> {
        if self.video_epoch.is_some_and(|epoch| config.epoch <= epoch) {
            return Err(RemoteError::InvalidState("video epoch did not advance"));
        }
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::VideoConfig,
                flags: FLAG_END,
                id: 0,
                payload_len: VideoConfig::LEN as u32,
            },
            &config.encode(),
        )?;
        self.video_epoch = Some(config.epoch);
        self.video_credit = 0;
        self.next_video_id = 1;
        Ok(())
    }

    fn send_video(
        &mut self,
        metadata: VideoFrame,
        layout: FrameLayout,
        storage: &[u8],
    ) -> Result<(), RemoteError> {
        if self.video_epoch != Some(metadata.epoch) {
            return Err(RemoteError::InvalidState("video frame epoch mismatch"));
        }
        let expected = visible_frame_bytes(layout)?;
        if metadata.data_len != expected || storage.len() < layout.allocation_len() {
            return Err(RemoteError::InvalidState("video frame layout mismatch"));
        }
        #[cfg(feature = "playback-profile")]
        let credit_started = crate::cycles::cycle_count();
        self.wait_for_credit(CreditStream::Video, 1)?;
        #[cfg(feature = "playback-profile")]
        VIDEO_CREDIT_WAIT_CYCLES.fetch_add(
            crate::cycles::elapsed_since(credit_started),
            Ordering::Relaxed,
        );
        let id = allocate_id(&mut self.next_video_id);
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::VideoFrame,
                flags: 0,
                id,
                payload_len: VideoFrame::LEN as u32,
            },
            &metadata.encode(),
        )?;
        send_visible_frame(&mut self.link, id, layout, storage, expected)?;
        self.video_credit -= 1;
        Ok(())
    }

    fn wait_for_credit(&mut self, stream: CreditStream, required: u32) -> Result<(), RemoteError> {
        loop {
            let available = match stream {
                CreditStream::Audio => self.audio_credit,
                CreditStream::Video => self.video_credit,
            };
            if available >= required {
                return Ok(());
            }
            self.receive_async()?;
        }
    }

    fn receive_async(&mut self) -> Result<(), RemoteError> {
        let frame = read_frame(&mut self.link)?;
        if self.accept_async(&frame)? {
            return Ok(());
        }
        if frame.header.kind == FrameKind::Error {
            return Err(remote_host_error(&frame.payload)?);
        }
        Err(RemoteError::InvalidState(
            "unexpected host frame while awaiting credit",
        ))
    }

    fn finish(&mut self) -> Result<(), RemoteError> {
        let payload = EndStream {
            epoch: self.audio_epoch.or(self.video_epoch).unwrap_or(0),
            reason: EndReason::Complete,
        }
        .encode();
        write_frame(
            &mut self.link,
            FrameHeader {
                kind: FrameKind::EndStream,
                flags: FLAG_END,
                id: 0,
                payload_len: u32::try_from(payload.len())
                    .map_err(|_| RemoteError::InvalidState("end payload overflow"))?,
            },
            &payload,
        )
    }

    fn accept_async(&mut self, frame: &IncomingFrame) -> Result<bool, RemoteError> {
        match frame.header.kind {
            FrameKind::Credit if frame.header.flags == FLAG_END && frame.header.id == 0 => {
                let credit = Credit::decode(&frame.payload)?;
                match credit.stream {
                    CreditStream::Audio => {
                        if !is_current_epoch(
                            self.audio_epoch,
                            credit.epoch,
                            "audio credit epoch mismatch",
                        )? {
                            return Ok(true);
                        }
                        self.audio_credit = self
                            .audio_credit
                            .checked_add(credit.units)
                            .ok_or(RemoteError::InvalidState("audio credit overflow"))?;
                    }
                    CreditStream::Video => {
                        if !is_current_epoch(
                            self.video_epoch,
                            credit.epoch,
                            "video credit epoch mismatch",
                        )? {
                            return Ok(true);
                        }
                        self.video_credit = self
                            .video_credit
                            .checked_add(credit.units)
                            .ok_or(RemoteError::InvalidState("video credit overflow"))?;
                    }
                }
                Ok(true)
            }
            FrameKind::Clock if frame.header.flags == FLAG_END && frame.header.id == 0 => {
                let clock = Clock::decode(&frame.payload)?;
                if !is_current_epoch(self.audio_epoch, clock.epoch, "clock epoch mismatch")? {
                    return Ok(true);
                }
                if self.last_clock.is_none_or(|previous| {
                    let interval = u64::from(clock.sample_rate).saturating_mul(5);
                    previous.rendered_frames / interval != clock.rendered_frames / interval
                }) {
                    log::info!(
                        "playback_proxy audio_clock rendered_frames={} queued_frames={} underruns={}",
                        clock.rendered_frames,
                        clock.queued_frames,
                        clock.underruns
                    );
                }
                self.last_clock = Some(clock);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

impl<L: Read + Write> MmcTransport for RemoteMmcTransportV2<L> {
    type Error = RemoteError;

    fn execute(
        &mut self,
        request: MmcRequest,
        data: &mut [u8],
    ) -> Result<MmcCompletion, Self::Error> {
        let id = self.begin_mmc(request, data)?;
        self.finish_mmc(id, request, data)
    }
}

fn allocate_id(next: &mut u32) -> u32 {
    let id = *next;
    *next = next.wrapping_add(1);
    if *next == 0 {
        *next = 1;
    }
    id
}

fn visible_frame_bytes(layout: FrameLayout) -> Result<u32, RemoteError> {
    u32::from(layout.visible_width)
        .checked_mul(u32::from(layout.visible_height))
        .and_then(|luma| {
            u32::from(layout.visible_chroma_width())
                .checked_mul(u32::from(layout.visible_chroma_height()))
                .and_then(|chroma| luma.checked_add(chroma.checked_mul(2)?))
        })
        .ok_or(RemoteError::InvalidState("visible frame length overflow"))
}

fn send_visible_frame(
    link: &mut impl Write,
    id: u32,
    layout: FrameLayout,
    storage: &[u8],
    total: u32,
) -> Result<(), RemoteError> {
    if visible_frame_is_contiguous(layout, total) {
        let length = usize::try_from(total)
            .map_err(|_| RemoteError::InvalidState("visible frame length does not fit target"))?;
        let visible = storage
            .get(..length)
            .ok_or(RemoteError::InvalidState("visible frame exceeds storage"))?;
        let mut sent = 0_u32;
        for chunk in visible.chunks(MAX_MMC_DATA_BYTES) {
            send_contiguous_video_chunk(link, id, chunk, &mut sent, total)?;
        }
        return Ok(());
    }

    let planes = [
        (
            0,
            layout.y_stride,
            usize::from(layout.visible_width),
            usize::from(layout.visible_height),
        ),
        (
            layout.cb_offset,
            layout.chroma_stride,
            usize::from(layout.visible_chroma_width()),
            usize::from(layout.visible_chroma_height()),
        ),
        (
            layout.cr_offset,
            layout.chroma_stride,
            usize::from(layout.visible_chroma_width()),
            usize::from(layout.visible_chroma_height()),
        ),
    ];
    let mut payload = vec![0; MAX_FRAME_PAYLOAD as usize];
    let mut used = 0_usize;
    let mut sent = 0_u32;
    for (plane_offset, stride, width, height) in planes {
        for row in 0..height {
            let start = plane_offset
                .checked_add(
                    row.checked_mul(stride)
                        .ok_or(RemoteError::InvalidState("video row offset overflow"))?,
                )
                .ok_or(RemoteError::InvalidState("video row offset overflow"))?;
            let end = start
                .checked_add(width)
                .ok_or(RemoteError::InvalidState("video row length overflow"))?;
            let mut source = storage
                .get(start..end)
                .ok_or(RemoteError::InvalidState("video row outside frame storage"))?;
            while !source.is_empty() {
                let take = source.len().min(MAX_MMC_DATA_BYTES - used);
                payload[4 + used..4 + used + take].copy_from_slice(&source[..take]);
                used += take;
                source = &source[take..];
                if used == MAX_MMC_DATA_BYTES {
                    send_video_chunk(link, id, &mut payload, used, &mut sent, total)?;
                    used = 0;
                }
            }
        }
    }
    if used != 0 {
        send_video_chunk(link, id, &mut payload, used, &mut sent, total)?;
    }
    if sent != total {
        return Err(RemoteError::InvalidState(
            "packed video length disagrees with metadata",
        ));
    }
    Ok(())
}

fn visible_frame_is_contiguous(layout: FrameLayout, total: u32) -> bool {
    let width = usize::from(layout.visible_width);
    let height = usize::from(layout.visible_height);
    let chroma_width = usize::from(layout.visible_chroma_width());
    let chroma_height = usize::from(layout.visible_chroma_height());
    let y_len = width.checked_mul(height);
    let chroma_len = chroma_width.checked_mul(chroma_height);
    layout.visible_width == layout.coded_width
        && layout.visible_height == layout.coded_height
        && layout.y_stride == width
        && layout.chroma_stride == chroma_width
        && y_len == Some(layout.cb_offset)
        && y_len
            .zip(chroma_len)
            .and_then(|(y, chroma)| y.checked_add(chroma))
            == Some(layout.cr_offset)
        && usize::try_from(total).ok() == Some(layout.allocation_len())
}

fn send_contiguous_video_chunk(
    link: &mut impl Write,
    id: u32,
    data: &[u8],
    sent: &mut u32,
    total: u32,
) -> Result<(), RemoteError> {
    let data_len = u32::try_from(data.len())
        .map_err(|_| RemoteError::InvalidState("video chunk length overflow"))?;
    let next = sent
        .checked_add(data_len)
        .ok_or(RemoteError::InvalidState("video data offset overflow"))?;
    if next > total {
        return Err(RemoteError::InvalidState("video data exceeds metadata"));
    }
    let payload_len = data_len
        .checked_add(4)
        .ok_or(RemoteError::InvalidState("video payload length overflow"))?;
    let header = FrameHeader {
        kind: FrameKind::VideoData,
        flags: if next == total { FLAG_END } else { 0 },
        id,
        payload_len,
    };
    let mut prefix = [0_u8; HEADER_LEN + 4];
    prefix[..HEADER_LEN].copy_from_slice(&header.encode());
    prefix[HEADER_LEN..].copy_from_slice(&sent.to_le_bytes());
    link.write_all(&prefix)?;
    link.write_all(data)?;
    link.flush()?;
    *sent = next;
    Ok(())
}

fn send_video_chunk(
    link: &mut impl Write,
    id: u32,
    payload: &mut [u8],
    data_len: usize,
    sent: &mut u32,
    total: u32,
) -> Result<(), RemoteError> {
    payload[..4].copy_from_slice(&sent.to_le_bytes());
    let data_len = u32::try_from(data_len)
        .map_err(|_| RemoteError::InvalidState("video chunk length overflow"))?;
    let next = sent
        .checked_add(data_len)
        .ok_or(RemoteError::InvalidState("video data offset overflow"))?;
    if next > total {
        return Err(RemoteError::InvalidState("video data exceeds metadata"));
    }
    let payload_len = usize::try_from(data_len)
        .ok()
        .and_then(|length| length.checked_add(4))
        .ok_or(RemoteError::InvalidState("video payload length overflow"))?;
    write_frame(
        link,
        FrameHeader {
            kind: FrameKind::VideoData,
            flags: if next == total { FLAG_END } else { 0 },
            id,
            payload_len: u32::try_from(payload_len)
                .map_err(|_| RemoteError::InvalidState("video payload length overflow"))?,
        },
        &payload[..payload_len],
    )?;
    *sent = next;
    Ok(())
}

struct IncomingFrame {
    header: FrameHeader,
    payload: Vec<u8>,
}

fn read_frame(link: &mut impl Read) -> Result<IncomingFrame, RemoteError> {
    let mut header_bytes = [0; HEADER_LEN];
    link.read_exact(&mut header_bytes)?;
    let header = FrameHeader::decode(&header_bytes).inspect_err(|error| {
        log::warn!("playback_proxy bad_header error={error:?} bytes={header_bytes:02x?}");
    })?;
    let payload_len = usize::try_from(header.payload_len)
        .map_err(|_| RemoteError::InvalidState("payload length does not fit target"))?;
    let mut payload = vec![0; payload_len];
    link.read_exact(&mut payload)?;
    Ok(IncomingFrame { header, payload })
}

/// FreeRTOS ticks (100 Hz) allowed for a failure report to reach the host
/// before the TX FIFO is cleared.
const FAILURE_REPORT_DRAIN_TICKS: u32 = 50;
/// Longest diagnostic sent with a failure report.
const FAILURE_REPORT_DIAGNOSTIC_BYTES: usize = 200;

/// Tells the host why the session ended so it exits at once instead of
/// waiting for frames that never come. Best effort: the link itself may be
/// what failed, and a host that already reported an error is not answered.
fn report_failure(mut link: UsbCdc, failure: &SessionFailure) {
    let code = match failure {
        SessionFailure::Link(RemoteError::Io(_) | RemoteError::Host { .. }) => return,
        SessionFailure::Link(RemoteError::Protocol(_) | RemoteError::MmcWire(_)) => {
            ErrorCode::Malformed
        }
        SessionFailure::Link(RemoteError::InvalidState(_)) => ErrorCode::InvalidState,
        SessionFailure::Media(_) | SessionFailure::Stream(_) => ErrorCode::LocalIo,
    };
    let diagnostic = failure.to_string();
    let mut end = diagnostic.len().min(FAILURE_REPORT_DIAGNOSTIC_BYTES);
    while !diagnostic.is_char_boundary(end) {
        end -= 1;
    }
    let mut payload = [0_u8; ERROR_PREFIX_LEN + FAILURE_REPORT_DIAGNOSTIC_BYTES];
    let Ok(length) = encode_error(code, &diagnostic[..end], &mut payload) else {
        return;
    };
    let Ok(payload_len) = u32::try_from(length) else {
        return;
    };
    let header = FrameHeader {
        kind: FrameKind::Error,
        flags: FLAG_END,
        id: 0,
        payload_len,
    };
    if write_frame(&mut link, header, &payload[..length]).is_ok() {
        link.drain_output(FAILURE_REPORT_DRAIN_TICKS);
    }
}

/// Whether a host message for `epoch` belongs to the current epoch (`true`),
/// was already in flight when the P4 advanced past it (`false`), or names an
/// epoch the host cannot know yet.
fn is_current_epoch(
    current: Option<u32>,
    epoch: u32,
    mismatch: &'static str,
) -> Result<bool, RemoteError> {
    match current {
        Some(current) if epoch == current => Ok(true),
        Some(current) if epoch < current => Ok(false),
        _ => Err(RemoteError::InvalidState(mismatch)),
    }
}

fn write_frame(
    link: &mut impl Write,
    header: FrameHeader,
    payload: &[u8],
) -> Result<(), RemoteError> {
    if usize::try_from(header.payload_len).ok() != Some(payload.len())
        || payload.len() > MAX_FRAME_PAYLOAD as usize
    {
        return Err(RemoteError::InvalidState("outgoing frame length mismatch"));
    }
    let header = header.encode();
    link.write_all(&header)?;
    link.write_all(payload)?;
    link.flush()?;
    Ok(())
}

fn send_data(link: &mut impl Write, id: u32, data: &[u8]) -> Result<(), RemoteError> {
    for (index, chunk) in data.chunks(MAX_MMC_DATA_BYTES).enumerate() {
        let offset = index
            .checked_mul(MAX_MMC_DATA_BYTES)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(RemoteError::InvalidState("MMC data offset overflow"))?;
        let mut payload = vec![0; chunk.len() + 4];
        let payload_len = encode_mmc_data(offset, chunk, &mut payload)
            .map_err(|_| RemoteError::InvalidState("MMC data buffer is too short"))?;
        let is_final = usize::try_from(offset)
            .ok()
            .and_then(|value| value.checked_add(chunk.len()))
            == Some(data.len());
        write_frame(
            link,
            FrameHeader {
                kind: FrameKind::MmcData,
                flags: if is_final { FLAG_END } else { 0 },
                id,
                payload_len: u32::try_from(payload_len)
                    .map_err(|_| RemoteError::InvalidState("MMC data payload overflow"))?,
            },
            &payload[..payload_len],
        )?;
    }
    Ok(())
}

fn remote_host_error(payload: &[u8]) -> Result<RemoteError, RemoteError> {
    let (code, diagnostic) = decode_error(payload)?;
    Ok(RemoteError::Host {
        code,
        diagnostic: String::from_utf8_lossy(diagnostic).into_owned(),
    })
}
