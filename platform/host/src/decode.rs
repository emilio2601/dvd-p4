use std::{
    error::Error,
    fmt,
    io::{self, Read, Write},
    time::Instant,
};

use dvd_p4_mpeg2::{
    CodedFrameKind, CodedFrameSyntax, DecodeLimits, DecodeProfileStage, DecodeProfiler,
    DecodeStatus, DecodedFrame, FinishProgress, FrameLayout, Mpeg2Decoder, PresentationInfo,
    StreamingDecodeError, VideoEvent,
};
use dvd_p4_player_core::decode_budget::{DecodeBudgetSummary, DecodeBudgetWindow, PictureKind};

use crate::{HostFrame, HostFrameStore, io_retry::read_retrying_interrupted};

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
use crate::neon::{NeonMotionCompensation as HostMotion, NeonQ15InverseDct as HostIdct};
#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
use dvd_p4_mpeg2::{ScalarInverseDct as HostIdct, ScalarMotionCompensation as HostMotion};

/// One owned decoded picture produced by the host frame store.
pub type HostDecodedFrame = DecodedFrame<HostFrame>;
/// One ordered decoder event produced with host-owned frame handles.
pub type HostVideoEvent = VideoEvent<HostFrame>;

/// Default host input granularity. Decoder correctness does not depend on it.
pub const DEFAULT_CHUNK_BYTES: usize = 64 * 1_024;

/// Totals from one complete elementary-stream decode.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DecodeReport {
    pub frames: u64,
    pub visible_luma_pixels: u64,
    pub visible_samples: u64,
}

/// Host video decoder driven by elementary-stream payloads from a demuxer.
pub struct IncrementalVideoDecoder {
    decoder: Mpeg2Decoder<
        HostFrameStore,
        HostFrameBudgetProfiler,
        HostIdct,
        dvd_p4_mpeg2::ScalarInverseQuantization,
        HostMotion,
    >,
    report: DecodeReport,
}

impl Default for IncrementalVideoDecoder {
    fn default() -> Self {
        Self {
            decoder: Mpeg2Decoder::new_profiled_with_all_kernels(
                DecodeLimits::default(),
                HostFrameStore,
                HostFrameBudgetProfiler::default(),
                HostIdct,
                dvd_p4_mpeg2::ScalarInverseQuantization,
                HostMotion,
            ),
            report: DecodeReport::default(),
        }
    }
}

impl IncrementalVideoDecoder {
    /// Feeds one payload without resetting state at a PES or cell boundary.
    ///
    /// # Errors
    /// Returns a decoder, allocation, or consumer error.
    pub fn push(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(HostVideoEvent) -> io::Result<()>,
    ) -> Result<(), HostDecodeError> {
        push_and_emit(&mut self.decoder, bytes, &mut self.report, &mut emit)
    }

    /// Releases a container-confirmed complete initial I-picture.
    /// # Errors
    /// Returns a decoder or consumer error.
    pub fn release_intra_picture(
        &mut self,
        mut emit: impl FnMut(HostVideoEvent) -> io::Result<()>,
    ) -> Result<bool, HostDecodeError> {
        let mut consumer = Ok(());
        let released = self
            .decoder
            .release_intra_picture(|event| {
                if consumer.is_ok() {
                    consumer = record_emission(event, &mut self.report, &mut emit);
                }
            })
            .map_err(HostDecodeError::Decoder)?;
        consumer?;
        Ok(released)
    }

    /// Enables coded-frame work reports for diagnostic ISO decoding.
    pub fn enable_picture_budget(&mut self) {
        self.decoder.profiler_mut().enabled = true;
    }

    /// Drains reordered frames at the selected range's end.
    ///
    /// # Errors
    /// Returns an error for incomplete input or a failed consumer.
    pub fn finish(
        &mut self,
        mut emit: impl FnMut(HostVideoEvent) -> io::Result<()>,
    ) -> Result<(), HostDecodeError> {
        finish_and_emit(&mut self.decoder, &mut self.report, &mut emit)
    }

    /// Starts a new elementary clock segment after `finish` drained its references.
    /// Keeps cumulative decode diagnostics and the configured kernels.
    pub fn restart_segment(&mut self) {
        self.decoder.reset();
    }

