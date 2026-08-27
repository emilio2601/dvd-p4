use dvd_p4_mpeg2::{
    AspectRatio, DecodeError, FrameRate, IntraQuantizerMatrix, MalformedError, MalformedKind,
    NonIntraQuantizerMatrix, PictureCodingExtension, PictureCodingType, PictureHeader,
    PictureStructure, SequenceParameters, StartCode, StartCodeUnit, StreamPosition, SyntaxContext,
    SyntaxField, parse_group_header, parse_picture_coding_extension, parse_picture_header,
    parse_slice_header, validate_group_header,
    validate_picture_subset as validate_picture_subset_with_sequence,
};

#[derive(Debug, Default)]
struct FixtureBits {
    bytes: Vec<u8>,
    bit_len: usize,
}

impl FixtureBits {
    fn push(&mut self, value: u32, width: u8) {
        assert!(width <= 32);
        if width < 32 {
            assert!(value < (1_u32 << width));
        }
        for shift in (0..width).rev() {
            if self.bit_len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if ((value >> shift) & 1) != 0 {
                self.bytes[self.bit_len / 8] |= 1_u8 << (7 - self.bit_len % 8);
            }
            self.bit_len += 1;
        }
    }

    fn finish_padded(mut self) -> Vec<u8> {
        while !self.bit_len.is_multiple_of(8) {
            self.push(0, 1);
        }
        self.bytes
    }
}

fn direct_unit(code: u8, payload_offset: u64, payload: &[u8]) -> StartCodeUnit<'_> {
    StartCodeUnit {
        start_code: StartCode {
            prefix_offset: payload_offset - 4,
            code,
            payload_offset,
        },
        payload,
    }
}

fn progressive_sequence() -> SequenceParameters {
    SequenceParameters {
        position: StreamPosition::byte(0),
        width: 16,
        height: 16,
        bit_rate_value: 1,
        vbv_buffer_size_value: 1,
        intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
        non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
        aspect_ratio: AspectRatio::Ratio4By3,
        progressive_sequence: true,
        frame_rate: FrameRate::Fps25,
        frame_rate_extension_n: 0,
        frame_rate_extension_d: 0,
        low_delay: false,
    }
}

fn validate_picture_subset(
    picture: &PictureHeader,
    coding: &PictureCodingExtension,
) -> Result<(), DecodeError> {
    validate_picture_subset_with_sequence(picture, coding, progressive_sequence())
}

fn group_payload(drop_frame: bool, hours: u8) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(u32::from(drop_frame), 1);
    bits.push(u32::from(hours), 5);
    bits.push(34, 6);
    bits.push(1, 1);
    bits.push(56, 6);
    bits.push(20, 6);
    bits.push(1, 1);
    bits.push(0, 1);
    bits.finish_padded()
}

fn picture_payload(coding_type: u8) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(7, 10);
    bits.push(u32::from(coding_type), 3);
    bits.push(0xffff, 16);
    if matches!(coding_type, 2 | 3) {
        bits.push(0, 1);
        bits.push(7, 3);
    }
    if coding_type == 3 {
        bits.push(0, 1);
        bits.push(7, 3);
    }
    bits.push(0, 1);
    bits.finish_padded()
}

fn coding_payload(first_f_code: u8, composite: bool) -> Vec<u8> {
    coding_payload_with_scale(first_f_code, composite, false)
}

fn coding_payload_with_scale(first_f_code: u8, composite: bool, non_linear_scale: bool) -> Vec<u8> {
    coding_payload_with_options(
        first_f_code,
        CodingOptions::scale(composite, non_linear_scale),
    )
}

fn coding_payload_with_presentation(
    first_f_code: u8,
    top_field_first: bool,
    repeat_first_field: bool,
) -> Vec<u8> {
    coding_payload_with_options(
        first_f_code,
        CodingOptions::presentation(top_field_first, repeat_first_field),
    )
}

#[derive(Clone, Copy, Debug)]
struct CodingOptions(u8);

impl CodingOptions {
    const COMPOSITE: u8 = 1 << 0;
    const NON_LINEAR_SCALE: u8 = 1 << 1;
    const TOP_FIELD_FIRST: u8 = 1 << 2;
    const REPEAT_FIRST_FIELD: u8 = 1 << 3;
    const CONCEALMENT: u8 = 1 << 4;

    fn scale(composite: bool, non_linear_scale: bool) -> Self {
        Self(
            (u8::from(composite) * Self::COMPOSITE)
                | (u8::from(non_linear_scale) * Self::NON_LINEAR_SCALE),
        )
    }

    fn presentation(top_field_first: bool, repeat_first_field: bool) -> Self {
        Self(
            (u8::from(top_field_first) * Self::TOP_FIELD_FIRST)
                | (u8::from(repeat_first_field) * Self::REPEAT_FIRST_FIELD),
        )
    }

