use core::convert::Infallible;
use std::sync::Arc;

use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, DecodedPicture, ExactFrameRate, FrameLayout, FrameStore,
    IntraDcPrecision, IntraSliceDecodeError, MalformedError, MalformedKind, Mpeg2Decoder,
    PictureDuration, PresentationCadence, StreamingDecodeError, SyntaxContext, VideoEvent,
};

const GRAY_16_HEX: &str = include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex");
const CUSTOM_MATRIX_16_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-16x16-custom-matrix.hex");
const PICTURE_QUANTIZATION_16_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-16x16-picture-quantization.hex");
const MULTISLICE_32_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-32x32-multislice.hex");
const TRUNCATED_LATER_SLICE_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-truncated-later-slice.hex");
const MALFORMED_LATER_SLICE_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-malformed-later-slice.hex");
const COVERAGE_GAP_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-coverage-gap.hex");
const OVERLAP_HEX: &str =
    include_str!("../../../testdata/generated/malformed/intra-32x32-overlap.hex");
const ALTERNATE_SCAN_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-alternate-scan.m2v");
const ALTERNATE_VLC_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-alternate-vlc.m2v");
const DC_PRECISION_9_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-dc-precision-9.m2v");
const DC_PRECISION_10_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-dc-precision-10.m2v");
const DC_PRECISION_11_32: &[u8] =
    include_bytes!("../../../testdata/generated/streams/intra-32x32-dc-precision-11.m2v");

#[derive(Clone, Copy, Debug, Default)]
struct VecAllocator;

impl FrameStore for VecAllocator {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = Infallible;

    fn allocate(&mut self, layout: FrameLayout) -> Result<Self::WritableFrame, Self::Error> {
        Ok(vec![0xee; layout.allocation_len()])
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        frame
    }
}

#[derive(Clone, Debug)]
struct ArcFrame(Arc<Vec<u8>>);

impl AsRef<[u8]> for ArcFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Clone, Copy, Debug)]
struct ArcStore;

