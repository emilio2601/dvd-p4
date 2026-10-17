use crate::literals::*;
use support::direct_unit;

use crate::support;
use crate::support::fixture_bits;
use fixture_bits::FixtureBits;

use dvd_p4_mpeg2::{
    DecodeError, FrameRate, MalformedKind, PictureCodingExtension, PictureCodingType,
    PictureHeader, PictureStructure, SequenceParameters, StreamPosition, SyntaxContext,
    SyntaxField, parse_group_header, parse_picture_coding_extension, parse_picture_header,
    parse_slice_header, validate_group_header,
    validate_picture_subset as validate_picture_subset_with_sequence,
};

fn progressive_sequence() -> SequenceParameters {
    support::sequence_parameters(16, 16, true)
}

fn validate_picture_subset(
    picture: &PictureHeader,
    coding: &PictureCodingExtension,
) -> Result<(), DecodeError> {
    validate_picture_subset_with_sequence(picture, coding, progressive_sequence())
}

fn group_payload(drop_frame: bool, hours: u8) -> Vec<u8> {
    bits(&[
        (u32::from(drop_frame), 1),
        (u32::from(hours), 5),
        (34, 6),
        (1, 1),
        (56, 6),
        (20, 6),
        (1, 1),
        (0, 1),
    ])
}

fn picture_payload(coding_type: u8) -> Vec<u8> {
    support::headers::picture_header(7, u32::from(coding_type))
}

// H.262 (02/2000), 6.2.3.1: nine one-bit picture controls in wire order.
fn coding_payload(f_codes: [u32; 4], controls: u32, composite: bool) -> Vec<u8> {
    let mut fields = vec![(8, 4)];
    fields.extend(f_codes.map(|value| (value, 4)));
    fields.extend([(0, 2), (3, 2), (controls, 9), (u32::from(composite), 1)]);
    if composite {
        fields.extend([(1, 1), (5, 3), (1, 1), (73, 7), (201, 8)]);
    }
    bits(&fields)
}
const FRAME_CONTROLS: u32 = 0b010_000_011;

fn parsed_picture(coding_type: u8) -> PictureHeader {
    parse_picture_header(direct_unit(0x00, 200, &picture_payload(coding_type))).unwrap()
}
fn parsed_coding(f_codes: [u32; 4], controls: u32) -> PictureCodingExtension {
    parse_picture_coding_extension(direct_unit(
        0xb5,
        210,
        &coding_payload(f_codes, controls, false),
    ))
    .unwrap()
}

#[test]
fn validates_progressive_repeat_first_field_combinations() {
    let picture_bytes = picture_payload(1);
    let picture =
        parse_picture_header(direct_unit(0x00, 12, &picture_bytes)).expect("valid I-picture");

    let payload = coding_payload([15; 4], FRAME_CONTROLS, false);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &payload))
        .expect("valid picture-coding syntax");
    validate_picture_subset(&picture, &coding).expect("single-frame presentation is supported");

    for top_field_first in [false, true] {
        let payload = coding_payload(
            [15; 4],
            FRAME_CONTROLS | (u32::from(top_field_first) << 8) | 4,
            false,
        );
        let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &payload))
            .expect("valid picture-coding syntax");
        assert_eq!(
            validate_picture_subset(&picture, &coding),
            Err(malformed(
                pos(23, 6),
                SyntaxContext::PictureSubset,
                MalformedKind::ExpectedValue {
                    field: SyntaxField::RepeatFirstField,
                    expected: 0,
                    actual: 1,
                }
            ))
        );
    }

    let payload = coding_payload([15; 4], FRAME_CONTROLS | 0b100_000_000, false);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &payload))
        .expect("valid picture-coding syntax");
    assert_eq!(
        validate_picture_subset(&picture, &coding),
        Err(malformed(
            StreamPosition::byte(23),
            SyntaxContext::PictureSubset,
            MalformedKind::ExpectedValue {
                field: SyntaxField::TopFieldFirst,
                expected: 0,
                actual: 1,
            }
        ))
    );
}

#[test]
fn accepts_non_linear_quantizer_scale_for_the_intra_subset() {
    let picture_bytes = picture_payload(1);
    let picture =
        parse_picture_header(direct_unit(0x00, 12, &picture_bytes)).expect("valid I-picture");
    let coding_bytes = coding_payload([15; 4], FRAME_CONTROLS | 0b000_100_000, false);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &coding_bytes))
        .expect("valid non-linear picture-coding extension");

    assert!(coding.flags.q_scale_type());
    validate_picture_subset(&picture, &coding)
        .expect("non-linear scale is supported for progressive 4:2:0 I-pictures");
}

