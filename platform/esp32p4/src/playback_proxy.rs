//! Version-2 P4 endpoint for the unified host companion session.

use std::{
    fmt,
    io::{self, Read, Write},
    thread,
    time::Duration,
};

use dvd_p4_companion_protocol::{
    AudioConfig, Capabilities, Clock, ColourMatrix, Credit, CreditStream, EndReason, EndStream,
    ErrorCode, FLAG_END, FrameHeader, FrameKind, HEADER_LEN, MAX_FRAME_PAYLOAD, MAX_MMC_DATA_BYTES,
    MAX_MMC_TRANSFER, MmcWireError, PixelFormat, ProtocolError, SampleFormat, VideoConfig,
    VideoFrame, VideoRange, WireMmcRequest, decode_error, decode_mmc_completion, decode_mmc_data,
    encode_audio_data, encode_mmc_data,
};
use dvd_p4_frame_pool::FramePool;
use dvd_p4_mmc::{
    DataDirection, DvdMmcDevice, MmcCompletion, MmcDeviceError, MmcRequest, MmcTransport,
};
use dvd_p4_mpeg_ps::{
    Event as PsEvent, MAX_UNIT_BYTES, ProgramStreamParser, Status as PsStatus, VideoPtsAssociator,
};
use dvd_p4_mpeg2::{
    AspectRatio, DecodeLimits, DecodeStatus, DecodedFrame, FinishProgress, FrameLayout,
    MatrixCoefficients, Mpeg2Decoder, NoopDecodeProfiler, VideoEvent, VideoFormat,
};
use dvd_p4_player_core::{PTS_HZ, PresentationError, VideoTimeline};
use dvd_p4_udf::{UdfError, UdfFile, UdfReader};

use crate::{
    idct_pie::PieQ15InverseDct,
    motion_pie::PieMotionCompensation,
    psram::PsramFrameFactory,
    quant_pie::PieInverseQuantization,
    usb_cdc::UsbCdc,
};

const FRAME_POOL_CAPACITY: usize = 4;
const PTS_ASSOCIATION_CAPACITY: usize = 16;
const AUDIO_SAMPLE_RATE: u32 = 48_000;
const SILENCE_CHUNK_FRAMES: u32 = 2_400;
const MEDIA_RETRY_INTERVAL: Duration = Duration::from_secs(2);
// One remote MMC round trip per read; matches the block adapter's chunk size so
// the host issues exactly one READ(12) per request.
const VOB_READ_SECTORS: u32 = 32;
const VOB_READ_BYTES: usize = VOB_READ_SECTORS as usize * 2_048;
const STEREO_S16LE_FRAME_BYTES: usize = 4;
static SILENT_STEREO_S16LE: [u8; SILENCE_CHUNK_FRAMES as usize * STEREO_S16LE_FRAME_BYTES] =
    [0; SILENCE_CHUNK_FRAMES as usize * STEREO_S16LE_FRAME_BYTES];

/// Installs the unified link and runs the sequential video-only integration
/// path through its version-2 MMC and A/V substreams.
///
/// A link or protocol failure ends the session generation: the firmware waits
/// for the host to drop DTR, then renegotiates from a clean input stream. A
/// media failure retries on the same session.
pub(crate) fn run() -> ! {
    let mut link = UsbCdc::install().expect("install USB-OTG TinyUSB playback link");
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
        let outcome = transport
            .handshake()
            .map_err(SessionFailure::Link)
            .and_then(|()| run_session(&mut transport));
        link = transport.into_link();
        match outcome {
            Ok(report) => break report,
            Err(error) => {
                log::warn!("playback_proxy session_lost error={error}");
                link.discard_output();
                link.wait_session_end();
            }
        }
    };
    log::info!(
        "playback_proxy V2_VIDEO_COMPLETE vob_files={} frames={} private_packets={} synthetic_audio_frames={} status=video-only",
        report.vob_files,
        report.frames,
        report.private_packets,
        report.synthetic_audio_frames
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
}

impl fmt::Display for SessionFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Link(error) => write!(formatter, "link: {error}"),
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