impl FrameStore for ArcStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = ArcFrame;
    type Error = Infallible;

    fn allocate(&mut self, layout: FrameLayout) -> Result<Self::WritableFrame, Self::Error> {
        Ok(vec![0; layout.allocation_len()])
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        ArcFrame(Arc::new(frame))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct OwnedPicture {
    temporal_reference: u16,
    non_linear_quantizer_scale: bool,
    layout: FrameLayout,
    frame: Vec<u8>,
    slice_count: u16,
}

impl OwnedPicture {
    fn from_decoded(picture: DecodedPicture<Vec<u8>>) -> Self {
        Self {
            temporal_reference: picture.picture.temporal_reference,
            non_linear_quantizer_scale: picture.coding.flags.q_scale_type(),
            layout: picture.layout,
            frame: picture.frame,
            slice_count: picture.slice_count,
        }
    }
}

fn record_picture(event: VideoEvent<Vec<u8>>, pictures: &mut Vec<OwnedPicture>) {
    if let VideoEvent::Picture(picture) = event {
        pictures.push(OwnedPicture::from_decoded(picture));
    }
}

#[test]
fn streams_all_progressive_intra_coding_variants() {
    for (fixture, precision, alternate_vlc, alternate_scan) in [
        (ALTERNATE_SCAN_32, IntraDcPrecision::EightBit, false, true),
        (ALTERNATE_VLC_32, IntraDcPrecision::EightBit, true, false),
        (DC_PRECISION_9_32, IntraDcPrecision::NineBit, false, false),
        (DC_PRECISION_10_32, IntraDcPrecision::TenBit, false, false),
        (
            DC_PRECISION_11_32,
            IntraDcPrecision::ElevenBit,
            false,
            false,
        ),
    ] {
        let events = decode_events(fixture);
        let picture = events
            .iter()
            .find_map(|event| match event {
                VideoEvent::Picture(picture) => Some(picture),
                _ => None,
            })
            .expect("complete variant fixture emits a picture");

        assert_eq!(picture.coding.intra_dc_precision, precision);
        assert_eq!(picture.coding.flags.intra_vlc_format(), alternate_vlc);
        assert_eq!(picture.coding.flags.alternate_scan(), alternate_scan);
        assert_eq!(
            (picture.layout.visible_width, picture.layout.visible_height),
            (32, 32)
        );
        assert_eq!(picture.slice_count, 2);

        if precision == IntraDcPrecision::EightBit {
            assert!(picture.frame.iter().any(|sample| *sample != 128));
        } else {
            assert!(picture.frame[..1_024].iter().all(|sample| *sample == 100));
            assert!(
                picture.frame[1_024..1_280]
                    .iter()
                    .all(|sample| *sample == 110)
            );
            assert!(picture.frame[1_280..].iter().all(|sample| *sample == 120));
        }
    }
}

#[test]
fn streams_picture_matrix_updates_and_non_linear_scale_across_all_boundaries() {
    let bytes = fixture_bytes(PICTURE_QUANTIZATION_16_HEX);
    let (expected, result) = decode_chunks(&[&bytes]);
    result.expect("independent two-picture quantization stream is complete");
    assert_eq!(expected.len(), 2);

    for (index, picture) in expected.iter().enumerate() {
        assert_eq!(
            picture.temporal_reference,
            u16::try_from(index).expect("two-picture fixture index fits a temporal reference")
        );
        assert!(picture.non_linear_quantizer_scale);
        assert_eq!(picture.slice_count, 1);
        let shaped_rows = [
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 145, 111, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 145, 111, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
            [217, 203, 178, 146, 110, 78, 53, 39],
        ];
        for (row_index, row) in picture.frame[..128].as_chunks::<16>().0.iter().enumerate() {
            assert_eq!(&row[..8], &shaped_rows[row_index % 8]);
            assert_eq!(&row[8..], &[128; 8]);
        }
        assert!(picture.frame[128..].iter().all(|sample| *sample == 128));
    }
    assert_eq!(
        expected[0].frame, expected[1].frame,
        "the picture-level matrix update persists into the next picture"
    );

    for split in 0..=bytes.len() {
        let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
        result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    let (actual, result) = decode_chunks(&byte_chunks);
    result.expect("single-byte quantization-control chunks are valid");
    assert_eq!(actual, expected);

    for seed in 0..32_u32 {
        let mut state = seed.wrapping_add(1);
        let mut position = 0_usize;
        let mut chunks = Vec::new();
        while position < bytes.len() {
            state = state.wrapping_mul(22_695_477).wrapping_add(1);
            let end = position
                .saturating_add((state as usize % 17) + 1)
                .min(bytes.len());
            chunks.push(&bytes[position..end]);
            position = end;
        }
        let (actual, result) = decode_chunks(&chunks);
        result.unwrap_or_else(|error| panic!("seed {seed} changed validity: {error:?}"));
        assert_eq!(actual, expected, "seed {seed}");
    }
}

fn fixture_bytes(hex: &str) -> Vec<u8> {
    hex.split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture contains valid hexadecimal"))
        .collect()
}

fn decode_chunks(
    chunks: &[&[u8]],
) -> (
    Vec<OwnedPicture>,
    Result<(), StreamingDecodeError<Infallible>>,
) {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecAllocator);
    let mut pictures = Vec::new();
    for chunk in chunks {
        if let Err(error) = decoder.push(chunk, |event| {
            record_picture(event, &mut pictures);
        }) {
            return (pictures, Err(error));
        }
    }
    let result = decoder.finish(|event| {
        record_picture(event, &mut pictures);
    });
    (pictures, result)
}

fn start_code_offsets(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(4)
        .enumerate()
        .filter_map(|(index, window)| (window[..3] == [0, 0, 1]).then_some(index))
        .collect()
}

fn with_progressive_repetition(
    mut bytes: Vec<u8>,
    top_field_first: bool,
    repeat_first_field: bool,
) -> Vec<u8> {
    let extension = bytes
        .windows(5)
        .position(|window| window[..4] == [0, 0, 1, 0xb5] && window[4] >> 4 == 8)
        .expect("fixture contains a picture-coding extension");
    let flags = &mut bytes[extension + 7];
    *flags &= !(0x80 | 0x02);
    if top_field_first {
        *flags |= 0x80;
    }
    if repeat_first_field {
        *flags |= 0x02;
    }
    bytes
}

fn decode_events(bytes: &[u8]) -> Vec<VideoEvent<Vec<u8>>> {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecAllocator);
    let mut events = Vec::new();
    decoder
        .push(bytes, |event| events.push(event))
        .expect("fixture bytes are valid");
    decoder
        .finish(|event| events.push(event))
        .expect("fixture stream is complete");
    events
}