#[test]
fn accepts_all_intra_coefficient_coding_controls() {
    let picture_bytes = picture_payload(1);
    let picture =
        parse_picture_header(direct_unit(0x00, 12, &picture_bytes)).expect("valid I-picture");

    for precision in 0_u8..=3 {
        let mut coding_bytes = coding_payload([15; 4], FRAME_CONTROLS, false);
        coding_bytes[2] = (coding_bytes[2] & 0xf3) | (precision << 2);
        coding_bytes[3] |= 0x0c;
        let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &coding_bytes))
            .expect("valid picture-coding extension");

        assert_eq!(coding.intra_dc_precision.syntax_value(), precision);
        assert!(coding.flags.intra_vlc_format());
        assert!(coding.flags.alternate_scan());
        validate_picture_subset(&picture, &coding)
            .expect("all intra coefficient coding controls are supported");
    }
}

fn slice_payload(quantizer_scale_code: u8, with_extension: bool) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push_checked(u32::from(quantizer_scale_code), 5);
    bits.push_checked(u32::from(with_extension), 1);
    if with_extension {
        bits.push_checked(1, 1);
        bits.push_checked(1, 1);
        bits.push_checked(42, 6);
        bits.push_checked(1, 1);
        bits.push_checked(0xaa, 8);
        bits.push_checked(0, 1);
    }
    bits.push_checked(1, 1);
    bits.finish_padded()
}

#[test]
fn parses_and_validates_independent_progressive_intra_headers() {
    let group_bytes = group_payload(false, 12);
    let group = parse_group_header(direct_unit(0xb8, 4, &group_bytes)).expect("valid group");
    assert_eq!(group.time_code.hours, 12);
    assert_eq!(group.time_code.minutes, 34);
    assert_eq!(group.time_code.seconds, 56);
    assert_eq!(group.time_code.pictures, 20);
    assert!(group.closed_gop);
    assert!(!group.broken_link);
    validate_group_header(&group, FrameRate::Fps25).expect("non-drop PAL time code");

    let picture_bytes = picture_payload(1);
    let picture =
        parse_picture_header(direct_unit(0x00, 12, &picture_bytes)).expect("valid picture");
    assert_eq!(picture.temporal_reference, 7);
    assert_eq!(picture.coding_type, PictureCodingType::I);
    assert_eq!(picture.vbv_delay, 0xffff);
    assert_eq!(picture.extra_information_bytes, 0);

    let coding_bytes = coding_payload([15; 4], FRAME_CONTROLS, false);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &coding_bytes))
        .expect("valid picture-coding extension");
    assert_eq!(coding.f_code, [[15, 15], [15, 15]]);
    assert_eq!(coding.picture_structure, PictureStructure::Frame);
    assert!(coding.flags.frame_pred_frame_dct());
    assert!(coding.flags.chroma_420_type());
    assert!(coding.flags.progressive_frame());
    assert!(!coding.flags.alternate_scan());
    validate_picture_subset(&picture, &coding).expect("initial picture subset");

    let slice_bytes = slice_payload(8, false);
    let slice =
        parse_slice_header(direct_unit(0x01, 29, &slice_bytes), 576).expect("valid slice header");
    assert_eq!(slice.macroblock_row, 0);
    assert_eq!(slice.quantizer_scale_code, 8);
    assert_eq!(slice.macroblock_bit_offset, 6);
}

#[test]
fn consumes_optional_composite_and_slice_extension_metadata() {
    let coding_bytes = coding_payload([15; 4], FRAME_CONTROLS, true);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 40, &coding_bytes))
        .expect("valid composite metadata");
    let composite = coding
        .composite_display
        .expect("composite metadata present");
    assert!(composite.v_axis);
    assert_eq!(composite.field_sequence, 5);
    assert!(composite.sub_carrier);
    assert_eq!(composite.burst_amplitude, 73);
    assert_eq!(composite.sub_carrier_phase, 201);

    let slice_bytes = slice_payload(12, true);
    let slice = parse_slice_header(direct_unit(0x03, 60, &slice_bytes), 576)
        .expect("valid slice extension metadata");
    assert_eq!(slice.macroblock_row, 2);
    assert!(slice.intra_slice);
    assert_eq!(slice.slice_picture_id, Some(42));
    assert_eq!(slice.extra_information_bytes, 1);
    assert_eq!(slice.macroblock_bit_offset, 24);
}

#[test]
fn reports_group_constraints_at_the_signalled_bits() {
    let bad_hours = group_payload(false, 24);
    assert_eq!(
        parse_group_header(direct_unit(0xb8, 100, &bad_hours)),
        Err(malformed(
            pos(100, 1),
            SyntaxContext::GroupHeader,
            MalformedKind::ReservedValue {
                field: SyntaxField::TimeCodeHours,
                value: 24,
            }
        ))
    );

    let drop_frame = group_payload(true, 12);
    let group = parse_group_header(direct_unit(0xb8, 100, &drop_frame)).expect("valid syntax");
    assert_eq!(
        validate_group_header(&group, FrameRate::Fps25),
        Err(malformed(
            StreamPosition::byte(100),
            SyntaxContext::GroupHeader,
            MalformedKind::ExpectedValue {
                field: SyntaxField::DropFrameFlag,
                expected: 0,
                actual: 1,
            }
        ))
    );
}

