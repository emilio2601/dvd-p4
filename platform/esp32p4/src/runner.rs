use std::{fs, time::Instant};

use dvd_p4_frame_pool::FramePool;
use dvd_p4_mpeg2::{
    DecodeLimits, DecodeStatus, FinishProgress, InverseDctKernel, InverseQuantizationKernel,
    MotionCompensationKernel, Mpeg2Decoder, NoopDecodeProfiler, VideoEvent,
};
#[cfg(feature = "serial-stream")]
use dvd_p4_mpeg2::{ScalarInverseQuantization, ScalarMotionCompensation, ScalarQ15InverseDct};

use crate::{
    idct_pie::PieQ15InverseDct, motion_pie::PieMotionCompensation, psram::PsramFrameFactory,
    quant_pie::PieInverseQuantization,
};

#[cfg(feature = "serial-stream")]
use crate::{cycles, idct_pie, motion_pie, quant_pie};

const INPUT_CHUNK_BYTES: usize = 64 * 1_024;
const FRAME_POOL_CAPACITY: usize = 4;
#[cfg(feature = "serial-stream")]
const CORE_HZ: f64 = 400_000_000.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct DecodeReport {
    frames: u64,
    visible_luma_pixels: u64,
    checksum: u64,
    full_output_checksum: Option<u64>,
}

/// Runs a file through the production one-core decoder configuration.
pub fn parse_realtime_decode_command<'a>(
    words: &mut impl Iterator<Item = &'a str>,
) -> Result<(), String> {
    let path = words.next().ok_or("decode requires INPUT.m2v")?;
    let iterations = parse_optional_iterations(words, 1)?;
    let bytes = fs::read(path).map_err(|error| format!("read {path}: {error}"))?;
    run_realtime_decode_bytes("decode", &bytes, iterations)
}

/// Decodes one elementary stream with the measured one-core kernel bundle.
pub(crate) fn decode_realtime_bytes(bytes: &[u8]) -> Result<DecodeReport, String> {
    decode_bytes_with_kernels(
        bytes,
        PieQ15InverseDct,
        PieInverseQuantization::default(),
        PieMotionCompensation,
        false,
    )
}

fn run_realtime_decode_bytes(mode: &str, bytes: &[u8], iterations: u32) -> Result<(), String> {
    let started = Instant::now();
    let mut aggregate = DecodeReport::default();
    for _ in 0..iterations {
        let report = decode_realtime_bytes(bytes)?;
        aggregate.accumulate(report);
    }
    print_decode_report(mode, bytes.len(), iterations, aggregate, started.elapsed());
    Ok(())
}