#[test]
fn emits_owned_format_picture_and_end_events_in_order() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let events = decode_events(&bytes);
    assert_eq!(events.len(), 3);

    let VideoEvent::FormatChanged(format) = events[0] else {
        panic!("first decoder event must establish the format");
    };
    assert_eq!(
        (format.layout.visible_width, format.layout.visible_height),
        (16, 16)
    );
    assert_eq!(
        format.frame_rate,
        ExactFrameRate {
            numerator: 25,
            denominator: 1,
        }
    );
    assert!(format.progressive_sequence);

    let VideoEvent::Picture(picture) = &events[1] else {
        panic!("second decoder event must own the completed picture");
    };
    assert_eq!(picture.frame.len(), picture.layout.allocation_len());
    assert!(picture.frame.iter().all(|sample| *sample == 128));
    assert!(matches!(events[2], VideoEvent::EndOfSequence(_)));
}

#[test]
fn completed_frame_handles_remain_owned_and_share_without_pixel_copies() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), ArcStore);
    let mut frames = Vec::new();
    decoder
        .push(&bytes, |event| {
            if let VideoEvent::Picture(picture) = event {
                frames.push(picture.frame);
            }
        })
        .expect("fixture bytes are valid");
    decoder
        .finish(|event| {
            if let VideoEvent::Picture(picture) = event {
                frames.push(picture.frame);
            }
        })
        .expect("fixture stream is complete");

    assert_eq!(frames.len(), 1);
    let retained = frames[0].clone();
    assert!(Arc::ptr_eq(&frames[0].0, &retained.0));
    assert_eq!(frames[0].as_ref(), &[128; 384]);
}

#[test]
fn progressive_repeat_flags_scale_exact_picture_duration() {
    let base = fixture_bytes(GRAY_16_HEX);
    for (top_field_first, repeat_first_field, count) in
        [(false, false, 1), (false, true, 2), (true, true, 3)]
    {
        let bytes = with_progressive_repetition(base.clone(), top_field_first, repeat_first_field);
        let events = decode_events(&bytes);
        let picture = events
            .iter()
            .find_map(|event| match event {
                VideoEvent::Picture(picture) => Some(picture),
                VideoEvent::FormatChanged(_) | VideoEvent::EndOfSequence(_) => None,
            })
            .expect("fixture emits one picture");
        assert_eq!(
            picture.presentation.cadence,
            PresentationCadence::ProgressiveFrames { count }
        );
        assert_eq!(
            picture.presentation.duration,
            PictureDuration {
                numerator: u32::from(count),
                denominator: 25,
            }
        );
    }
}

#[test]
fn reconstructs_the_complete_16_by_16_picture() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);
    result.expect("independent 16x16 stream is complete");

    assert_eq!(pictures.len(), 1);
    let picture = &pictures[0];
    assert_eq!(picture.temporal_reference, 0);
    assert_eq!(picture.slice_count, 1);
    assert_eq!(
        (
            picture.layout.visible_width,
            picture.layout.visible_height,
            picture.layout.coded_width,
            picture.layout.coded_height,
        ),
        (16, 16, 16, 16)
    );
    assert_eq!(picture.frame.len(), 384);
    assert!(picture.frame.iter().all(|sample| *sample == 128));
}

