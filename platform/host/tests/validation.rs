use std::{
    fs,
    io::Cursor,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use dvd_p4_host::{
    HostDecodeError, benchmark_m2v, compare_m2v, decode_m2v, drive_m2v_bytes_events,
    write_visible_frame,
};
use dvd_p4_mpeg2::VideoEvent;

const GRAY_16_HEX: &str = include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex");
const PADDED_18_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-18x18-padded.hex");
const MALFORMED_LATER_SLICE_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-malformed-later-slice.hex");
const TRUNCATED_LATER_SLICE_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-truncated-later-slice.hex");

fn fixture_bytes(hex: &str) -> Vec<u8> {
    hex.split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture contains valid hexadecimal"))
        .collect()
}

fn independently_constructed_18_by_18_visible_frame() -> Vec<u8> {
    let mut frame = Vec::with_capacity(18 * 18 + 2 * 9 * 9);
    for row in 0..18 {
        frame.extend_from_slice(&[100; 16]);
        frame.extend_from_slice(&[if row < 16 { 128 } else { 100 }; 2]);
    }
    for row in 0..9 {
        frame.extend_from_slice(&[110; 8]);
        frame.push(if row < 8 { 128 } else { 110 });
    }
    for row in 0..9 {
        frame.extend_from_slice(&[120; 8]);
        frame.push(if row < 8 { 128 } else { 120 });
    }
    frame
}

fn decode_raw(bytes: &[u8], chunk_bytes: usize) -> Vec<u8> {
    let mut input = Cursor::new(bytes);
    let mut output = Vec::new();
    let report = decode_m2v(&mut input, chunk_bytes, |picture| {
        write_visible_frame(&mut output, picture.layout, picture.frame.as_ref())
    })
    .expect("fixture decodes to raw visible samples");
    assert_eq!(report.frames, 1);
    assert_eq!(report.visible_luma_pixels, 18 * 18);
    assert_eq!(report.visible_samples, 18 * 18 + 2 * 9 * 9);
    output
}

#[test]
fn raw_output_matches_independent_visible_runs_and_excludes_padding() {
    let bytes = fixture_bytes(PADDED_18_HEX);
    let expected = independently_constructed_18_by_18_visible_frame();
    assert_eq!(expected.len(), 486);

    for chunk_bytes in [1, 2, 7, 64 * 1_024, bytes.len()] {
        assert_eq!(decode_raw(&bytes, chunk_bytes), expected);
    }
}

#[test]
fn general_driver_preserves_all_ordered_video_events() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let mut kinds = Vec::new();
    let report = drive_m2v_bytes_events(&bytes, 3, |event| {
        kinds.push(match event {
            VideoEvent::FormatChanged(_) => "format",
            VideoEvent::Frame(_) => "frame",
            VideoEvent::StreamEnded { .. } => "stream-ended",
        });
        Ok(())
    })
    .expect("valid stream drives all host events");

    assert_eq!(kinds, ["format", "frame", "stream-ended"]);
    assert_eq!(report.frames, 1);
}

#[test]
fn exact_comparison_is_chunk_invariant() {
    let bytes = fixture_bytes(PADDED_18_HEX);
    let expected = independently_constructed_18_by_18_visible_frame();
    let mut baseline = None;

    for chunk_bytes in [1, 3, 11, 64 * 1_024, bytes.len()] {
        let mut input = Cursor::new(&bytes);
        let mut reference = Cursor::new(&expected);
        let report = compare_m2v(&mut input, &mut reference, chunk_bytes)
            .expect("independent reference has the exact visible samples");
        assert_eq!(report.decode.frames, 1);
        assert_eq!(report.all_planes().samples, 486);
        assert_eq!(report.all_planes().differing_samples, 0);
        assert_eq!(report.all_planes().maximum_absolute_error, 0);
        assert!(report.all_planes().mean_absolute_error().abs() < f64::EPSILON);
        assert!(report.all_planes().root_mean_squared_error().abs() < f64::EPSILON);
        assert!(
            report
                .all_planes()
                .peak_signal_to_noise_ratio()
                .is_infinite()
        );
        if let Some(expected_report) = baseline {
            assert_eq!(report, expected_report);
        } else {
            baseline = Some(report);
        }
    }
}

#[test]
fn reports_independent_per_plane_error_distributions() {
    let bytes = fixture_bytes(PADDED_18_HEX);
    let mut reference = independently_constructed_18_by_18_visible_frame();
    reference[0] = 99;
    reference[18 * 18] = 108;
    reference[18 * 18 + 9 * 9] = 123;

    let report = compare_m2v(&mut Cursor::new(bytes), &mut Cursor::new(reference), 5)
        .expect("same-length reference is structurally valid");
    assert_eq!(
        (
            report.y.samples,
            report.y.differing_samples,
            report.y.maximum_absolute_error,
            report.y.sum_absolute_error,
            report.y.sum_squared_error,
        ),
        (324, 1, 1, 1, 1)
    );
    assert_eq!(
        (
            report.cb.samples,
            report.cb.differing_samples,
            report.cb.maximum_absolute_error,
            report.cb.sum_absolute_error,
            report.cb.sum_squared_error,
        ),
        (81, 1, 2, 2, 4)
    );
    assert_eq!(
        (
            report.cr.samples,
            report.cr.differing_samples,
            report.cr.maximum_absolute_error,
            report.cr.sum_absolute_error,
            report.cr.sum_squared_error,
        ),
        (81, 1, 3, 3, 9)
    );

    let all = report.all_planes();
    assert_eq!(
        (
            all.samples,
            all.differing_samples,
            all.maximum_absolute_error,
            all.sum_absolute_error,
            all.sum_squared_error,
        ),
        (486, 3, 3, 6, 14)
    );
    assert!((all.mean_absolute_error() - 6.0 / 486.0).abs() < f64::EPSILON);
    assert!((all.root_mean_squared_error() - (14.0_f64 / 486.0).sqrt()).abs() < f64::EPSILON);
}