    const fn concealment() -> Self {
        Self(Self::CONCEALMENT)
    }

    const fn contains(self, flag: u8) -> bool {
        self.0 & flag != 0
    }
}

fn coding_payload_with_options(first_f_code: u8, options: CodingOptions) -> Vec<u8> {
    coding_payload_with_f_codes_and_options([first_f_code, 15, 15, 15], options)
}

fn coding_payload_with_f_codes_and_options(f_codes: [u8; 4], options: CodingOptions) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(8, 4);
    for value in f_codes {
        bits.push(u32::from(value), 4);
    }
    bits.push(0, 2);
    bits.push(3, 2);
    for flag in [
        u32::from(options.contains(CodingOptions::TOP_FIELD_FIRST)),
        1,
        u32::from(options.contains(CodingOptions::CONCEALMENT)),
        u32::from(options.contains(CodingOptions::NON_LINEAR_SCALE)),
        0,
        0,
        u32::from(options.contains(CodingOptions::REPEAT_FIRST_FIELD)),
        1,
        1,
    ] {
        bits.push(flag, 1);
    }
    bits.push(u32::from(options.contains(CodingOptions::COMPOSITE)), 1);
    if options.contains(CodingOptions::COMPOSITE) {
        bits.push(1, 1);
        bits.push(5, 3);
        bits.push(1, 1);
        bits.push(73, 7);
        bits.push(201, 8);
    }
    bits.finish_padded()
}

#[test]
fn accepts_usable_forward_f_codes_for_intra_concealment_vectors() {
    let picture_bytes = picture_payload(1);
    let picture =
        parse_picture_header(direct_unit(0x00, 12, &picture_bytes)).expect("valid I-picture");
    let payload =
        coding_payload_with_f_codes_and_options([8, 5, 15, 15], CodingOptions::concealment());
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &payload))
        .expect("valid picture-coding extension");

    assert!(coding.flags.concealment_motion_vectors());
    validate_picture_subset(&picture, &coding)
        .expect("usable forward concealment f_code values are accepted");
}

#[test]
fn rejects_unused_or_backward_f_codes_for_intra_concealment() {
    let picture_bytes = picture_payload(1);
    let picture =
        parse_picture_header(direct_unit(0x00, 12, &picture_bytes)).expect("valid I-picture");

    let unused_forward =
        coding_payload_with_f_codes_and_options([15, 1, 15, 15], CodingOptions::concealment());
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &unused_forward))
        .expect("f_code 15 is legal extension syntax");
    assert_eq!(
        validate_picture_subset(&picture, &coding),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 20,
                bit_offset: 4,
            },
            context: SyntaxContext::PictureSubset,
            kind: MalformedKind::ValueOutOfRange {
                field: SyntaxField::FCode,
                minimum: 1,
                maximum: 8,
                actual: 15,
            },
        }))
    );

    let used_backward =
        coding_payload_with_f_codes_and_options([1, 1, 2, 15], CodingOptions::concealment());
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &used_backward))
        .expect("backward f_code is legal extension syntax");
    assert_eq!(
        validate_picture_subset(&picture, &coding),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 21,
                bit_offset: 4,
            },
            context: SyntaxContext::PictureSubset,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::FCode,
                expected: 15,
                actual: 2,
            },
        }))
    );
}

#[test]
fn validates_progressive_repeat_first_field_combinations() {
    let picture_bytes = picture_payload(1);
    let picture =
        parse_picture_header(direct_unit(0x00, 12, &picture_bytes)).expect("valid I-picture");

    let payload = coding_payload_with_presentation(15, false, false);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &payload))
        .expect("valid picture-coding syntax");
    validate_picture_subset(&picture, &coding).expect("single-frame presentation is supported");

    for top_field_first in [false, true] {
        let payload = coding_payload_with_presentation(15, top_field_first, true);
        let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &payload))
            .expect("valid picture-coding syntax");
        assert_eq!(
            validate_picture_subset(&picture, &coding),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition {
                    byte_offset: 23,
                    bit_offset: 6,
                },
                context: SyntaxContext::PictureSubset,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::RepeatFirstField,
                    expected: 0,
                    actual: 1,
                },
            }))
        );
    }

    let payload = coding_payload_with_presentation(15, true, false);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 20, &payload))
        .expect("valid picture-coding syntax");
    assert_eq!(
        validate_picture_subset(&picture, &coding),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte(23),
            context: SyntaxContext::PictureSubset,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::TopFieldFirst,
                expected: 0,
                actual: 1,
            },
        }))
    );
}

