use std::{
    error::Error,
    fmt,
    io::{self, Read, Write},
};

use dvd_p4_mpeg2::{
    DecodeLimits, DecodeStatus, DecodedFrame, FinishProgress, FrameLayout, Mpeg2Decoder,
    StreamingDecodeError, VideoEvent,
};

use crate::{HostFrame, HostFrameStore, io_retry::read_retrying_interrupted};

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
    decoder: Mpeg2Decoder<HostFrameStore>,
    report: DecodeReport,
}

impl Default for IncrementalVideoDecoder {
    fn default() -> Self {
        Self {
            decoder: Mpeg2Decoder::new(DecodeLimits::default(), HostFrameStore),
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

    #[must_use]
    pub const fn report(&self) -> DecodeReport {
        self.report
    }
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

fn push_and_emit(
    decoder: &mut Mpeg2Decoder<HostFrameStore>,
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

fn finish_and_emit(
    decoder: &mut Mpeg2Decoder<HostFrameStore>,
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
