use crate::literals::*;

use crate::support;
use crate::support::fixture_bits;
use fixture_bits::FixtureBits;

use dvd_p4_mpeg2::{
    DecodeError, MalformedError, MalformedKind, SequenceParameters, StartCodeUnit, SyntaxContext,
    SyntaxField, parse_intra_slice_start, parse_slice_header,
};

fn direct_unit(code: u8, payload: &[u8]) -> StartCodeUnit<'_> {
    support::direct_unit(code, 100, payload)
}

fn parameters(width: u16, height: u16) -> SequenceParameters {
    support::sequence_parameters(width, height, true)
}

fn slice_prefix(bits: &mut FixtureBits) {
    bits.push(8, 5);
    bits.push(0, 1);
}

const ADDRESS_FIXTURES: &[(u32, u8, u16)] = &[
    (0b1, 1, 1),
    (0b011, 3, 2),
    (0b010, 3, 3),
    (0b0011, 4, 4),
    (0b0010, 4, 5),
    (0b00011, 5, 6),
    (0b00010, 5, 7),
    (0b000_0111, 7, 8),
    (0b000_0110, 7, 9),
    (0b0000_1011, 8, 10),
    (0b0000_1010, 8, 11),
    (0b0000_1001, 8, 12),
    (0b0000_1000, 8, 13),
    (0b0000_0111, 8, 14),
    (0b0000_0110, 8, 15),
    (0b00_0001_0111, 10, 16),
    (0b00_0001_0110, 10, 17),
    (0b00_0001_0101, 10, 18),
    (0b00_0001_0100, 10, 19),
    (0b00_0001_0011, 10, 20),
    (0b00_0001_0010, 10, 21),
    (0b000_0010_0011, 11, 22),
    (0b000_0010_0010, 11, 23),
    (0b000_0010_0001, 11, 24),
    (0b000_0010_0000, 11, 25),
    (0b000_0001_1111, 11, 26),
    (0b000_0001_1110, 11, 27),
    (0b000_0001_1101, 11, 28),
    (0b000_0001_1100, 11, 29),
    (0b000_0001_1011, 11, 30),
    (0b000_0001_1010, 11, 31),
    (0b000_0001_1001, 11, 32),
    (0b000_0001_1000, 11, 33),
];

#[test]
fn matches_every_independently_transcribed_address_code() {
    for &(code, bit_len, expected) in ADDRESS_FIXTURES {
        let mut bits = FixtureBits::default();
        slice_prefix(&mut bits);
        bits.push(code, bit_len);
        bits.push(1, 1);
        let payload = bits.finish_padded();
        let unit = direct_unit(0x01, &payload);
        let slice = parse_slice_header(unit, 576).expect("valid slice prefix");
        let start = parse_intra_slice_start(unit, slice, parameters(720, 576))
            .expect("independent address code must parse");
        assert_eq!(start.macroblock.address_increment, expected);
        assert_eq!(start.macroblock.column, expected - 1);
    }
}

#[test]
fn initializes_predictors_and_positions_the_first_macroblock() {
    let mut bits = FixtureBits::default();
    slice_prefix(&mut bits);
    bits.push(0b010, 3);
    bits.push(1, 1);
    let payload = bits.finish_padded();
    let unit = direct_unit(0x02, &payload);
    let slice = parse_slice_header(unit, 576).expect("valid independent slice header");
    let start = parse_intra_slice_start(unit, slice, parameters(720, 576))
        .expect("valid first intra macroblock");

    assert_eq!(start.macroblock_width, 45);
    assert_eq!(start.macroblock_row, 1);
    assert_eq!(start.macroblock.address_increment, 3);
    assert_eq!(start.macroblock.address, 47);
    assert_eq!(start.macroblock.column, 2);
    assert_eq!(start.macroblock.quantizer_scale_code, 8);
    assert!(!start.macroblock.quantizer_updated);
    assert_eq!(start.macroblock.block_bit_offset, 10);
    assert_eq!(start.previous_macroblock_address, 47);
    assert_eq!(start.dc_predictors, [128; 3]);
}