#[test]
fn rejects_short_and_trailing_reference_samples() {
    let bytes = fixture_bytes(PADDED_18_HEX);
    let mut short = independently_constructed_18_by_18_visible_frame();
    short.pop();
    let short_result = compare_m2v(&mut Cursor::new(&bytes), &mut Cursor::new(short), 13);
    assert!(matches!(short_result, Err(HostDecodeError::Reference(_))));

    let mut long = independently_constructed_18_by_18_visible_frame();
    long.push(0);
    let long_result = compare_m2v(&mut Cursor::new(bytes), &mut Cursor::new(long), 13);
    assert!(matches!(long_result, Err(HostDecodeError::Reference(_))));
}

#[test]
fn malformed_and_truncated_later_slices_emit_no_raw_frame() {
    for fixture in [MALFORMED_LATER_SLICE_HEX, TRUNCATED_LATER_SLICE_HEX] {
        let bytes = fixture_bytes(fixture);
        let mut output = Vec::new();
        let result = decode_m2v(&mut Cursor::new(bytes), 1, |picture| {
            write_visible_frame(&mut output, picture.layout, picture.frame.as_ref())
        });
        assert!(matches!(result, Err(HostDecodeError::Decoder(_))));
        assert!(output.is_empty());
    }
}

#[test]
fn benchmark_separates_decode_and_hash_runs() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let report = benchmark_m2v(&bytes, 2).expect("tiny stream benchmarks successfully");
    assert_eq!(report.iterations, 2);
    assert_eq!(report.input_bytes, bytes.len());
    assert_eq!(report.decode_only.decode.frames, 2);
    assert_eq!(report.decode_and_hash.decode.frames, 2);
    assert_eq!(report.decode_only.decode.visible_luma_pixels, 2 * 16 * 16);
    assert_eq!(report.decode_and_hash.decode.visible_samples, 2 * 384);
    assert!(report.decode_only.elapsed.as_nanos() > 0);
    assert!(report.decode_and_hash.elapsed.as_nanos() > 0);

    assert!(matches!(
        benchmark_m2v(&bytes, 0),
        Err(HostDecodeError::InvalidBenchmarkIterations)
    ));
}

#[test]
fn command_line_decodes_compares_and_benchmarks() {
    let temp = TestDirectory::new();
    let input = temp.path.join("fixture.m2v");
    let reference = temp.path.join("reference.yuv");
    let decoded = temp.path.join("decoded.yuv");
    fs::write(&input, fixture_bytes(PADDED_18_HEX)).expect("write temporary stream");
    fs::write(
        &reference,
        independently_constructed_18_by_18_visible_frame(),
    )
    .expect("write temporary reference");

    let binary = env!("CARGO_BIN_EXE_dvd-p4-host");
    let decode = Command::new(binary)
        .args(["m2v", "decode"])
        .arg(&input)
        .arg(&decoded)
        .output()
        .expect("run decode command");
    assert!(decode.status.success(), "{decode:?}");
    assert_eq!(
        fs::read(&decoded).expect("read decoded raw output"),
        fs::read(&reference).expect("read independent reference")
    );

    let compare = Command::new(binary)
        .args(["m2v", "compare"])
        .arg(&input)
        .arg(&reference)
        .output()
        .expect("run comparison command");
    assert!(compare.status.success(), "{compare:?}");
    let comparison_stdout = String::from_utf8(compare.stdout).expect("UTF-8 comparison report");
    assert!(comparison_stdout.contains("frames=1"));
    assert!(comparison_stdout.contains("plane=all samples=486 differing=0"));

    let benchmark = Command::new(binary)
        .args(["m2v", "benchmark"])
        .arg(&input)
        .arg("1")
        .output()
        .expect("run benchmark command");
    assert!(benchmark.status.success(), "{benchmark:?}");
    let benchmark_stdout = String::from_utf8(benchmark.stdout).expect("UTF-8 benchmark report");
    assert!(benchmark_stdout.contains("mode=decode iterations=1 frames=1"));
    assert!(benchmark_stdout.contains("mode=decode+hash iterations=1 frames=1"));
}

struct TestDirectory {
    path: std::path::PathBuf,
}

impl TestDirectory {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock follows Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "dvd-p4-host-validation-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create unique test directory");
        Self { path }
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).expect("remove test directory");
    }
}