    /// Prints a final partial coded-frame work window, if enabled.
    pub fn finish_picture_budget(&mut self) {
        self.decoder.profiler_mut().finish();
    }

    #[must_use]
    pub const fn report(&self) -> DecodeReport {
        self.report
    }
}

#[derive(Default)]
struct HostFrameBudgetProfiler {
    enabled: bool,
    started: Option<Instant>,
    picture_work_ns: u64,
    total_frames: u64,
    window: DecodeBudgetWindow,
}

impl HostFrameBudgetProfiler {
    fn finish(&mut self) {
        if self.enabled
            && let Some(summary) = self.window.finish()
        {
            print_picture_budget(summary, self.total_frames);
        }
    }
}

impl DecodeProfiler for HostFrameBudgetProfiler {
    fn begin(&mut self, stage: DecodeProfileStage) {
        if self.enabled && stage == DecodeProfileStage::PictureWork {
            self.started = Some(Instant::now());
        }
    }

    fn end(&mut self, stage: DecodeProfileStage) {
        if self.enabled
            && stage == DecodeProfileStage::PictureWork
            && let Some(started) = self.started.take()
        {
            self.picture_work_ns = self
                .picture_work_ns
                .saturating_add(u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
        }
    }

    fn frame_completed(&mut self, syntax: &CodedFrameSyntax, presentation: PresentationInfo) {
        if !self.enabled {
            return;
        }
        let duration = presentation.duration;
        let budget_ns = u64::try_from(
            u128::from(duration.numerator) * 1_000_000_000 / u128::from(duration.denominator),
        )
        .unwrap_or(u64::MAX);
        let kind = match syntax.kind().expect("validated coded frame") {
            CodedFrameKind::I => PictureKind::I,
            CodedFrameKind::P => PictureKind::P,
            CodedFrameKind::B => PictureKind::B,
        };
        self.total_frames += 1;
        if let Some(summary) = self.window.record(
            std::mem::take(&mut self.picture_work_ns),
            budget_ns,
            syntax.first_picture().source_range.start,
            kind,
        ) {
            print_picture_budget(summary, self.total_frames);
        }
    }

    fn stream_reset(&mut self) {
        self.started = None;
        self.picture_work_ns = 0;
        self.finish();
    }
}

fn print_picture_budget(summary: DecodeBudgetSummary, total_frames: u64) {
    println!(
        "host_picture_budget end_coded_frame={} frames={} frames_i={} frames_p={} frames_b={} \
         over={} over_i={} over_p={} over_b={} \
         work_total_us={} budget_total_us={} excess_total_us={} \
         work_p50_us={} work_p95_us={} work_max_us={} \
         excess_p50_us={} excess_p95_us={} excess_max_us={} \
         first_source_offset={} last_source_offset={} \
         work_max_source_offset={} work_max_kind={:?} \
         worst_source_offset={} worst_kind={:?}",
        total_frames,
        summary.frames,
        summary.frames_i,
        summary.frames_p,
        summary.frames_b,
        summary.over_budget,
        summary.over_i,
        summary.over_p,
        summary.over_b,
        summary.total_work_us,
        summary.total_budget_us,
        summary.total_excess_us,
        summary.median_work_us,
        summary.p95_work_us,
        summary.max_work_us,
        summary.median_excess_us,
        summary.p95_excess_us,
        summary.max_excess_us,
        summary.first_source_offset,
        summary.last_source_offset,
        summary.max_work_source_offset,
        summary.max_work_kind,
        summary.worst_source_offset,
        summary.worst_kind,
    );
}

/// Failure at a host I/O or portable decoder boundary.
#[derive(Debug)]
pub enum HostDecodeError {
    InvalidChunkSize,
    InvalidBenchmarkIterations,
    Input(io::Error),
    Reference(io::Error),
    EventConsumer(io::Error),
    FrameUnavailable(FrameLayout),
    Decoder(StreamingDecodeError<std::collections::TryReserveError>),
}

impl fmt::Display for HostDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidChunkSize => formatter.write_str("chunk size must be greater than zero"),
            Self::InvalidBenchmarkIterations => {
                formatter.write_str("benchmark iterations must be greater than zero")
            }
            Self::Input(error) => write!(formatter, "input error: {error}"),
            Self::Reference(error) => write!(formatter, "reference error: {error}"),
            Self::EventConsumer(error) => write!(formatter, "event consumer error: {error}"),
            Self::FrameUnavailable(layout) => {
                write!(
                    formatter,
                    "frame storage temporarily unavailable for {layout:?}"
                )
            }
            Self::Decoder(error) => write!(formatter, "MPEG-2 decode error: {error:?}"),
        }
    }
}