#[cfg(feature = "serial-stream")]
#[allow(clippy::cast_precision_loss)]
pub fn benchmark_streamed_decode_bytes(bytes: &[u8], iterations: u32) -> Result<(), String> {
    if iterations == 0 {
        return Err("stream benchmark iterations must be nonzero".into());
    }

    let motion_cases = motion_pie::validate_against_scalar()?;
    let idct_cases = idct_pie::validate_non_intra_against_scalar()?;
    let quantization_cases = quant_pie::validate_against_scalar()?;
    log::info!(
        "target_kernel_oracles motion_cases={motion_cases} idct_cases={idct_cases} quantization_cases={quantization_cases} result=exact"
    );

    let scalar = decode_bytes_with_kernels(
        bytes,
        ScalarQ15InverseDct,
        ScalarInverseQuantization,
        ScalarMotionCompensation,
        true,
    )?;
    let validation = decode_bytes_with_kernels(
        bytes,
        PieQ15InverseDct,
        PieInverseQuantization::default(),
        PieMotionCompensation,
        true,
    )?;
    require_full_matching_output("scalar-q15/realtime validation", scalar, validation)?;
    log::info!(
        "scalar_q15_realtime_oracle frames={} checksum={:#018x} full_output_checksum={:#018x} result=exact",
        validation.frames,
        validation.checksum,
        validation
            .full_output_checksum
            .expect("validation checksum enabled")
    );

    let warmup = decode_realtime_bytes(bytes)?;
    require_matching_output("realtime warmup", scalar, warmup)?;

    let mut total_cycles = 0_u64;
    let mut reference = None;
    for run in 1..=iterations {
        let started = cycles::cycle_count();
        let report = decode_realtime_bytes(bytes)?;
        let elapsed = u64::from(cycles::elapsed_since(started));
        require_matching_output("timed realtime run", scalar, report)?;
        if let Some(previous) = reference {
            require_matching_output("repeated realtime run", previous, report)?;
        } else {
            reference = Some(report);
        }
        total_cycles = total_cycles.saturating_add(elapsed);
        log::info!(
            "serial_stream_run run={run} frames={} realtime_cycles={elapsed} checksum={:#018x}",
            report.frames,
            report.checksum
        );
    }

    let report = reference.ok_or("stream benchmark produced no report")?;
    let decoded_frames = report.frames.saturating_mul(u64::from(iterations));
    if decoded_frames == 0 {
        return Err("stream benchmark decoded no frames".into());
    }
    let realtime_cycles_per_frame = total_cycles as f64 / decoded_frames as f64;
    let realtime_fps = CORE_HZ / realtime_cycles_per_frame;
    log::info!(
        "serial_stream_summary input_bytes={} iterations={iterations} decoded_frames={decoded_frames} realtime_cycles_per_frame={realtime_cycles_per_frame:.3} realtime_fps={realtime_fps:.3} checksum={:#018x}",
        bytes.len(),
        report.checksum
    );
    Ok(())
}

fn decode_bytes_with_kernels<
    Idct: InverseDctKernel,
    Quantizer: InverseQuantizationKernel,
    MotionKernel: MotionCompensationKernel,
>(
    bytes: &[u8],
    idct: Idct,
    quantizer: Quantizer,
    motion_kernel: MotionKernel,
    full_output_validation: bool,
) -> Result<DecodeReport, String> {
    let store = FramePool::new(PsramFrameFactory, FRAME_POOL_CAPACITY);
    let mut decoder = Mpeg2Decoder::new_profiled_with_all_kernels(
        DecodeLimits::default(),
        store,
        NoopDecodeProfiler,
        idct,
        quantizer,
        motion_kernel,
    );
    let mut report = DecodeReport {
        full_output_checksum: full_output_validation.then_some(FNV1A64_OFFSET),
        ..DecodeReport::default()
    };
    for chunk in bytes.chunks(INPUT_CHUNK_BYTES) {
        let mut remaining = chunk;
        loop {
            let progress = decoder
                .step(remaining)
                .map_err(|error| format!("decode error: {error:?}"))?;
            remaining = &remaining[progress.consumed..];
            match progress.status {
                DecodeStatus::Event(event) => record_event(event, &mut report),
                DecodeStatus::NeedFrame(layout) => {
                    return Err(format!("frame pool exhausted for {layout:?}"));
                }
                DecodeStatus::NeedInput => break,
            }
        }
    }
    loop {
        match decoder
            .finish_step()
            .map_err(|error| format!("decode finish error: {error:?}"))?
        {
            FinishProgress::Event(event) => record_event(event, &mut report),
            FinishProgress::NeedFrame(layout) => {
                return Err(format!("frame pool exhausted for {layout:?}"));
            }
            FinishProgress::Finished => break,
        }
    }
    Ok(report)
}

fn record_event<B: AsRef<[u8]>>(event: VideoEvent<B>, report: &mut DecodeReport) {
    if let VideoEvent::Frame(frame) = event {
        report.frames += 1;
        report.visible_luma_pixels +=
            u64::from(frame.layout.visible_width) * u64::from(frame.layout.visible_height);
        for &byte in frame.frame.as_ref().iter().step_by(1_024) {
            report.checksum = report.checksum.rotate_left(5) ^ u64::from(byte);
        }
        if let Some(checksum) = &mut report.full_output_checksum {
            update_visible_checksum(frame.layout, frame.frame.as_ref(), checksum);
        }
    }
}