#[test]
fn streams_a_custom_matrix_picture_at_arbitrary_chunk_boundaries() {
    let bytes = fixture_bytes(CUSTOM_MATRIX_16_HEX);
    let (expected, result) = decode_chunks(&[&bytes]);
    result.expect("independent custom-matrix stream is complete");
    assert_eq!(expected.len(), 1);

    let picture = &expected[0];
    assert_eq!(picture.slice_count, 1);
    let shaped_row = [197, 187, 167, 142, 114, 89, 69, 59];
    for row in picture.frame[..128].as_chunks::<16>().0 {
        assert_eq!(&row[..8], &shaped_row);
        assert_eq!(&row[8..], &[128; 8]);
    }
    assert!(picture.frame[128..].iter().all(|sample| *sample == 128));

    for split in 0..=bytes.len() {
        let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
        result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    let (actual, result) = decode_chunks(&byte_chunks);
    result.expect("single-byte custom-matrix chunks are valid");
    assert_eq!(actual, expected);

    for seed in 0..32_u32 {
        let mut state = seed.wrapping_add(1);
        let mut position = 0_usize;
        let mut chunks = Vec::new();
        while position < bytes.len() {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let end = position
                .saturating_add((state as usize % 13) + 1)
                .min(bytes.len());
            chunks.push(&bytes[position..end]);
            position = end;
        }
        let (actual, result) = decode_chunks(&chunks);
        result.unwrap_or_else(|error| panic!("seed {seed} changed validity: {error:?}"));
        assert_eq!(actual, expected, "seed {seed}");
    }
}

#[test]
fn reconstructs_all_32_by_32_slices_with_dc_reset_and_carry() {
    let bytes = fixture_bytes(MULTISLICE_32_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);
    result.expect("independent multislice stream is complete");

    assert_eq!(pictures.len(), 1);
    let picture = &pictures[0];
    assert_eq!(picture.slice_count, 3);
    assert_eq!(picture.layout.allocation_len(), 1_536);

    for (row_index, row) in picture.frame[..1_024]
        .as_chunks::<32>()
        .0
        .iter()
        .enumerate()
    {
        let expected_left = 100;
        let expected_right = if row_index < 16 { 128 } else { 100 };
        assert_eq!(&row[..16], &[expected_left; 16]);
        assert_eq!(&row[16..], &[expected_right; 16]);
    }
    for (row_index, row) in picture.frame[1_024..1_280]
        .as_chunks::<16>()
        .0
        .iter()
        .enumerate()
    {
        let expected_right = if row_index < 8 { 128 } else { 110 };
        assert_eq!(&row[..8], &[110; 8]);
        assert_eq!(&row[8..], &[expected_right; 8]);
    }
    for (row_index, row) in picture.frame[1_280..]
        .as_chunks::<16>()
        .0
        .iter()
        .enumerate()
    {
        let expected_right = if row_index < 8 { 128 } else { 120 };
        assert_eq!(&row[..8], &[120; 8]);
        assert_eq!(&row[8..], &[expected_right; 8]);
    }
}

#[test]
fn emits_only_when_the_non_slice_boundary_code_is_observed() {
    let bytes = fixture_bytes(MULTISLICE_32_HEX);
    let sequence_end_offset = *start_code_offsets(&bytes)
        .last()
        .expect("fixture contains a sequence end");
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecAllocator);
    let mut pictures = Vec::new();

    decoder
        .push(&bytes[..sequence_end_offset + 3], |event| {
            record_picture(event, &mut pictures);
        })
        .expect("a pending start-code prefix is valid while streaming");
    assert!(pictures.is_empty());

    decoder
        .push(
            &bytes[sequence_end_offset + 3..sequence_end_offset + 4],
            |event| {
                record_picture(event, &mut pictures);
            },
        )
        .expect("the sequence-end code closes and completes the picture");
    assert_eq!(pictures.len(), 1);

    decoder
        .push(&bytes[sequence_end_offset + 4..], |event| {
            record_picture(event, &mut pictures);
        })
        .expect("the fixture has no remaining bytes");
    decoder
        .finish(|event| record_picture(event, &mut pictures))
        .expect("sequence end completes the stream");
    assert_eq!(pictures.len(), 1);
}

