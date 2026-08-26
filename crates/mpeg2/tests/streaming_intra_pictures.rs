use core::convert::Infallible;

use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, DecodedIntraPicture, FrameAllocator, FrameLayout,
    IntraSliceDecodeError, MalformedError, MalformedKind, Mpeg2Decoder, StreamingDecodeError,
    SyntaxContext,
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

#[derive(Clone, Copy, Debug, Default)]
struct VecAllocator;

impl FrameAllocator for VecAllocator {
    type Frame = Vec<u8>;
    type Error = Infallible;

    fn allocate(&mut self, layout: FrameLayout) -> Result<Self::Frame, Self::Error> {
        Ok(vec![0xee; layout.allocation_len()])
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
    fn copy_from(picture: DecodedIntraPicture<'_>) -> Self {
        Self {
            temporal_reference: picture.picture.temporal_reference,
            non_linear_quantizer_scale: picture.coding.flags.q_scale_type(),
            layout: picture.layout,
            frame: picture.frame.to_vec(),
            slice_count: picture.slice_count,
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
        if let Err(error) = decoder.push(chunk, |picture| {
            pictures.push(OwnedPicture::copy_from(picture));
        }) {
            return (pictures, Err(error));
        }
    }
    let result = decoder.finish(|picture| {
        pictures.push(OwnedPicture::copy_from(picture));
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
        .push(&bytes[..sequence_end_offset + 3], |picture| {
            pictures.push(OwnedPicture::copy_from(picture));
        })
        .expect("a pending start-code prefix is valid while streaming");
    assert!(pictures.is_empty());

    decoder
        .push(
            &bytes[sequence_end_offset + 3..sequence_end_offset + 4],
            |picture| {
                pictures.push(OwnedPicture::copy_from(picture));
            },
        )
        .expect("the sequence-end code closes and completes the picture");
    assert_eq!(pictures.len(), 1);

    decoder
        .push(&bytes[sequence_end_offset + 4..], |picture| {
            pictures.push(OwnedPicture::copy_from(picture));
        })
        .expect("the fixture has no remaining bytes");
    decoder
        .finish(|picture| pictures.push(OwnedPicture::copy_from(picture)))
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

impl FrameAllocator for FailingAllocator {
    type Frame = Vec<u8>;
    type Error = &'static str;

    fn allocate(&mut self, _layout: FrameLayout) -> Result<Self::Frame, Self::Error> {
        Err("fixture allocation failure")
    }
}

#[test]
fn propagates_caller_allocation_failure_without_emission() {
    let bytes = fixture_bytes(GRAY_16_HEX);
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), FailingAllocator);
    let mut emitted = false;
    let result = decoder.push(&bytes, |_| emitted = true);

    assert!(!emitted);
    assert!(matches!(
        result,
        Err(StreamingDecodeError::Allocation {
            error: "fixture allocation failure",
            ..
        })
    ));
}
