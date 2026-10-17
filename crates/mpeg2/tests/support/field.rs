//! Independent literal packing for MPEG-2 field-picture integration tests.
//!
//! The fixture builder uses shared test-only MSB-first packing and
//! writes literal syntax and VLC values transcribed from ITU-T H.262
//! (02/2000), second edition, clauses 6.2.3 through 6.2.6, 7.6.3.5, Table
//! 6-18, and Annex B Tables B.1 through B.4, B.10, and B.12 through B.14. It
//! does not call production parsers, tables, encoders, or reconstruction
//! helpers.

#![allow(
    dead_code,
    reason = "shared fixture support is compiled separately for each integration test"
)]

use crate::support::{append_unit, fixture_bits::FixtureBits, headers};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiteralCodingType {
    I,
    P,
    B,
}

impl LiteralCodingType {
    const fn syntax_value(self) -> u32 {
        match self {
            Self::I => 1,
            Self::P => 2,
            Self::B => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiteralFieldParity {
    Top,
    Bottom,
}

impl LiteralFieldParity {
    pub const fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }

    const fn picture_structure(self) -> u32 {
        match self {
            Self::Top => 1,
            Self::Bottom => 2,
        }
    }
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "literal fixture flags mirror the independent H.262 syntax bits under test"
)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FieldFlags {
    pub top_field_first: bool,
    pub frame_pred_frame_dct: bool,
    pub concealment_motion_vectors: bool,
    pub repeat_first_field: bool,
    pub chroma_420_type: bool,
    pub progressive_frame: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairPositions {
    pub first_picture: u64,
    pub first_coding: u64,
    pub second_picture: u64,
    pub second_coding: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PairFixture {
    pub bytes: Vec<u8>,
    pub positions: PairPositions,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PredictedPairFixture {
    pub bytes: Vec<u8>,
    pub positions: PairPositions,
    pub second_slice_payload: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConcealmentFixture {
    pub bytes: Vec<u8>,
    pub positions: PairPositions,
    pub second_slice_payload: u64,
    pub second_marker_bit: usize,
}

const P_FIELD_MOTION_TYPE_BIT: usize = 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FieldMotion {
    Field(LiteralFieldParity),
    SixteenByEight([LiteralFieldParity; 2]),
    DualPrime(LiteralFieldParity),
}

/// Builds one complete neutral 16x32 I/I coded frame.
///
/// Each field contains one 16x16 field macroblock. All six blocks carry a zero
/// DC differential followed by end-of-block, independently fixing every
/// visible Y, Cb, and Cr sample at 128.
pub fn neutral_i_i_stream(first: LiteralFieldParity) -> PairFixture {
    pair(
        sequence_prefix(),
        [0; 2],
        [LiteralCodingType::I; 2],
        first,
        [FieldFlags::default(); 2],
        [vec![neutral_i_slice()], vec![neutral_i_slice()]],
    )
    .into()
}

/// Builds an I/I pair whose intra macroblocks carry implicit field-based
/// concealment vectors. The vectors are syntax-only during intact decoding.
pub fn concealment_i_i_stream(
    first: LiteralFieldParity,
    second_marker: bool,
) -> ConcealmentFixture {
    concealed_pair(first, LiteralCodingType::I, second_marker)
}

/// Builds an anchored P/P pair whose intra macroblocks carry concealment
/// vectors, proving that syntax-only vectors do not select prediction pixels.
pub fn concealment_p_p_stream(first: LiteralFieldParity) -> ConcealmentFixture {
    concealed_pair(first, LiteralCodingType::P, true)
}

/// Builds complete I/I and P/P anchors followed by a B/B pair whose intra
/// macroblocks carry syntax-only concealment vectors.
pub fn concealment_b_b_stream(first: LiteralFieldParity) -> ConcealmentFixture {
    concealed_pair(first, LiteralCodingType::B, true)
}

/// Builds a neutral 16x64 I/I coded frame with two slice rows per field.
pub fn neutral_i_i_16x64_stream(first: LiteralFieldParity) -> PairFixture {
    let mut bytes = sequence_prefix();
    overwrite_bits(&mut bytes, 4 * 8 + 12, 64, 12);
    pair(
        bytes,
        [0; 2],
        [LiteralCodingType::I; 2],
        first,
        [FieldFlags::default(); 2],
        [vec![neutral_i_slice(); 2], vec![neutral_i_slice(); 2]],
    )
    .into()
}

/// Builds a 16x64 first field with only its first macroblock row present.
pub fn missing_first_field_tail_stream(first: LiteralFieldParity) -> PairFixture {
    let mut bytes = sequence_prefix();
    overwrite_bits(&mut bytes, 4 * 8 + 12, 64, 12);
    pair(
        bytes,
        [0; 2],
        [LiteralCodingType::I; 2],
        first,
        [FieldFlags::default(); 2],
        [vec![neutral_i_slice(); 1], vec![neutral_i_slice(); 2]],
    )
    .into()
}

/// Builds a sequence-start I/P pair whose second field predicts only from the
/// completed first field, as required by H.262 (02/2000) clause 7.6.3.5.
pub fn i_p_self_reference_stream(first: LiteralFieldParity) -> PredictedPairFixture {
    pair(
        sequence_prefix(),
        [0; 2],
        [LiteralCodingType::I, LiteralCodingType::P],
        first,
        [FieldFlags::default(); 2],
        [
            vec![solid_i_slice(128)],
            vec![p_field_slice(FieldMotion::Field(first))],
        ],
    )
}

/// Builds an anchored P/P target whose second field uses distinct selectors
/// for its upper and lower 16x8 regions (Table 6-18 `field_motion_type = 10`).
///
/// The older I/I anchor has value 128 in `first` and 160 in the opposite
/// field. The first target P field copies 128. Its second field selects the
/// current first field for the upper half and the older same-parity field for
/// the lower half, producing an observable 128/160 split.
pub fn p_p_sixteen_by_eight_stream(first: LiteralFieldParity) -> PredictedPairFixture {
    let mut bytes = sequence_prefix();
    append_solid_i_i_pair(&mut bytes, 0, first, 128, 160);
    pair(
        bytes,
        [1; 2],
        [LiteralCodingType::P; 2],
        first,
        [FieldFlags::default(); 2],
        [
            vec![p_field_slice(FieldMotion::Field(first))],
            vec![p_field_slice(FieldMotion::SixteenByEight([
                first,
                first.opposite(),
            ]))],
        ],
    )
}

/// Builds complete I/I and P/P anchors followed by a backward-only B/B pair.
/// Each B field selects the matching parity of the complete future P anchor;
/// the second B field uses 16x8 syntax for both halves.
pub fn b_b_backward_stream(first: LiteralFieldParity) -> PredictedPairFixture {
    let mut bytes = sequence_prefix();
    append_solid_i_i_pair(&mut bytes, 0, first, 128, 160);
    append_p_p_field_pair(&mut bytes, 2, first);
    pair(
        bytes,
        [1; 2],
        [LiteralCodingType::B; 2],
        first,
        [FieldFlags::default(); 2],
        [
            vec![b_backward_field_slice(first)],
            vec![b_backward_16x8_field_slice(first.opposite())],
        ],
    )
}

/// Builds an otherwise valid sequence-start I/P pair whose second field uses
/// the forbidden H.262 Table 6-18 dual-prime value `11`.
pub fn i_p_dual_prime_stream(first: LiteralFieldParity) -> PredictedPairFixture {
    let mut fixture = i_p_self_reference_stream(first);
    let motion_type_bit =
        usize::try_from(fixture.second_slice_payload).expect("fixture offset fits usize") * 8
            + P_FIELD_MOTION_TYPE_BIT;
    overwrite_bits(&mut fixture.bytes, motion_type_bit, 0b11, 2);
    fixture
}

/// Builds an anchored P/P pair whose two macroblocks use dual-prime. Literal
/// zero encoded vectors and parity-dependent dmvector values cancel the
/// vertical field offset, making the expected averages independently visible.
pub fn p_p_dual_prime_stream(first: LiteralFieldParity) -> PredictedPairFixture {
    let mut bytes = sequence_prefix();
    append_solid_i_i_pair(&mut bytes, 0, first, 128, 160);
    pair(
        bytes,
        [1; 2],
        [LiteralCodingType::P; 2],
        first,
        [FieldFlags::default(); 2],
        [
            vec![p_field_slice(FieldMotion::DualPrime(first))],
            vec![p_field_slice(FieldMotion::DualPrime(first.opposite()))],
        ],
    )
}

/// Builds a sequence-start P/P pair whose second field selects dual-prime
/// without the required older same-parity reference field.
pub fn p_p_dual_prime_missing_previous_stream(first: LiteralFieldParity) -> PredictedPairFixture {
    let mut fixture = p_p_missing_previous_reference_stream(first);
    let motion_type_bit =
        usize::try_from(fixture.second_slice_payload).expect("fixture offset fits usize") * 8
            + P_FIELD_MOTION_TYPE_BIT;
    overwrite_bits(&mut fixture.bytes, motion_type_bit, 0b11, 2);
    fixture
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DualPrimeBFixture {
    pub bytes: Vec<u8>,
    pub b_picture_payload: u64,
}

/// Builds I/I and dual-prime P/P anchors followed by a B field. Clause 7.6.1
/// forbids that B frame between the dual-prime prediction and its reference.
pub fn dual_prime_followed_by_b_stream(first: LiteralFieldParity) -> DualPrimeBFixture {
    let mut bytes = sequence_prefix();
    append_solid_i_i_pair(&mut bytes, 0, first, 128, 160);
    for parity in [first, first.opposite()] {
        append_unit(&mut bytes, 0x00, &picture_header(2, LiteralCodingType::P));
        append_unit(
            &mut bytes,
            0xb5,
            &field_coding_extension(LiteralCodingType::P, parity, FieldFlags::default()),
        );
        append_unit(
            &mut bytes,
            0x01,
            &p_field_slice(FieldMotion::DualPrime(parity)),
        );
    }
    let b_picture_payload = append_unit(&mut bytes, 0x00, &picture_header(1, LiteralCodingType::B));
    append_unit(
        &mut bytes,
        0xb5,
        &field_coding_extension(LiteralCodingType::B, first, FieldFlags::default()),
    );
    append_unit(&mut bytes, 0x01, &b_backward_field_slice(first));
    append_unit(&mut bytes, 0xb7, &[]);
    DualPrimeBFixture {
        bytes,
        b_picture_payload,
    }
}

/// Builds a sequence-start P/P pair whose second field selects the unavailable
/// older same-parity field after an intra first field.
pub fn p_p_missing_previous_reference_stream(first: LiteralFieldParity) -> PredictedPairFixture {
    pair(
        sequence_prefix(),
        [0; 2],
        [LiteralCodingType::P; 2],
        first,
        [FieldFlags::default(); 2],
        [
            vec![solid_p_intra_slice(128)],
            vec![p_field_slice(FieldMotion::Field(first.opposite()))],
        ],
    )
}

/// Builds a header-parser fixture whose target pair has the requested types.
///
/// P/P and B/B targets are preceded by a complete literal I/I pair so ordinary
/// stream-order checks do not obscure pair validation. Slice bodies contain a
/// complete slice header and a first macroblock bit; the header parser
/// deliberately does not consume the remaining macroblock syntax.
pub fn parser_pair_stream(
    first_type: LiteralCodingType,
    second_type: LiteralCodingType,
    first_parity: LiteralFieldParity,
) -> PairFixture {
    let mut bytes = sequence_prefix();
    if first_type != LiteralCodingType::I {
        for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
            append_parser_field(
                &mut bytes,
                0,
                LiteralCodingType::I,
                parity,
                FieldFlags::default(),
            );
        }
    }
    pair(
        bytes,
        [1; 2],
        [first_type, second_type],
        first_parity,
        [FieldFlags::default(); 2],
        [vec![parser_slice()], vec![parser_slice()]],
    )
    .into()
}

/// Builds an I/I parser fixture with independently selected field flags.
pub fn parser_i_i_with_flags(
    first_parity: LiteralFieldParity,
    first_flags: FieldFlags,
    second_flags: FieldFlags,
) -> PairFixture {
    pair(
        sequence_prefix(),
        [0; 2],
        [LiteralCodingType::I; 2],
        first_parity,
        [first_flags, second_flags],
        [vec![parser_slice()], vec![parser_slice()]],
    )
    .into()
}

/// Builds a pair with a same-parity second I field.
pub fn parser_same_parity_pair(parity: LiteralFieldParity) -> PairFixture {
    let mut fixture = parser_i_i_with_flags(parity, FieldFlags::default(), FieldFlags::default());
    overwrite_picture_structure(&mut fixture.bytes, fixture.positions.second_coding, parity);
    fixture
}

/// Builds an I/I pair whose second temporal reference differs.
pub fn parser_mismatched_temporal_reference(first: LiteralFieldParity) -> PairFixture {
    mismatched_temporal_reference(first, false)
}

/// Builds a low-delay I/I pair whose second temporal reference differs.
pub fn parser_low_delay_mismatched_temporal_reference(first: LiteralFieldParity) -> PairFixture {
    mismatched_temporal_reference(first, true)
}

fn mismatched_temporal_reference(first: LiteralFieldParity, low_delay: bool) -> PairFixture {
    pair(
        sequence_prefix_with_low_delay(low_delay),
        [0, 1],
        [LiteralCodingType::I; 2],
        first,
        [FieldFlags::default(); 2],
        [vec![parser_slice()], vec![parser_slice()]],
    )
    .into()
}

/// Builds a complete first field followed by a frame picture where the second
/// field is required.
pub fn parser_frame_picture_as_second(first: LiteralFieldParity) -> PairFixture {
    let mut bytes = sequence_prefix();
    let first_picture_payload = append_parser_field(
        &mut bytes,
        0,
        LiteralCodingType::I,
        first,
        FieldFlags::default(),
    );
    let first_coding_payload = last_coding_payload(&bytes);
    let second_picture_payload =
        append_unit(&mut bytes, 0x00, &picture_header(0, LiteralCodingType::I));
    let second_coding_payload = append_unit(&mut bytes, 0xb5, &frame_i_coding_extension());
    append_unit(&mut bytes, 0x01, &parser_slice());
    append_unit(&mut bytes, 0xb7, &[]);
    PairFixture {
        bytes,
        positions: PairPositions {
            first_picture: first_picture_payload,
            first_coding: first_coding_payload,
            second_picture: second_picture_payload,
            second_coding: second_coding_payload,
        },
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirstFieldBoundary {
    Eof,
    SequenceEnd,
    Group,
    SequenceHeader,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BoundaryFixture {
    pub bytes: Vec<u8>,
    pub boundary_prefix: u64,
}

/// Builds one complete first I field followed by the selected forbidden pair
/// boundary. EOF records the byte position immediately after the field slice.
pub fn first_field_boundary(boundary: FirstFieldBoundary) -> BoundaryFixture {
    let mut bytes = sequence_prefix();
    append_parser_field(
        &mut bytes,
        0,
        LiteralCodingType::I,
        LiteralFieldParity::Top,
        FieldFlags::default(),
    );
    let boundary_prefix = u64::try_from(bytes.len()).expect("fixture length fits u64");
    match boundary {
        FirstFieldBoundary::Eof => {}
        FirstFieldBoundary::SequenceEnd => {
            append_unit(&mut bytes, 0xb7, &[]);
        }
        FirstFieldBoundary::Group => {
            append_unit(&mut bytes, 0xb8, &[]);
        }
        FirstFieldBoundary::SequenceHeader => {
            append_unit(&mut bytes, 0xb3, &sequence_header());
        }
    }
    BoundaryFixture {
        bytes,
        boundary_prefix,
    }
}

/// Returns a complete first I field without a second-field boundary.
pub fn neutral_first_i_field(first: LiteralFieldParity) -> Vec<u8> {
    let mut bytes = sequence_prefix();
    append_unit(&mut bytes, 0x00, &picture_header(0, LiteralCodingType::I));
    append_unit(
        &mut bytes,
        0xb5,
        &field_coding_extension(LiteralCodingType::I, first, FieldFlags::default()),
    );
    append_unit(&mut bytes, 0x01, &neutral_i_slice());
    bytes
}

fn sequence_prefix() -> Vec<u8> {
    sequence_prefix_with_low_delay(false)
}

fn sequence_prefix_with_low_delay(low_delay: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    append_unit(&mut bytes, 0xb3, &sequence_header());
    append_unit(&mut bytes, 0xb5, &sequence_extension(low_delay));
    bytes
}

fn sequence_header() -> Vec<u8> {
    headers::sequence_header(16, 32)
}

fn sequence_extension(low_delay: bool) -> Vec<u8> {
    headers::sequence_extension(false, low_delay)
}

fn picture_header(temporal_reference: u16, coding_type: LiteralCodingType) -> Vec<u8> {
    headers::picture_header(temporal_reference, coding_type.syntax_value())
}

fn field_coding_extension(
    coding_type: LiteralCodingType,
    parity: LiteralFieldParity,
    flags: FieldFlags,
) -> Vec<u8> {
    let f_codes = match coding_type {
        LiteralCodingType::I if !flags.concealment_motion_vectors => [15; 4],
        LiteralCodingType::I | LiteralCodingType::P => [1, 1, 15, 15],
        LiteralCodingType::B => [1; 4],
    };
    headers::coding_extension(
        f_codes,
        parity.picture_structure(),
        [
            flags.top_field_first,
            flags.frame_pred_frame_dct,
            flags.concealment_motion_vectors,
            false,
            false,
            false,
            flags.repeat_first_field,
            flags.chroma_420_type,
            flags.progressive_frame,
        ],
    )
}

fn frame_i_coding_extension() -> Vec<u8> {
    headers::coding_extension(
        [15; 4],
        3,
        [true, false, false, false, false, false, false, false, false],
    )
}

fn parser_slice() -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(8, 5); // quantiser_scale_code
    bits.push_checked(0, 1); // extra_bit_slice
    bits.push_checked(1, 1); // first macroblock_address_increment prefix bit
    bits.finish_padded()
}

fn neutral_i_slice() -> Vec<u8> {
    solid_i_slice(128)
}

fn solid_i_slice(sample: u8) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(8, 5); // quantiser_scale_code
    bits.push_checked(0, 1); // extra_bit_slice
    bits.push_checked(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push_checked(1, 1); // I macroblock_type = intra, Table B.2
    push_solid_intra_blocks(&mut bits, sample);
    bits.finish_padded()
}

fn solid_p_intra_slice(sample: u8) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(8, 5); // quantiser_scale_code
    bits.push_checked(0, 1); // extra_bit_slice
    bits.push_checked(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push_checked(0b00011, 5); // P macroblock_type = intra, Table B.3
    push_solid_intra_blocks(&mut bits, sample);
    bits.finish_padded()
}

fn concealment_i_slice(selector: LiteralFieldParity, marker: bool) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(8, 5); // quantiser_scale_code
    bits.push_checked(0, 1); // extra_bit_slice
    bits.push_checked(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push_checked(1, 1); // I macroblock_type = intra, Table B.2
    push_zero_field_concealment(&mut bits, selector, marker);
    push_solid_intra_blocks(&mut bits, 128);
    bits.finish_padded()
}

fn concealment_predicted_intra_slice(selector: LiteralFieldParity, marker: bool) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(8, 5); // quantiser_scale_code
    bits.push_checked(0, 1); // extra_bit_slice
    bits.push_checked(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push_checked(0b00011, 5); // P/B macroblock_type = intra, Tables B.3/B.4
    push_zero_field_concealment(&mut bits, selector, marker);
    push_solid_intra_blocks(&mut bits, 128);
    bits.finish_padded()
}

fn push_zero_field_concealment(bits: &mut FixtureBits, selector: LiteralFieldParity, marker: bool) {
    bits.push_checked(u32::from(selector == LiteralFieldParity::Bottom), 1);
    bits.push_checked(1, 1); // horizontal motion_code = 0, Table B.10
    bits.push_checked(1, 1); // vertical motion_code = 0, Table B.10
    bits.push_checked(u32::from(marker), 1);
}

fn push_solid_intra_blocks(bits: &mut FixtureBits, sample: u8) {
    match sample {
        128 => bits.push_checked(0b100, 3), // dct_dc_size_luminance = 0, Table B.12
        160 => {
            bits.push_checked(0b1_1110, 5); // dct_dc_size_luminance = 6, Table B.12
            bits.push_checked(0b10_0000, 6); // positive differential +32
        }
        _ => panic!("literal solid fixture supports samples 128 and 160"),
    }
    bits.push_checked(0b10, 2); // end_of_block, Table B.14
    for _ in 1..4 {
        bits.push_checked(0b100, 3); // dct_dc_size_luminance = 0, Table B.12
        bits.push_checked(0b10, 2); // end_of_block, Table B.14
    }
    for _ in 0..2 {
        match sample {
            128 => bits.push_checked(0b00, 2), // dct_dc_size_chrominance = 0, Table B.13
            160 => {
                bits.push_checked(0b11_1110, 6); // dct_dc_size_chrominance = 6, Table B.13
                bits.push_checked(0b10_0000, 6); // positive differential +32
            }
            _ => unreachable!("sample was validated by the luma literal"),
        }
        bits.push_checked(0b10, 2); // end_of_block, Table B.14
    }
}

fn p_field_slice(motion: FieldMotion) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(8, 5); // quantiser_scale_code
    bits.push_checked(0, 1); // extra_bit_slice
    bits.push_checked(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push_checked(0b001, 3); // forward motion, no pattern, Table B.3
    match motion {
        FieldMotion::Field(parity) => {
            bits.push_checked(0b01, 2); // field-based field_motion_type, Table 6-18
            push_zero_selected_field_motion(&mut bits, parity);
        }
        FieldMotion::SixteenByEight(parities) => {
            bits.push_checked(0b10, 2); // 16x8 field_motion_type, Table 6-18
            for parity in parities {
                push_zero_selected_field_motion(&mut bits, parity);
            }
        }
        FieldMotion::DualPrime(destination) => {
            bits.push_checked(0b11, 2); // dual-prime field_motion_type, Table 6-18
            bits.push_checked(1, 1); // horizontal motion_code = 0, Table B.10
            bits.push_checked(0, 1); // horizontal dmvector = 0, Table B.11
            bits.push_checked(1, 1); // vertical motion_code = 0, Table B.10
            match destination {
                LiteralFieldParity::Top => bits.push_checked(0b10, 2), // +1 cancels e = -1
                LiteralFieldParity::Bottom => bits.push_checked(0b11, 2), // -1 cancels e = +1
            }
        }
    }
    bits.finish_padded()
}

fn b_backward_field_slice(parity: LiteralFieldParity) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(8, 5); // quantiser_scale_code
    bits.push_checked(0, 1); // extra_bit_slice
    bits.push_checked(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push_checked(0b010, 3); // backward motion, no pattern, Table B.4
    bits.push_checked(0b01, 2); // field-based field_motion_type, Table 6-18
    push_zero_selected_field_motion(&mut bits, parity);
    bits.finish_padded()
}

fn b_backward_16x8_field_slice(parity: LiteralFieldParity) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(8, 5); // quantiser_scale_code
    bits.push_checked(0, 1); // extra_bit_slice
    bits.push_checked(1, 1); // macroblock_address_increment = 1, Table B.1
    bits.push_checked(0b010, 3); // backward motion, no pattern, Table B.4
    bits.push_checked(0b10, 2); // 16x8 field_motion_type, Table 6-18
    push_zero_selected_field_motion(&mut bits, parity);
    push_zero_selected_field_motion(&mut bits, parity);
    bits.finish_padded()
}

fn push_zero_selected_field_motion(bits: &mut FixtureBits, parity: LiteralFieldParity) {
    bits.push_checked(u32::from(parity == LiteralFieldParity::Bottom), 1);
    bits.push_checked(1, 1); // horizontal motion_code = 0, Table B.10
    bits.push_checked(1, 1); // vertical motion_code = 0, Table B.10
}

fn append_solid_i_i_pair(
    bytes: &mut Vec<u8>,
    temporal_reference: u16,
    first: LiteralFieldParity,
    first_sample: u8,
    second_sample: u8,
) {
    for (parity, sample) in [(first, first_sample), (first.opposite(), second_sample)] {
        append_unit(
            bytes,
            0x00,
            &picture_header(temporal_reference, LiteralCodingType::I),
        );
        append_unit(
            bytes,
            0xb5,
            &field_coding_extension(LiteralCodingType::I, parity, FieldFlags::default()),
        );
        append_unit(bytes, 0x01, &solid_i_slice(sample));
    }
}

fn append_p_p_field_pair(bytes: &mut Vec<u8>, temporal_reference: u16, first: LiteralFieldParity) {
    for parity in [first, first.opposite()] {
        append_unit(
            bytes,
            0x00,
            &picture_header(temporal_reference, LiteralCodingType::P),
        );
        append_unit(
            bytes,
            0xb5,
            &field_coding_extension(LiteralCodingType::P, parity, FieldFlags::default()),
        );
        append_unit(bytes, 0x01, &p_field_slice(FieldMotion::Field(parity)));
    }
}

fn append_parser_field(
    bytes: &mut Vec<u8>,
    temporal_reference: u16,
    coding_type: LiteralCodingType,
    parity: LiteralFieldParity,
    flags: FieldFlags,
) -> u64 {
    let picture_payload = append_unit(
        bytes,
        0x00,
        &picture_header(temporal_reference, coding_type),
    );
    append_unit(
        bytes,
        0xb5,
        &field_coding_extension(coding_type, parity, flags),
    );
    append_unit(bytes, 0x01, &parser_slice());
    picture_payload
}

fn last_coding_payload(bytes: &[u8]) -> u64 {
    let prefix = bytes
        .windows(5)
        .enumerate()
        .rev()
        .find_map(|(offset, window)| {
            (window[..4] == [0, 0, 1, 0xb5] && window[4] >> 4 == 8).then_some(offset)
        })
        .expect("field fixture contains a picture-coding extension");
    u64::try_from(prefix + 4).expect("fixture offset fits u64")
}

fn overwrite_picture_structure(bytes: &mut [u8], coding_payload: u64, parity: LiteralFieldParity) {
    overwrite_bits(
        bytes,
        usize::try_from(coding_payload).unwrap() * 8 + 22,
        parity.picture_structure(),
        2,
    );
}

fn overwrite_bits(bytes: &mut [u8], bit_offset: usize, value: u32, width: usize) {
    for index in 0..width {
        let absolute = bit_offset + index;
        let mask = 1 << (7 - absolute % 8);
        bytes[absolute / 8] &= !mask;
        let shift = width - index - 1;
        if value & (1 << shift) != 0 {
            bytes[absolute / 8] |= mask;
        }
    }
}

/// Builds I/I, P/P, and B/B fields with intra and residual-bearing macroblocks.
/// The first macroblock of each row is intra. The remaining P macroblocks use
/// field prediction; B macroblocks use bidirectional 16x8 prediction. All six
/// residual blocks contain two coefficients, from H.262 Tables B.3, B.4, B.9,
/// and B.14. Dimensions also permit the same fixture to exercise DVD-size rows
/// in a hardware measurement, without external media.
pub fn kernel_field_stream(first: LiteralFieldParity, width: u16, height: u16) -> Vec<u8> {
    assert!(width >= 32 && width.is_multiple_of(16));
    assert!(height >= 32 && height.is_multiple_of(32));
    let mut bytes = sequence_prefix();
    overwrite_bits(&mut bytes, 32, u32::from(width), 12);
    overwrite_bits(&mut bytes, 44, u32::from(height), 12);
    for (kind, temporal) in [
        (LiteralCodingType::I, 0),
        (LiteralCodingType::P, 2),
        (LiteralCodingType::B, 1),
    ] {
        for parity in [first, first.opposite()] {
            append_unit(&mut bytes, 0x00, &picture_header(temporal, kind));
            append_unit(
                &mut bytes,
                0xb5,
                &field_coding_extension(kind, parity, FieldFlags::default()),
            );
            for row in 0..height / 32 {
                let mut bits = FixtureBits::default();
                bits.push_checked(8, 5);
                bits.push_checked(0, 1);
                for column in 0..width / 16 {
                    bits.push_checked(1, 1); // macroblock_address_increment = 1
                    if kind == LiteralCodingType::I || column == 0 {
                        if kind == LiteralCodingType::I {
                            bits.push_checked(1, 1); // intra, Table B.2
                        } else {
                            bits.push_checked(0b00011, 5); // intra, Tables B.3/B.4
                        }
                        push_solid_intra_blocks(&mut bits, 128);
                    } else {
                        match kind {
                            LiteralCodingType::P => {
                                bits.push_checked(1, 1); // forward + pattern, Table B.3
                                bits.push_checked(0b01, 2); // field prediction
                                push_zero_selected_field_motion(&mut bits, parity);
                            }
                            LiteralCodingType::B => {
                                bits.push_checked(0b11, 2); // bidirectional + pattern, Table B.4
                                bits.push_checked(0b10, 2); // 16x8 prediction
                                for _ in 0..4 {
                                    push_zero_selected_field_motion(&mut bits, parity);
                                }
                            }
                            LiteralCodingType::I => unreachable!(),
                        }
                        bits.push_checked(0b00_1100, 6); // coded_block_pattern = 63, Table B.9
                        for _ in 0..6 {
                            bits.push_checked(0b10, 2); // first coefficient: run 0, level +1
                            bits.push_checked(0b00_0001, 6); // escape, Table B.14
                            bits.push_checked(0, 6); // run 0
                            bits.push_checked(0xffe, 12); // signed level -2
                            bits.push_checked(0b10, 2); // end_of_block
                        }
                    }
                }
                append_unit(
                    &mut bytes,
                    u8::try_from(row + 1).unwrap(),
                    &bits.finish_padded(),
                );
            }
        }
    }
    append_unit(&mut bytes, 0xb7, &[]);
    bytes
}

// Assemble two independently specified fields; slice payloads remain literal.
fn pair(
    mut bytes: Vec<u8>,
    temporal: [u16; 2],
    types: [LiteralCodingType; 2],
    first: LiteralFieldParity,
    flags: [FieldFlags; 2],
    slices: [Vec<Vec<u8>>; 2],
) -> PredictedPairFixture {
    let mut pictures = [0; 2];
    let mut coding = [0; 2];
    let mut second_slice_payload = 0;
    for (index, (parity, field_slices)) in [first, first.opposite()]
        .into_iter()
        .zip(slices)
        .enumerate()
    {
        pictures[index] = append_unit(
            &mut bytes,
            0x00,
            &picture_header(temporal[index], types[index]),
        );
        coding[index] = append_unit(
            &mut bytes,
            0xb5,
            &field_coding_extension(types[index], parity, flags[index]),
        );
        for (row, slice) in field_slices.iter().enumerate() {
            second_slice_payload = append_unit(&mut bytes, u8::try_from(row + 1).unwrap(), slice);
        }
    }
    append_unit(&mut bytes, 0xb7, &[]);
    PredictedPairFixture {
        bytes,
        positions: PairPositions {
            first_picture: pictures[0],
            first_coding: coding[0],
            second_picture: pictures[1],
            second_coding: coding[1],
        },
        second_slice_payload,
    }
}

impl From<PredictedPairFixture> for PairFixture {
    fn from(fixture: PredictedPairFixture) -> Self {
        Self {
            bytes: fixture.bytes,
            positions: fixture.positions,
        }
    }
}

fn concealed_pair(
    first: LiteralFieldParity,
    coding_type: LiteralCodingType,
    second_marker: bool,
) -> ConcealmentFixture {
    let mut bytes = sequence_prefix();
    if coding_type != LiteralCodingType::I {
        append_solid_i_i_pair(&mut bytes, 0, first, 128, 160);
    }
    if coding_type == LiteralCodingType::B {
        append_p_p_field_pair(&mut bytes, 2, first);
    }
    let (slice, temporal, second_marker_bit): (fn(LiteralFieldParity, bool) -> Vec<u8>, _, _) =
        if coding_type == LiteralCodingType::I {
            (concealment_i_slice, 0, 11)
        } else {
            (concealment_predicted_intra_slice, 1, 15)
        };
    let flags = FieldFlags {
        concealment_motion_vectors: true,
        ..FieldFlags::default()
    };
    let fixture = pair(
        bytes,
        [temporal; 2],
        [coding_type; 2],
        first,
        [flags; 2],
        [
            vec![slice(first, true)],
            vec![slice(first.opposite(), second_marker)],
        ],
    );
    ConcealmentFixture {
        bytes: fixture.bytes,
        positions: fixture.positions,
        second_slice_payload: fixture.second_slice_payload,
        second_marker_bit,
    }
}
