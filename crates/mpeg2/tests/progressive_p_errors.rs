mod support;

use core::convert::Infallible;
use std::{cell::Cell, rc::Rc};

use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, FrameLayout, FrameStore, IncompleteError,
    InterMacroblockReconstructionError, MalformedError, MalformedKind, Mpeg2Decoder,
    PredictedSliceDecodeError, StreamPosition, StreamingDecodeError, SyntaxContext, SyntaxField,
    VideoEvent,
};
use support::PullDecoderTestExt;

const GRAY_16_HEX: &str = include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex");
const MULTISLICE_32_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-32x32-multislice.hex");

#[derive(Default)]
struct FixtureBits {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl FixtureBits {
    fn push(&mut self, value: u32, width: u8) {
        for shift in (0..width).rev() {
            if self.bit_len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if value & (1 << shift) != 0 {
                self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
            }
            self.bit_len += 1;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        while !self.bit_len.is_multiple_of(8) {
            self.push(0, 1);
        }
        self.bytes
    }
}

#[derive(Clone, Debug)]
struct SharedFrame(Rc<Vec<u8>>);

impl AsRef<[u8]> for SharedFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Clone, Default)]
struct StoreStats {
    allocations: Rc<Cell<usize>>,
    freezes: Rc<Cell<usize>>,
}

#[derive(Clone)]
struct TestStore(StoreStats);

impl FrameStore for TestStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = SharedFrame;
    type Error = Infallible;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        self.0.allocations.set(self.0.allocations.get() + 1);
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0xee;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        self.0.freezes.set(self.0.freezes.get() + 1);
        SharedFrame(Rc::new(frame))
    }
}

struct DecodeObservation {
    pictures: Vec<u16>,
    stats: StoreStats,
    error: StreamingDecodeError<Infallible>,
}

fn decode_until_error(bytes: &[u8]) -> DecodeObservation {
    let stats = StoreStats::default();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), TestStore(stats.clone()));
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

fn bytes_from_hex(hex: &str) -> Vec<u8> {
    hex.split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture hexadecimal is valid"))
        .collect()
}

fn reference_prefix(hex: &str) -> Vec<u8> {
    let mut bytes = bytes_from_hex(hex);
    let sequence_end = bytes
        .windows(4)
        .position(|window| window == [0, 0, 1, 0xb7])
        .expect("independent reference fixture has a sequence end");
    bytes.truncate(sequence_end);
    bytes
}

fn append_start_code(bytes: &mut Vec<u8>, code: u8, payload: &[u8]) -> u64 {
    let payload_offset = u64::try_from(bytes.len() + 4).expect("test stream length fits u64");
    bytes.extend_from_slice(&[0, 0, 1, code]);
    bytes.extend_from_slice(payload);
    payload_offset
}

fn append_p_picture_header(bytes: &mut Vec<u8>, f_code: u8) {
    let mut picture = FixtureBits::default();
    picture.push(1, 10); // temporal_reference
    picture.push(2, 3); // picture_coding_type P
    picture.push(0xffff, 16); // vbv_delay
    picture.push(0, 1); // full_pel_forward_vector
    picture.push(7, 3); // MPEG-1 compatibility forward_f_code
    picture.push(0, 1); // extra_bit_picture
    append_start_code(bytes, 0x00, &picture.finish());

    let mut coding = FixtureBits::default();
    coding.push(8, 4); // picture_coding_extension_id
    coding.push(u32::from(f_code), 4); // forward horizontal f_code
    coding.push(u32::from(f_code), 4); // forward vertical f_code
    coding.push(15, 4); // backward horizontal f_code unused by P
    coding.push(15, 4); // backward vertical f_code unused by P
    coding.push(0, 2); // intra_dc_precision
    coding.push(3, 2); // frame picture
    coding.push(0, 1); // top_field_first
    coding.push(1, 1); // frame_pred_frame_dct
    coding.push(0, 1); // concealment_motion_vectors
    coding.push(0, 1); // q_scale_type
    coding.push(0, 1); // intra_vlc_format
    coding.push(0, 1); // alternate_scan
    coding.push(0, 1); // repeat_first_field
    coding.push(1, 1); // chroma_420_type
    coding.push(1, 1); // progressive_frame
    coding.push(0, 1); // composite_display_flag
    append_start_code(bytes, 0xb5, &coding.finish());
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
    let payload_offset = append_start_code(&mut bytes, 0x01, &slice.finish());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.allocations.get(), 2);
    assert_eq!(observation.stats.freezes.get(), 1);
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
    let payload_offset = append_start_code(&mut bytes, 0x01, &slice.finish());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.freezes.get(), 1);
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
    let payload_offset = append_start_code(&mut bytes, 0x01, &slice.finish());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.freezes.get(), 1);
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
    let payload_offset = append_start_code(&mut bytes, 0x01, &slice.finish());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.freezes.get(), 1);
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
    append_start_code(&mut bytes, 0x01, &first_slice.finish());

    let mut second_slice = FixtureBits::default();
    push_simple_slice_header(&mut second_slice);
    second_slice.push(1, 1); // first macroblock_address_increment one
    second_slice.push(0b01, 2); // implicit zero motion with coded_block_pattern
    second_slice.push(0, 9); // malformed Table B.9 prefix
    let second_payload = append_start_code(&mut bytes, 0x02, &second_slice.finish());
    let observation = decode_until_error(&finish_stream(bytes));

    assert!(observation.pictures.is_empty());
    assert_eq!(observation.stats.allocations.get(), 2);
    assert_eq!(observation.stats.freezes.get(), 1);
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