#[test]
fn parses_escape_and_macroblock_quantizer_modes() {
    let mut escaped = FixtureBits::default();
    slice_prefix(&mut escaped);
    escaped.push(0b000_0000_1000, 11);
    escaped.push(1, 1);
    escaped.push(1, 1);
    let escaped_payload = escaped.finish_padded();
    let escaped_unit = direct_unit(0x01, &escaped_payload);
    let escaped_slice = parse_slice_header(escaped_unit, 576).expect("valid slice header");
    let start = parse_intra_slice_start(escaped_unit, escaped_slice, parameters(720, 576))
        .expect("escape plus increment one selects column 33");
    assert_eq!(start.macroblock.address_increment, 34);
    assert_eq!(start.macroblock.column, 33);

    let mut quantized = FixtureBits::default();
    slice_prefix(&mut quantized);
    quantized.push(1, 1);
    quantized.push(0b01, 2);
    quantized.push(12, 5);
    let quantized_payload = quantized.finish_padded();
    let quantized_unit = direct_unit(0x01, &quantized_payload);
    let quantized_slice = parse_slice_header(quantized_unit, 576).expect("valid slice header");
    let start = parse_intra_slice_start(quantized_unit, quantized_slice, parameters(720, 576))
        .expect("valid quantized intra mode");
    assert!(start.macroblock.quantizer_updated);
    assert_eq!(start.macroblock.quantizer_scale_code, 12);
    assert_eq!(start.macroblock.block_bit_offset, 14);
}

#[test]
fn distinguishes_truncated_and_invalid_macroblock_vlcs() {
    let truncated_payload = [0b0100_0000];
    let truncated_unit = direct_unit(0x01, &truncated_payload);
    let slice = parse_slice_header(truncated_unit, 576).expect("slice prefix is complete");
    let error = parse_intra_slice_start(truncated_unit, slice, parameters(720, 576))
        .expect_err("00 remains a valid but truncated address prefix");
    assert!(matches!(error, DecodeError::Incomplete(_)));
    assert_eq!(error.position(), pos(100, 6));

    let mut invalid_mode = FixtureBits::default();
    slice_prefix(&mut invalid_mode);
    invalid_mode.push(1, 1);
    invalid_mode.push(0, 2);
    invalid_mode.push(0, 7);
    let invalid_payload = invalid_mode.finish_padded();
    let invalid_unit = direct_unit(0x01, &invalid_payload);
    let slice = parse_slice_header(invalid_unit, 576).expect("slice prefix is complete");
    assert_eq!(
        parse_intra_slice_start(invalid_unit, slice, parameters(720, 576)),
        Err(malformed(
            pos(100, 7),
            SyntaxContext::Macroblock,
            MalformedKind::InvalidVlc {
                field: SyntaxField::MacroblockType,
                examined_bits: 2,
            }
        ))
    );
}

#[test]
fn rejects_an_address_beyond_the_slice_row() {
    let mut bits = FixtureBits::default();
    slice_prefix(&mut bits);
    bits.push(0b000_0000_1000, 11);
    bits.push(0b0000_1000, 8);
    bits.push(1, 1);
    let payload = bits.finish_padded();
    let unit = direct_unit(0x01, &payload);
    let slice = parse_slice_header(unit, 576).expect("valid slice prefix");
    let error = parse_intra_slice_start(unit, slice, parameters(720, 576))
        .expect_err("increment 46 exceeds a 45-macroblock row");
    assert!(matches!(
        error,
        DecodeError::Malformed(MalformedError {
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::ValueOutOfRange {
                field: SyntaxField::MacroblockAddressIncrement,
                minimum: 1,
                maximum: 45,
                actual: 46,
            },
            ..
        })
    ));
}

#[test]
fn rejects_a_zero_macroblock_quantizer_at_its_bit_position() {
    let mut bits = FixtureBits::default();
    slice_prefix(&mut bits);
    bits.push(1, 1);
    bits.push(0b01, 2);
    bits.push(0, 5);
    let payload = bits.finish_padded();
    let unit = direct_unit(0x01, &payload);
    let slice = parse_slice_header(unit, 576).expect("valid slice prefix");
    assert_eq!(
        parse_intra_slice_start(unit, slice, parameters(720, 576)),
        Err(malformed(
            pos(101, 1),
            SyntaxContext::Macroblock,
            MalformedKind::ZeroValue {
                field: SyntaxField::QuantizerScaleCode,
            }
        ))
    );
}