impl Error for HostDecodeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Input(error) | Self::Reference(error) | Self::EventConsumer(error) => Some(error),
            Self::InvalidChunkSize
            | Self::InvalidBenchmarkIterations
            | Self::FrameUnavailable(_)
            | Self::Decoder(_) => None,
        }
    }
}

/// Decodes an elementary stream from a host reader in bounded chunks.
///
/// # Errors
///
/// Returns a host decode error for zero chunk size, input I/O, callback I/O,
/// allocation, or invalid elementary-stream syntax.
pub fn decode_m2v(
    input: &mut impl Read,
    chunk_bytes: usize,
    mut emit: impl FnMut(HostDecodedFrame) -> io::Result<()>,
) -> Result<DecodeReport, HostDecodeError> {
    drive_m2v_events(input, chunk_bytes, |event| match event {
        VideoEvent::Frame(frame) => emit(frame),
        VideoEvent::FormatChanged(_) | VideoEvent::StreamEnded { .. } => Ok(()),
    })
}

/// Drives all ordered decoder events from a host reader in bounded chunks.
///
/// # Errors
///
/// Returns a host decode error for zero chunk size, input I/O, callback I/O,
/// allocation, or invalid elementary-stream syntax.
pub fn drive_m2v_events(
    input: &mut impl Read,
    chunk_bytes: usize,
    emit: impl FnMut(HostVideoEvent) -> io::Result<()>,
) -> Result<DecodeReport, HostDecodeError> {
    if chunk_bytes == 0 {
        return Err(HostDecodeError::InvalidChunkSize);
    }

    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), HostFrameStore);
    let mut buffer = vec![0_u8; chunk_bytes];
    let mut emit = emit;
    let mut report = DecodeReport::default();

    loop {
        let read = read_retrying_interrupted(input, &mut buffer).map_err(HostDecodeError::Input)?;
        if read == 0 {
            break;
        }
        push_and_emit(&mut decoder, &buffer[..read], &mut report, &mut emit)?;
    }
    finish_and_emit(&mut decoder, &mut report, &mut emit)?;
    Ok(report)
}

/// Decodes already-buffered input without including host file I/O.
///
/// # Errors
///
/// Returns a host decode error for zero chunk size, callback I/O, allocation,
/// or invalid elementary-stream syntax.
pub fn decode_m2v_bytes(
    bytes: &[u8],
    chunk_bytes: usize,
    mut emit: impl FnMut(HostDecodedFrame) -> io::Result<()>,
) -> Result<DecodeReport, HostDecodeError> {
    drive_m2v_bytes_events(bytes, chunk_bytes, |event| match event {
        VideoEvent::Frame(frame) => emit(frame),
        VideoEvent::FormatChanged(_) | VideoEvent::StreamEnded { .. } => Ok(()),
    })
}

/// Drives all ordered decoder events from an in-memory elementary stream.
///
/// # Errors
///
/// Returns a host decode error for zero chunk size, callback I/O, allocation,
/// or invalid elementary-stream syntax.
pub fn drive_m2v_bytes_events(
    bytes: &[u8],
    chunk_bytes: usize,
    emit: impl FnMut(HostVideoEvent) -> io::Result<()>,
) -> Result<DecodeReport, HostDecodeError> {
    if chunk_bytes == 0 {
        return Err(HostDecodeError::InvalidChunkSize);
    }

    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), HostFrameStore);
    let mut report = DecodeReport::default();
    let mut emit = emit;
    for chunk in bytes.chunks(chunk_bytes) {
        push_and_emit(&mut decoder, chunk, &mut report, &mut emit)?;
    }
    finish_and_emit(&mut decoder, &mut report, &mut emit)?;
    Ok(report)
}

