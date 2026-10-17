use crate::support::fixture_bits::FixtureBits;

use crate::support;

use crate::probes::{CountingStore, StoreCounts};
use core::convert::Infallible;
use std::sync::{Arc, Mutex};

use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, IncompleteError, InterMacroblockReconstructionError, MalformedError,
    MalformedKind, Mpeg2Decoder, PredictedSliceDecodeError, StreamPosition, StreamingDecodeError,
    SyntaxContext, SyntaxField, VideoEvent,
};
use support::{PullDecoderTestExt, append_unit as append_start_code, fixture_bytes};

const GRAY_16_HEX: &str =
    include_str!("../../../../testdata/generated/streams/intra-16x16-gray.hex");
const MULTISLICE_32_HEX: &str =
    include_str!("../../../../testdata/generated/streams/intra-32x32-multislice.hex");

struct DecodeObservation {
    pictures: Vec<u16>,
    stats: Arc<Mutex<StoreCounts>>,
    error: StreamingDecodeError<Infallible>,
}

fn decode_until_error(bytes: &[u8]) -> DecodeObservation {
    let stats = Arc::new(Mutex::new(StoreCounts::default()));
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(stats.clone()));
    let mut pictures = Vec::new();
    let mut record = |event| {
        if let VideoEvent::Frame(picture) = event {
            pictures.push(picture.syntax.first_picture().header.temporal_reference);
        }
    };
    let error = match decoder.push(bytes, &mut record) {
        Err(error) => error,
        Ok(()) => decoder
            .finish(&mut record)
            .expect_err("malformed fixture must fail decoding"),
    };
    DecodeObservation {
        pictures,
        stats,
        error,
    }
}

fn reference_prefix(hex: &str) -> Vec<u8> {
    let mut bytes = fixture_bytes(hex);
    let sequence_end = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb7])
        .expect("independent reference fixture has a sequence end");
    bytes.truncate(sequence_end);
    bytes
}

fn append_p_picture_header(bytes: &mut Vec<u8>, f_code: u8) {
    append_start_code(bytes, 0x00, &support::headers::picture_header(1, 2));
    append_start_code(
        bytes,
        0xb5,
        &support::headers::coding_extension(
            [u32::from(f_code), u32::from(f_code), 15, 15],
            3,
            [false, true, false, false, false, false, false, true, true],
        ),
    );
}

fn push_simple_slice_header(bits: &mut FixtureBits) {
    bits.push(8, 5); // quantizer_scale_code
    bits.push(0, 1); // extra_bit_slice
}

fn push_extended_slice_header(bits: &mut FixtureBits, extra_information_bytes: usize) {
    bits.push(8, 5); // quantizer_scale_code
    bits.push(1, 1); // extra_bit_slice
    bits.push(0, 1); // intra_slice
    bits.push(0, 1); // slice_picture_id_enable
    bits.push(0, 6); // disabled slice_picture_id
    for _ in 0..extra_information_bytes {
        bits.push(1, 1);
        bits.push(0, 8);
    }
    bits.push(0, 1); // extra_information_slice terminator
}

fn finish_stream(mut bytes: Vec<u8>) -> Vec<u8> {
    append_start_code(&mut bytes, 0xb7, &[]);
    bytes
}

#[test]
fn truncated_motion_residual_reports_the_first_missing_bit() {
    let mut bytes = reference_prefix(GRAY_16_HEX);
    append_p_picture_header(&mut bytes, 2);

    let mut slice = FixtureBits::default();
    // This legal extended header shifts the first residual to a byte boundary.
    push_extended_slice_header(&mut slice, 2);
    slice.push(1, 1); // macroblock_address_increment one
    slice.push(0b001, 3); // forward motion, no coded blocks
    slice.push(0b01, 2); // horizontal motion_code magnitude one
    slice.push(0, 1); // positive sign; required f_code residual is absent
    assert_eq!(slice.bit_len, 40);
    let payload_offset = append_start_code(&mut bytes, 0x01, &slice.finish_padded());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.lock().unwrap().allocations, 2);
    assert_eq!(observation.stats.lock().unwrap().freezes, 1);
    assert!(matches!(
        observation.error,
        StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(
            DecodeError::Incomplete(IncompleteError {
                position,
                context: SyntaxContext::MotionVector,
                needed_bits: 1,
                remaining_bits: 0,
            })
        )) if position == StreamPosition::byte(payload_offset + 5)
    ));
}