#[test]
fn accepts_non_linear_quantizer_scale_for_the_intra_subset() {
    let picture_bytes = picture_payload(1);
    let picture =
        parse_picture_header(direct_unit(0x00, 12, &picture_bytes)).expect("valid I-picture");
    let coding_bytes = coding_payload_with_scale(15, false, true);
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
        let mut coding_bytes = coding_payload(15, false);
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
    bits.push(u32::from(quantizer_scale_code), 5);
    bits.push(u32::from(with_extension), 1);
    if with_extension {
        bits.push(1, 1);
        bits.push(1, 1);
        bits.push(42, 6);
        bits.push(1, 1);
        bits.push(0xaa, 8);
        bits.push(0, 1);
    }
    bits.push(1, 1);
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

    let coding_bytes = coding_payload(15, false);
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
    let coding_bytes = coding_payload(15, true);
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
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 100,
                bit_offset: 1,
            },
            context: SyntaxContext::GroupHeader,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::TimeCodeHours,
                value: 24,
            },
        }))
    );

    let drop_frame = group_payload(true, 12);
    let group = parse_group_header(direct_unit(0xb8, 100, &drop_frame)).expect("valid syntax");
    assert_eq!(
        validate_group_header(&group, FrameRate::Fps25),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte(100),
            context: SyntaxContext::GroupHeader,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::DropFrameFlag,
                expected: 0,
                actual: 1,
            },
        }))
    );
}

#[test]
fn distinguishes_malformed_picture_syntax_from_supported_b_pictures() {
    let reserved_type = picture_payload(0);
    assert_eq!(
        parse_picture_header(direct_unit(0x00, 200, &reserved_type)),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 201,
                bit_offset: 2,
            },
            context: SyntaxContext::PictureHeader,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::PictureCodingType,
                value: 0,
            },
        }))
    );

    let b_bytes = picture_payload(3);
    let b_picture = parse_picture_header(direct_unit(0x00, 200, &b_bytes)).expect("valid B header");
    let coding_bytes = coding_payload(15, false);
    let coding = parse_picture_coding_extension(direct_unit(0xb5, 210, &coding_bytes))
        .expect("valid extension");
    validate_picture_subset(&b_picture, &coding)
        .expect("B pictures with both motion directions unused are valid syntax");
}

#[test]
fn enforces_main_level_b_picture_f_code_limits_at_each_field() {
    let picture_bytes = picture_payload(3);
    let picture = parse_picture_header(direct_unit(0x00, 200, &picture_bytes))
        .expect("valid B-picture header");

    let valid_bytes =
        coding_payload_with_f_codes_and_options([8, 5, 15, 15], CodingOptions::scale(false, false));
    let valid = parse_picture_coding_extension(direct_unit(0xb5, 210, &valid_bytes))
        .expect("valid extension");
    validate_picture_subset(&picture, &valid)
        .expect("Main Level maxima and an unused backward direction are accepted");

    for (f_codes, position, maximum, actual) in [
        (
            [9, 5, 15, 15],
            StreamPosition {
                byte_offset: 210,
                bit_offset: 4,
            },
            8,
            9,
        ),
        ([8, 6, 15, 15], StreamPosition::byte(211), 5, 6),
        (
            [15, 15, 9, 5],
            StreamPosition {
                byte_offset: 211,
                bit_offset: 4,
            },
            8,
            9,
        ),
    ] {
        let bytes =
            coding_payload_with_f_codes_and_options(f_codes, CodingOptions::scale(false, false));
        let coding = parse_picture_coding_extension(direct_unit(0xb5, 210, &bytes))
            .expect("non-zero f_code syntax parses before subset validation");
        assert_eq!(
            validate_picture_subset(&picture, &coding),
            Err(DecodeError::Malformed(MalformedError {
                position,
                context: SyntaxContext::PictureSubset,
                kind: MalformedKind::ValueOutOfRange {
                    field: SyntaxField::FCode,
                    minimum: 1,
                    maximum,
                    actual,
                },
            }))
        );
    }
}

#[test]
fn rejects_reserved_motion_range_and_zero_slice_quantizer() {
    let coding_bytes = coding_payload(0, false);
    assert_eq!(
        parse_picture_coding_extension(direct_unit(0xb5, 300, &coding_bytes)),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 300,
                bit_offset: 4,
            },
            context: SyntaxContext::PictureCodingExtension,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::FCode,
                value: 0,
            },
        }))
    );

    let slice_bytes = slice_payload(0, false);
    assert_eq!(
        parse_slice_header(direct_unit(0x01, 320, &slice_bytes), 576),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte(320),
            context: SyntaxContext::SliceHeader,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::QuantizerScaleCode,
            },
        }))
    );
}

#[test]
fn every_truncated_fixed_header_is_incomplete() {
    let cases = [
        (0xb8, group_payload(false, 12)),
        (0x00, picture_payload(1)),
        (0xb5, coding_payload(15, false)),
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