#[test]
fn reconstruction_is_invariant_at_every_chunk_boundary() {
    let bytes = fixture_bytes(MULTISLICE_32_HEX);
    let (expected, result) = decode_chunks(&[&bytes]);
    result.expect("fixture is valid");

    for split in 0..=bytes.len() {
        let (actual, result) = decode_chunks(&[&bytes[..split], &bytes[split..]]);
        result.unwrap_or_else(|error| panic!("split {split} changed validity: {error:?}"));
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    let (actual, result) = decode_chunks(&byte_chunks);
    result.expect("single-byte chunks are valid");
    assert_eq!(actual, expected);

    for seed in 0..64_u32 {
        let mut state = seed.wrapping_add(1);
        let mut position = 0_usize;
        let mut chunks = Vec::new();
        while position < bytes.len() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let end = position
                .saturating_add((state as usize % 11) + 1)
                .min(bytes.len());
            chunks.push(&bytes[position..end]);
            position = end;
        }
        let (actual, result) = decode_chunks(&chunks);
        result.unwrap_or_else(|error| panic!("seed {seed} changed validity: {error:?}"));
        assert_eq!(actual, expected, "seed {seed}");
    }
}

#[test]
fn truncated_later_slice_discards_the_current_picture() {
    let bytes = fixture_bytes(TRUNCATED_LATER_SLICE_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Slice(IntraSliceDecodeError::Syntax(
            DecodeError::Incomplete(_)
        )))
    ));
}

#[test]
fn malformed_later_slice_discards_the_current_picture() {
    let bytes = fixture_bytes(MALFORMED_LATER_SLICE_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Slice(IntraSliceDecodeError::Syntax(
            DecodeError::Malformed(MalformedError {
                context: SyntaxContext::Macroblock,
                kind: MalformedKind::NonZeroPadding,
                ..
            })
        )))
    ));
}

#[test]
fn rejects_an_irreversible_gap_before_decoding_the_later_slice() {
    let bytes = fixture_bytes(COVERAGE_GAP_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Stream(DecodeError::Malformed(
            MalformedError {
                context: SyntaxContext::PictureData,
                kind: MalformedKind::MissingMacroblocks {
                    first_address: 1,
                    count: 1,
                },
                ..
            }
        )))
    ));
}

#[test]
fn rejects_slice_overlap_before_reconstructing_it() {
    let bytes = fixture_bytes(OVERLAP_HEX);
    let (pictures, result) = decode_chunks(&[&bytes]);

    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Stream(DecodeError::Malformed(
            MalformedError {
                context: SyntaxContext::PictureData,
                kind: MalformedKind::OverlappingSlice {
                    first_address: 0,
                    next_uncovered_address: 1,
                },
                ..
            }
        )))
    ));
}

#[test]
fn reports_missing_tail_coverage_at_the_picture_boundary() {
    let bytes = fixture_bytes(MULTISLICE_32_HEX);
    let offsets = start_code_offsets(&bytes);
    let mut missing_tail = Vec::new();
    missing_tail.extend_from_slice(&bytes[..offsets[5]]);
    missing_tail.extend_from_slice(&bytes[offsets[7]..]);

    let (pictures, result) = decode_chunks(&[&missing_tail]);
    assert!(pictures.is_empty());
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Stream(DecodeError::Malformed(
            MalformedError {
                context: SyntaxContext::PictureData,
                kind: MalformedKind::MissingMacroblocks {
                    first_address: 1,
                    count: 3,
                },
                ..
            }
        )))
    ));
}

#[derive(Clone, Copy, Debug)]
struct FailingAllocator;

impl FrameStore for FailingAllocator {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = &'static str;

    fn allocate(&mut self, _layout: FrameLayout) -> Result<Self::WritableFrame, Self::Error> {
        Err("fixture allocation failure")
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        frame
    }
}

#[test]
fn propagates_caller_allocation_failure_without_emission() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), FailingAllocator);
    let mut emitted = false;
    let result = decoder.push(&bytes, |event| {
        if matches!(event, VideoEvent::Picture(_)) {
            emitted = true;
        }
    });

    assert!(!emitted);
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Allocation {
            error: "fixture allocation failure",
            ..
        })
    ));
}