#[test]
fn malformed_coded_block_pattern_reports_its_vlc_start() {
    let mut bytes = reference_prefix(GRAY_16_HEX);
    append_p_picture_header(&mut bytes, 1);

    let mut slice = FixtureBits::default();
    push_simple_slice_header(&mut slice);
    slice.push(1, 1); // macroblock_address_increment one
    slice.push(0b01, 2); // implicit zero motion with coded_block_pattern
    slice.push(0, 9); // no Table B.9 value has this prefix
    let payload_offset = append_start_code(&mut bytes, 0x01, &slice.finish_padded());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.lock().unwrap().freezes, 1);
    assert!(matches!(
        observation.error,
        StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(
            DecodeError::Malformed(MalformedError {
                position,
                context: SyntaxContext::Macroblock,
                kind: MalformedKind::InvalidVlc {
                    field: SyntaxField::CodedBlockPattern,
                    examined_bits: 9,
                },
            })
        )) if position == StreamPosition::from_relative_bits(payload_offset, 9)
    ));
}

#[test]
fn truncated_non_intra_block_reports_missing_end_of_block() {
    let mut bytes = reference_prefix(GRAY_16_HEX);
    append_p_picture_header(&mut bytes, 1);

    let mut slice = FixtureBits::default();
    // The extended-header form places the first block's EOB at bit 24.
    push_extended_slice_header(&mut slice, 0);
    slice.push(1, 1); // macroblock_address_increment one
    slice.push(0b01, 2); // implicit zero motion with coded_block_pattern
    slice.push(0b1010, 4); // Table B.9 pattern 32: first luma block
    slice.push(0b10, 2); // dct_coeff_first run zero, level +1
    assert_eq!(slice.bit_len, 24);
    let payload_offset = append_start_code(&mut bytes, 0x01, &slice.finish_padded());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.lock().unwrap().freezes, 1);
    assert!(matches!(
        observation.error,
        StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(
            DecodeError::Incomplete(IncompleteError {
                position,
                context: SyntaxContext::Block,
                needed_bits: 2,
                remaining_bits: 0,
            })
        )) if position == StreamPosition::byte(payload_offset + 3)
    ));
}

#[test]
fn out_of_bounds_prediction_reports_the_motion_syntax_position() {
    let mut bytes = reference_prefix(GRAY_16_HEX);
    append_p_picture_header(&mut bytes, 1);

    let mut slice = FixtureBits::default();
    push_simple_slice_header(&mut slice);
    slice.push(1, 1); // macroblock_address_increment one
    slice.push(0b001, 3); // forward motion, no coded blocks
    slice.push(0b01, 2); // horizontal motion_code magnitude one
    slice.push(0, 1); // positive sign: horizontal half sample +1
    slice.push(1, 1); // vertical motion_code zero
    let payload_offset = append_start_code(&mut bytes, 0x01, &slice.finish_padded());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.lock().unwrap().freezes, 1);
    assert!(matches!(
        observation.error,
        StreamingDecodeError::PredictedSlice(
            PredictedSliceDecodeError::InterReconstruction {
                position,
                error: InterMacroblockReconstructionError::PredictionOutOfBounds {
                    plane: 0,
                    source_x: 0,
                    source_y: 0,
                },
            }
        ) if position == StreamPosition::from_relative_bits(payload_offset, 10)
    ));
}

#[test]
fn later_slice_failure_never_freezes_or_emits_the_partial_p_picture() {
    let mut bytes = reference_prefix(MULTISLICE_32_HEX);
    append_p_picture_header(&mut bytes, 1);

    let mut first_slice = FixtureBits::default();
    push_simple_slice_header(&mut first_slice);
    first_slice.push(1, 1); // first macroblock_address_increment one
    first_slice.push(0b001, 3); // explicit zero motion, no pattern
    first_slice.push(1, 1); // horizontal motion_code zero
    first_slice.push(1, 1); // vertical motion_code zero
    first_slice.push(1, 1); // next macroblock_address_increment one
    first_slice.push(0b001, 3); // explicit zero motion, no pattern
    first_slice.push(1, 1); // horizontal motion_code zero
    first_slice.push(1, 1); // vertical motion_code zero
    append_start_code(&mut bytes, 0x01, &first_slice.finish_padded());

    let mut second_slice = FixtureBits::default();
    push_simple_slice_header(&mut second_slice);
    second_slice.push(1, 1); // first macroblock_address_increment one
    second_slice.push(0b01, 2); // implicit zero motion with coded_block_pattern
    second_slice.push(0, 9); // malformed Table B.9 prefix
    let second_payload = append_start_code(&mut bytes, 0x02, &second_slice.finish_padded());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.lock().unwrap().allocations, 2);
    assert_eq!(observation.stats.lock().unwrap().freezes, 1);
    assert!(matches!(
        observation.error,
        StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(
            DecodeError::Malformed(MalformedError {
                position,
                context: SyntaxContext::Macroblock,
                kind: MalformedKind::InvalidVlc {
                    field: SyntaxField::CodedBlockPattern,
                    examined_bits: 9,
                },
            })
        )) if position == StreamPosition::from_relative_bits(second_payload, 9)
    ));
}