/// Writes one frame as tightly packed visible Y, Cb, then Cr samples.
///
/// # Errors
///
/// Returns an I/O error if the decoded storage is short or writing fails.
pub fn write_visible_frame(
    output: &mut impl Write,
    layout: FrameLayout,
    frame: &[u8],
) -> io::Result<()> {
    if frame.len() < layout.allocation_len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "decoded frame is shorter than its layout: need {}, got {}",
                layout.allocation_len(),
                frame.len()
            ),
        ));
    }

    write_plane(
        output,
        frame,
        0,
        layout.y_stride,
        usize::from(layout.visible_width),
        usize::from(layout.visible_height),
    )?;
    let chroma_width = usize::from(layout.visible_chroma_width());
    let chroma_height = usize::from(layout.visible_chroma_height());
    write_plane(
        output,
        frame,
        layout.cb_offset,
        layout.chroma_stride,
        chroma_width,
        chroma_height,
    )?;
    write_plane(
        output,
        frame,
        layout.cr_offset,
        layout.chroma_stride,
        chroma_width,
        chroma_height,
    )
}

pub(crate) fn visible_sample_count(layout: FrameLayout) -> u64 {
    let luma = u64::from(layout.visible_width) * u64::from(layout.visible_height);
    let chroma =
        u64::from(layout.visible_chroma_width()) * u64::from(layout.visible_chroma_height());
    luma + 2 * chroma
}

fn push_and_emit<
    Profiler: DecodeProfiler,
    Idct: dvd_p4_mpeg2::InverseDctKernel,
    Motion: dvd_p4_mpeg2::MotionCompensationKernel,
>(
    decoder: &mut Mpeg2Decoder<
        HostFrameStore,
        Profiler,
        Idct,
        dvd_p4_mpeg2::ScalarInverseQuantization,
        Motion,
    >,
    bytes: &[u8],
    report: &mut DecodeReport,
    emit: &mut impl FnMut(HostVideoEvent) -> io::Result<()>,
) -> Result<(), HostDecodeError> {
    let mut remaining = bytes;
    loop {
        let progress = decoder.step(remaining).map_err(HostDecodeError::Decoder)?;
        remaining = &remaining[progress.consumed..];
        match progress.status {
            DecodeStatus::Event(event) => record_emission(event, report, emit)?,
            DecodeStatus::NeedFrame(layout) => {
                return Err(HostDecodeError::FrameUnavailable(layout));
            }
            DecodeStatus::NeedInput => {
                debug_assert!(remaining.is_empty());
                return Ok(());
            }
        }
    }
}

fn finish_and_emit<
    Profiler: DecodeProfiler,
    Idct: dvd_p4_mpeg2::InverseDctKernel,
    Motion: dvd_p4_mpeg2::MotionCompensationKernel,
>(
    decoder: &mut Mpeg2Decoder<
        HostFrameStore,
        Profiler,
        Idct,
        dvd_p4_mpeg2::ScalarInverseQuantization,
        Motion,
    >,
    report: &mut DecodeReport,
    emit: &mut impl FnMut(HostVideoEvent) -> io::Result<()>,
) -> Result<(), HostDecodeError> {
    loop {
        match decoder.finish_step().map_err(HostDecodeError::Decoder)? {
            FinishProgress::Event(event) => record_emission(event, report, emit)?,
            FinishProgress::NeedFrame(layout) => {
                return Err(HostDecodeError::FrameUnavailable(layout));
            }
            FinishProgress::Finished => return Ok(()),
        }
    }
}

fn record_emission(
    event: HostVideoEvent,
    report: &mut DecodeReport,
    emit: &mut impl FnMut(HostVideoEvent) -> io::Result<()>,
) -> Result<(), HostDecodeError> {
    let frame_layout = match &event {
        VideoEvent::Frame(frame) => Some(frame.layout),
        VideoEvent::FormatChanged(_) | VideoEvent::StreamEnded { .. } => None,
    };
    emit(event).map_err(HostDecodeError::EventConsumer)?;
    if let Some(layout) = frame_layout {
        report.frames += 1;
        report.visible_luma_pixels +=
            u64::from(layout.visible_width) * u64::from(layout.visible_height);
        report.visible_samples += visible_sample_count(layout);
    }
    Ok(())
}

fn write_plane(
    output: &mut impl Write,
    frame: &[u8],
    offset: usize,
    stride: usize,
    visible_width: usize,
    visible_height: usize,
) -> io::Result<()> {
    for row in 0..visible_height {
        let start = offset + row * stride;
        output.write_all(&frame[start..start + visible_width])?;
    }
    Ok(())
}