const FNV1A64_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A64_PRIME: u64 = 0x0000_0100_0000_01b3;

fn update_visible_checksum(layout: dvd_p4_mpeg2::FrameLayout, frame: &[u8], checksum: &mut u64) {
    update_plane_checksum(
        frame,
        0,
        layout.y_stride,
        usize::from(layout.visible_width),
        usize::from(layout.visible_height),
        checksum,
    );
    let chroma_width = usize::from(layout.visible_chroma_width());
    let chroma_height = usize::from(layout.visible_chroma_height());
    update_plane_checksum(
        frame,
        layout.cb_offset,
        layout.chroma_stride,
        chroma_width,
        chroma_height,
        checksum,
    );
    update_plane_checksum(
        frame,
        layout.cr_offset,
        layout.chroma_stride,
        chroma_width,
        chroma_height,
        checksum,
    );
}

fn update_plane_checksum(
    frame: &[u8],
    offset: usize,
    stride: usize,
    width: usize,
    height: usize,
    checksum: &mut u64,
) {
    for row in 0..height {
        let row_start = offset + row * stride;
        for &byte in &frame[row_start..row_start + width] {
            *checksum = (*checksum ^ u64::from(byte)).wrapping_mul(FNV1A64_PRIME);
        }
    }
}

impl DecodeReport {
    fn accumulate(&mut self, report: Self) {
        self.frames += report.frames;
        self.visible_luma_pixels += report.visible_luma_pixels;
        self.checksum ^= report.checksum;
    }
}

#[cfg(feature = "serial-stream")]
fn require_matching_output(
    context: &str,
    expected: DecodeReport,
    actual: DecodeReport,
) -> Result<(), String> {
    if actual.frames == expected.frames
        && actual.visible_luma_pixels == expected.visible_luma_pixels
        && actual.checksum == expected.checksum
    {
        Ok(())
    } else {
        Err(format!(
            "{context} mismatch: expected={expected:?} actual={actual:?}"
        ))
    }
}

#[cfg(feature = "serial-stream")]
fn require_full_matching_output(
    context: &str,
    expected: DecodeReport,
    actual: DecodeReport,
) -> Result<(), String> {
    require_matching_output(context, expected, actual)?;
    match (expected.full_output_checksum, actual.full_output_checksum) {
        (Some(expected), Some(actual)) if expected == actual => Ok(()),
        (expected, actual) => Err(format!(
            "{context} full-output mismatch: expected={expected:?} actual={actual:?}"
        )),
    }
}

#[allow(clippy::cast_precision_loss)]
fn print_decode_report(
    mode: &str,
    input_bytes: usize,
    iterations: u32,
    report: DecodeReport,
    elapsed: std::time::Duration,
) {
    log::info!(
        "mode={mode} input_bytes={input_bytes} iterations={iterations} frames={} us={} frames_per_second={:.3} megapixels_per_second={:.3} checksum={:#018x}",
        report.frames,
        elapsed.as_micros(),
        report.frames as f64 / elapsed.as_secs_f64(),
        report.visible_luma_pixels as f64 / 1_000_000.0 / elapsed.as_secs_f64(),
        report.checksum,
    );
}

fn parse_optional_iterations<'a>(
    words: &mut impl Iterator<Item = &'a str>,
    default: u32,
) -> Result<u32, String> {
    let iterations = words.next().map_or(Ok(default), |word| {
        word.parse::<u32>()
            .map_err(|_| "iterations must be a positive integer".to_string())
    })?;
    if iterations == 0 {
        return Err("iterations must be nonzero".into());
    }
    if words.next().is_some() {
        return Err("command received extra arguments".into());
    }
    Ok(iterations)
}