#[test]
fn distinguishes_malformed_picture_syntax_from_supported_b_pictures() {
    let reserved_type = picture_payload(0);
    assert_eq!(
        parse_picture_header(direct_unit(0x00, 200, &reserved_type)),
        Err(malformed(
            pos(201, 2),
            SyntaxContext::PictureHeader,
            MalformedKind::ReservedValue {
                field: SyntaxField::PictureCodingType,
                value: 0,
            }
        ))
    );

    let b_bytes = picture_payload(3);
    let b_picture = parse_picture_header(direct_unit(0x00, 200, &b_bytes)).expect("valid B header");
    let coding_bytes = coding_payload([15; 4], FRAME_CONTROLS, false);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 210, &coding_bytes))
        .expect("valid extension");
    validate_picture_subset(&b_picture, &coding)
        .expect("B pictures with both motion directions unused are valid syntax");
}

#[test]
fn rejects_reserved_motion_range_and_zero_slice_quantizer() {
    let coding_bytes = coding_payload([0, 15, 15, 15], FRAME_CONTROLS, false);
    assert_eq!(
        parse_picture_coding_extension(direct_unit(0xb5, 300, &coding_bytes)),
        Err(malformed(
            pos(300, 4),
            SyntaxContext::PictureCodingExtension,
            MalformedKind::ReservedValue {
                field: SyntaxField::FCode,
                value: 0,
            }
        ))
    );

    let slice_bytes = slice_payload(0, false);
    assert_eq!(
        parse_slice_header(direct_unit(0x01, 320, &slice_bytes), 576),
        Err(malformed(
            StreamPosition::byte(320),
            SyntaxContext::SliceHeader,
            MalformedKind::ZeroValue {
                field: SyntaxField::QuantizerScaleCode,
            }
        ))
    );
}

#[test]
fn every_truncated_fixed_header_is_incomplete() {
    let cases = [
        (0xb8, group_payload(false, 12)),
        (0x00, picture_payload(1)),
        (0xb5, coding_payload([15; 4], FRAME_CONTROLS, false)),
        (0x01, slice_payload(8, false)),
    ];
    for (code, payload) in cases {
        for length in 0..payload.len() {
            let result = match code {
                0xb8 => parse_group_header(direct_unit(code, 400, &payload[..length])).map(|_| ()),
                0x00 => {
                    parse_picture_header(direct_unit(code, 400, &payload[..length])).map(|_| ())
                }
                0xb5 => parse_picture_coding_extension(direct_unit(code, 400, &payload[..length]))
                    .map(|_| ()),
                _ => {
                    parse_slice_header(direct_unit(code, 400, &payload[..length]), 576).map(|_| ())
                }
            };
            assert!(
                matches!(result, Err(DecodeError::Incomplete(_))),
                "code {code:#04x}, length {length}: {result:?}"
            );
        }
    }
}

#[test]
fn validates_main_level_motion_ranges_and_intra_concealment() {
    use MalformedKind::{ExpectedValue, ValueOutOfRange};
    let concealment = FRAME_CONTROLS | 0b001_000_000;
    for (coding_type, controls) in [(1, concealment), (3, FRAME_CONTROLS)] {
        let picture = parsed_picture(coding_type);
        let coding = parsed_coding([8, 5, 15, 15], controls);
        assert_eq!(coding.flags.concealment_motion_vectors(), coding_type == 1);
        assert_eq!(validate_picture_subset(&picture, &coding), Ok(()));
    }
    for (coding_type, controls, f_codes, position, maximum, actual) in [
        (1, concealment, [15, 1, 15, 15], pos(210, 4), 8, 15),
        (3, FRAME_CONTROLS, [9, 5, 15, 15], pos(210, 4), 8, 9),
        (3, FRAME_CONTROLS, [8, 6, 15, 15], pos(211, 0), 5, 6),
        (3, FRAME_CONTROLS, [15, 15, 9, 5], pos(211, 4), 8, 9),
    ] {
        let kind = ValueOutOfRange {
            field: SyntaxField::FCode,
            minimum: 1,
            maximum,
            actual,
        };
        assert_eq!(
            validate_picture_subset(
                &parsed_picture(coding_type),
                &parsed_coding(f_codes, controls)
            ),
            Err(malformed(position, SyntaxContext::PictureSubset, kind))
        );
    }
    assert_eq!(
        validate_picture_subset(
            &parsed_picture(1),
            &parsed_coding([1, 1, 2, 15], concealment)
        ),
        Err(malformed(
            pos(211, 4),
            SyntaxContext::PictureSubset,
            ExpectedValue {
                field: SyntaxField::FCode,
                expected: 15,
                actual: 2
            }
        ))
    );
}