fn run_session<L: Read + Write>(
    transport: &mut RemoteMmcTransportV2<L>,
) -> Result<VideoPlaybackReport, SessionFailure> {
    loop {
        match play_sequential_video(transport) {
            Ok(report) => {
                transport.finish()?;
                return Ok(report);
            }
            Err(SessionFailure::Media(error)) => {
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
    private_packets: u64,
    synthetic_audio_frames: u64,
}

fn play_sequential_video<L: Read + Write>(
    transport: &mut RemoteMmcTransportV2<L>,
) -> Result<VideoPlaybackReport, SessionFailure> {
    let drive =
        DvdMmcDevice::probe(transport).map_err(|error| device_failure("drive probe", error))?;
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

    let store = FramePool::new(PsramFrameFactory, FRAME_POOL_CAPACITY);
    let mut decoder = Mpeg2Decoder::new_profiled_with_all_kernels(
        DecodeLimits::default(),
        store,
        NoopDecodeProfiler,
        PieQ15InverseDct,
        PieInverseQuantization::default(),
        PieMotionCompensation,
    );
    let mut ps_storage = vec![0; MAX_UNIT_BYTES];
    let mut parser = ProgramStreamParser::new(&mut ps_storage);
    let mut timestamps = VideoPtsAssociator::<PTS_ASSOCIATION_CAPACITY>::new();
    let mut timing = VideoTiming::default();
    let mut report = VideoPlaybackReport::default();
    let mut selected_video_stream = None;
    let mut sectors = vec![0_u8; VOB_READ_BYTES];

    for (vob_index, vob) in vobs.iter().flatten().enumerate() {
        report.vob_files = report.vob_files.saturating_add(1);
        let extent_blocks = vob.extent_blocks();
        for block in (0..extent_blocks).step_by(VOB_READ_SECTORS as usize) {
            let blocks = (extent_blocks - block).min(VOB_READ_SECTORS);
            let read = &mut sectors[..blocks as usize * 2_048];
            udf.read_file_blocks(*vob, block, read).map_err(|error| {
                udf_failure(
                    &format!("VTS_01_{}.VOB read at block {block}", vob_index + 1),
                    error,
                )
            })?;
            let file_offset = u64::from(block) * 2_048;
            let significant = usize::try_from(vob.information_length.saturating_sub(file_offset))
                .unwrap_or(usize::MAX)
                .min(read.len());
            let mut offset = 0_usize;
            while offset < significant {
                let progress = parser.push(&read[offset..significant]);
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
                        timestamps
                            .push_packet(pts_90khz, payload)
                            .map_err(|error| format!("video PTS association failed: {error:?}"))?;
                        let mut remaining = payload;
                        loop {
                            let decoded = decoder
                                .step(remaining)
                                .map_err(|error| format!("video decode failed: {error:?}"))?;
                            remaining = &remaining[decoded.consumed..];
                            match decoded.status {
                                DecodeStatus::Event(event) => handle_video_event(
                                    event,
                                    udf.device_mut().transport_mut(),
                                    &mut timestamps,
                                    &mut timing,
                                    &mut report,
                                )?,
                                DecodeStatus::NeedFrame(layout) => {
                                    return Err(format!(
                                        "video frame pool exhausted for {layout:?}"
                                    )
                                    .into());
                                }
                                DecodeStatus::NeedInput => break,
                            }
                        }
                    }
                    PsStatus::Event(PsEvent::PrivateStream1 { .. }) => {
                        report.private_packets = report.private_packets.saturating_add(1);
                    }
                    PsStatus::Event(
                        PsEvent::Pack { .. } | PsEvent::Skipped { .. } | PsEvent::End,
                    ) => {}
                    PsStatus::Error(error) => {
                        return Err(format!("program stream failed: {error:?}").into());
                    }
                }
            }
        }
    }
    parser
        .finish()
        .map_err(|error| format!("program stream finish failed: {error:?}"))?;
    loop {
        match decoder
            .finish_step()
            .map_err(|error| format!("video finish failed: {error:?}"))?
        {
            FinishProgress::Event(event) => handle_video_event(
                event,
                udf.device_mut().transport_mut(),
                &mut timestamps,
                &mut timing,
                &mut report,
            )?,
            FinishProgress::NeedFrame(layout) => {
                return Err(format!("video frame pool exhausted at EOF for {layout:?}").into());
            }
            FinishProgress::Finished => break,
        }
    }
    Ok(report)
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

#[derive(Clone, Copy, Debug, Default)]
struct VideoTiming {
    epoch: u32,
    format: Option<VideoFormat>,
    timeline: VideoTimeline,
    audio_anchor_pts: Option<u64>,
    next_audio_sample: u64,
}

fn handle_video_event<B: AsRef<[u8]>, L: Read + Write>(
    event: VideoEvent<B>,
    transport: &mut RemoteMmcTransportV2<L>,
    timestamps: &mut VideoPtsAssociator<PTS_ASSOCIATION_CAPACITY>,
    timing: &mut VideoTiming,
    report: &mut VideoPlaybackReport,
) -> Result<(), SessionFailure> {
    match event {
        VideoEvent::FormatChanged(format) => {
            timing.format = Some(format);
            start_epoch(transport, timing, "format")?;
        }
        VideoEvent::Frame(frame) => {
            if timing.epoch == 0 {
                return Err(SessionFailure::Media(
                    "decoded frame preceded video format".into(),
                ));
            }
            let picture_start = frame.syntax.first_picture().source_range.start;
            let explicit_pts = timestamps.take(picture_start);
            let duration = frame.presentation.duration;
            let timestamp = match timing.timeline.resolve(
                explicit_pts,
                duration.numerator,
                duration.denominator,
            ) {
                Ok(timestamp) => timestamp,
                Err(PresentationError::InvalidVideoPts) if explicit_pts.is_some() => {
                    start_epoch(transport, timing, "pts-discontinuity")?;
                    timing
                        .timeline
                        .resolve(explicit_pts, duration.numerator, duration.denominator)
                        .map_err(|error| {
                            format!("video timeline failed after discontinuity: {error:?}")
                        })?
                }
                Err(error) => return Err(format!("video timeline failed: {error:?}").into()),
            };
            let frame_end_pts = timestamp
                .pts_90khz
                .checked_add(u64::from(timestamp.duration_90khz))
                .ok_or_else(|| "video frame end timestamp overflow".to_owned())?;
            let queued =
                queue_silent_audio_through(transport, timing, timestamp.pts_90khz, frame_end_pts)?;
            report.synthetic_audio_frames = report.synthetic_audio_frames.saturating_add(queued);
            let metadata = VideoFrame {
                epoch: timing.epoch,
                pts_90khz: timestamp.pts_90khz,
                duration_90khz: timestamp.duration_90khz,
                data_len: visible_frame_bytes(frame.layout)
                    .map_err(|error| format!("video layout failed: {error}"))?,
                picture_flags: picture_flags(&frame),
            };
            transport.send_video(metadata, frame.layout, frame.frame.as_ref())?;
            report.frames = report.frames.saturating_add(1);
            if report.frames.is_multiple_of(30) {
                log::info!(
                    "playback_proxy progress frames={} synthetic_audio_frames={}",
                    report.frames,
                    report.synthetic_audio_frames
                );
            }
        }
        VideoEvent::StreamEnded { .. } => {}
    }
    Ok(())
}

/// Opens a new A/V epoch for the current video format: at the first format
/// and at every presentation-timestamp discontinuity, such as a cell boundary.
fn start_epoch<L: Read + Write>(
    transport: &mut RemoteMmcTransportV2<L>,
    timing: &mut VideoTiming,
    reason: &str,
) -> Result<(), SessionFailure> {
    let format = timing
        .format
        .ok_or_else(|| SessionFailure::Media("video epoch requested before format".into()))?;
    timing.epoch = transport.next_av_epoch()?;
    timing.timeline = VideoTimeline::new();
    timing.audio_anchor_pts = None;
    timing.next_audio_sample = 0;
    transport.configure_audio(AudioConfig {
        epoch: timing.epoch,
        sample_rate: AUDIO_SAMPLE_RATE,
        channels: 2,
        format: SampleFormat::Signed16LittleEndian,
    })?;
    transport.configure_video(video_config(timing.epoch, format)?)?;
    log::info!(
        "playback_proxy video_config epoch={} reason={reason} width={} height={} fps={}/{} audio=synthetic-silence-clock",
        timing.epoch,
        format.layout.visible_width,
        format.layout.visible_height,
        format.frame_rate.numerator,
        format.frame_rate.denominator
    );
    Ok(())
}

fn queue_silent_audio_through<L: Read + Write>(
    transport: &mut RemoteMmcTransportV2<L>,
    timing: &mut VideoTiming,
    frame_pts_90khz: u64,
    end_pts_90khz: u64,
) -> Result<u64, SessionFailure> {
    let anchor = *timing.audio_anchor_pts.get_or_insert(frame_pts_90khz);
    let delta = end_pts_90khz
        .checked_sub(anchor)
        .ok_or_else(|| "synthetic audio timestamp regressed".to_owned())?;
    let scaled = u128::from(delta)
        .checked_mul(u128::from(AUDIO_SAMPLE_RATE))
        .ok_or_else(|| "synthetic audio sample conversion overflow".to_owned())?;
    let target_sample = scaled
        .checked_add(u128::from(PTS_HZ - 1))
        .ok_or_else(|| "synthetic audio sample rounding overflow".to_owned())?
        / u128::from(PTS_HZ);
    let target_sample = u64::try_from(target_sample)
        .map_err(|_| "synthetic audio sample index overflow".to_owned())?;
    let first_queued_sample = timing.next_audio_sample;

    while timing.next_audio_sample < target_sample {
        let remaining = target_sample - timing.next_audio_sample;
        let frames = u32::try_from(remaining.min(u64::from(SILENCE_CHUNK_FRAMES)))
            .map_err(|_| "synthetic audio chunk length overflow".to_owned())?;
        let sample_offset_ticks = u128::from(timing.next_audio_sample)
            .checked_mul(u128::from(PTS_HZ))
            .ok_or_else(|| "synthetic audio PTS conversion overflow".to_owned())?
            / u128::from(AUDIO_SAMPLE_RATE);
        let sample_pts = anchor
            .checked_add(
                u64::try_from(sample_offset_ticks)
                    .map_err(|_| "synthetic audio PTS overflow".to_owned())?,
            )
            .ok_or_else(|| "synthetic audio PTS overflow".to_owned())?;
        let bytes = usize::try_from(frames)
            .ok()
            .and_then(|value| value.checked_mul(STEREO_S16LE_FRAME_BYTES))
            .ok_or_else(|| "synthetic audio byte count overflow".to_owned())?;
        transport.send_audio(
            sample_pts,
            timing.next_audio_sample,
            &SILENT_STEREO_S16LE[..bytes],
        )?;
        timing.next_audio_sample = timing
            .next_audio_sample
            .checked_add(u64::from(frames))
            .ok_or_else(|| "synthetic audio sample index overflow".to_owned())?;
    }

    Ok(timing.next_audio_sample - first_queued_sample)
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
        }
    }

    fn into_link(self) -> L {
        self.link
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
        Ok(())
    }

    fn allocate_mmc_id(&mut self) -> u32 {
        allocate_id(&mut self.next_mmc_id)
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
        self.wait_for_credit(CreditStream::Audio, frames)?;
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
        self.wait_for_credit(CreditStream::Video, 1)?;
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
            let frame = read_frame(&mut self.link)?;
            if self.accept_async(&frame)? {
                continue;
            }
            if frame.header.kind == FrameKind::Error {
                return Err(remote_host_error(&frame.payload)?);
            }
            return Err(RemoteError::InvalidState(
                "unexpected host frame while awaiting credit",
            ));
        }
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
                        if self.audio_epoch != Some(credit.epoch) {
                            return Err(RemoteError::InvalidState("audio credit epoch mismatch"));
                        }
                        self.audio_credit = self
                            .audio_credit
                            .checked_add(credit.units)
                            .ok_or(RemoteError::InvalidState("audio credit overflow"))?;
                    }
                    CreditStream::Video => {
                        if self.video_epoch != Some(credit.epoch) {
                            return Err(RemoteError::InvalidState("video credit epoch mismatch"));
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
                if self.audio_epoch != Some(clock.epoch) {
                    return Err(RemoteError::InvalidState("clock epoch mismatch"));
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
    link.write_all(&header.encode())?;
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
