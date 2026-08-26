use dvd_p4_mpeg2::{
    AspectRatio, ChromaFormat, DecodeError, DecodeLimits, FrameRate, IncompleteError, LimitError,
    LimitKind, MalformedError, MalformedKind, SequenceExtension, SequenceHeader, StartCode,
    StartCodeUnit, StartCodeUnitAssembler, StreamPosition, SyntaxContext, SyntaxField,
    UnsupportedError, UnsupportedKind, parse_sequence_extension, parse_sequence_header,
    validate_sequence_subset,
};

const FIXTURE_HEX: &str =
    include_str!("../../../testdata/generated/streams/sequence-main-progressive.hex");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TraceEvent {
    SequenceHeader(SequenceHeader),
    SequenceExtension(SequenceExtension),
    Other {
        prefix_offset: u64,
        code: u8,
        payload_offset: u64,
    },
}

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
                let byte_index = self.bit_len / 8;
                let bit_index = self.bit_len % 8;
                self.bytes[byte_index] |= 1_u8 << (7 - bit_index);
            }
            self.bit_len += 1;
        }
    }

    fn finish(self) -> Vec<u8> {
        assert!(self.bit_len.is_multiple_of(8));
        self.bytes
    }
}

fn fixture_bytes() -> Vec<u8> {
    FIXTURE_HEX
        .split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture contains valid hexadecimal"))
        .collect()
}

fn collect_trace(chunks: &[&[u8]]) -> Result<Vec<TraceEvent>, DecodeError> {
    let mut assembler = StartCodeUnitAssembler::new(1_024);
    let mut events = Vec::new();
    for chunk in chunks {
        assembler.push(chunk, |unit| events.push(parse_unit(unit)))?;
    }
    assembler.finish(|unit| events.push(parse_unit(unit)))?;
    events.into_iter().collect()
}

fn parse_unit(unit: StartCodeUnit<'_>) -> Result<TraceEvent, DecodeError> {
    match unit.start_code.code {
        0xb3 => parse_sequence_header(unit).map(TraceEvent::SequenceHeader),
        0xb5 => parse_sequence_extension(unit).map(TraceEvent::SequenceExtension),
        code => Ok(TraceEvent::Other {
            prefix_offset: unit.start_code.prefix_offset,
            code,
            payload_offset: unit.start_code.payload_offset,
        }),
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

fn parsed_fixture() -> (SequenceHeader, SequenceExtension) {
    let bytes = fixture_bytes();
    let events = collect_trace(&[&bytes]).expect("fixture is valid");
    let TraceEvent::SequenceHeader(header) = events[0] else {
        panic!("first fixture event must be a sequence header");
    };
    let TraceEvent::SequenceExtension(extension) = events[1] else {
        panic!("second fixture event must be a sequence extension");
    };
    (header, extension)
}

fn custom_intra_matrix_header_payload() -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(720, 12);
    bits.push(576, 12);
    bits.push(3, 4);
    bits.push(3, 4);
    bits.push(15_000, 18);
    bits.push(1, 1);
    bits.push(112, 10);
    bits.push(0, 1);
    bits.push(1, 1);
    for value in 1..=64 {
        bits.push(value, 8);
    }
    bits.push(0, 1);
    bits.finish()
}

#[test]
fn parses_and_validates_the_independent_pal_fixture() {
    let bytes = fixture_bytes();
    let events = collect_trace(&[&bytes]).expect("fixture is valid");
    assert_eq!(events.len(), 3);

    let TraceEvent::SequenceHeader(header) = events[0] else {
        panic!("expected sequence header");
    };
    assert_eq!(header.position, StreamPosition::byte(4));
    assert_eq!(header.horizontal_size_value, 720);
    assert_eq!(header.vertical_size_value, 576);
    assert_eq!(header.aspect_ratio, AspectRatio::Ratio16By9);
    assert_eq!(header.frame_rate, FrameRate::Fps25);
    assert_eq!(header.bit_rate_value, 15_000);
    assert_eq!(header.vbv_buffer_size_value, 112);
    assert!(header.intra_quantizer_matrix.is_none());
    assert!(header.non_intra_quantizer_matrix.is_none());

    let TraceEvent::SequenceExtension(extension) = events[1] else {
        panic!("expected sequence extension");
    };
    assert_eq!(extension.position, StreamPosition::byte(16));
    assert_eq!(extension.profile_and_level_indication, 0x48);
    assert!(extension.progressive_sequence);
    assert_eq!(extension.chroma_format, ChromaFormat::Chroma420);

    let parameters = validate_sequence_subset(&header, &extension, DecodeLimits::default())
        .expect("fixture is in the initial subset");
    assert_eq!((parameters.width, parameters.height), (720, 576));
    assert_eq!(parameters.bit_rate_value, 15_000);
    assert_eq!(parameters.vbv_buffer_size_value, 112);
    assert_eq!(parameters.frame_rate.ratio(), (25, 1));

    assert_eq!(
        events[2],
        TraceEvent::Other {
            prefix_offset: 22,
            code: 0xb7,
            payload_offset: 26,
        }
    );
}

#[test]
fn header_trace_is_invariant_at_all_single_chunk_boundaries() {
    let bytes = fixture_bytes();
    let expected = collect_trace(&[&bytes]).expect("fixture is valid");

    for split in 0..=bytes.len() {
        let actual = collect_trace(&[&bytes[..split], &bytes[split..]])
            .expect("chunking cannot change syntax");
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    assert_eq!(
        collect_trace(&byte_chunks).expect("fixture is valid"),
        expected
    );
}

#[test]
fn every_truncated_sequence_header_is_incomplete() {
    let bytes = fixture_bytes();
    let payload = &bytes[4..12];
    for length in 0..payload.len() {
        let error = parse_sequence_header(direct_unit(0xb3, 4, &payload[..length]))
            .expect_err("truncated header cannot parse");
        assert!(
            matches!(error, DecodeError::Incomplete(_)),
            "length {length}: {error:?}"
        );
    }
}

#[test]
fn reports_a_zero_sequence_marker_at_its_bit_position() {
    let bytes = fixture_bytes();
    let mut payload = bytes[4..12].to_vec();
    payload[6] &= !0x20;
    assert_eq!(
        parse_sequence_header(direct_unit(0xb3, 4, &payload)),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 10,
                bit_offset: 2,
            },
            context: SyntaxContext::SequenceHeader,
            kind: MalformedKind::ExpectedMarkerBit,
        }))
    );
}

#[test]
fn accepts_zero_start_code_padding_and_rejects_nonzero_padding() {
    let bytes = fixture_bytes();
    let mut zero_padded = bytes[16..22].to_vec();
    zero_padded.push(0);
    assert!(parse_sequence_extension(direct_unit(0xb5, 16, &zero_padded)).is_ok());

    let mut nonzero_padded = bytes[16..22].to_vec();
    nonzero_padded.push(0x80);
    assert_eq!(
        parse_sequence_extension(direct_unit(0xb5, 16, &nonzero_padded)),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte(22),
            context: SyntaxContext::SequenceExtension,
            kind: MalformedKind::NonZeroPadding,
        }))
    );
}

#[test]
fn classifies_another_extension_without_parsing_it_as_a_sequence_extension() {
    let bytes = fixture_bytes();
    let mut payload = bytes[16..22].to_vec();
    payload[0] = 0x24;
    assert_eq!(
        parse_sequence_extension(direct_unit(0xb5, 16, &payload)),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition::byte(16),
            context: SyntaxContext::SequenceExtension,
            kind: UnsupportedKind::Extension { identifier: 2 },
        }))
    );
}

#[test]
fn consumes_a_complete_custom_matrix_before_subset_rejection() {
    let payload = custom_intra_matrix_header_payload();
    let header = parse_sequence_header(direct_unit(0xb3, 100, &payload))
        .expect("custom matrix is valid header syntax");
    let matrix = header
        .intra_quantizer_matrix
        .expect("fixture signals an intra matrix");
    assert_eq!((matrix[0], matrix[63]), (1, 64));
    assert!(header.non_intra_quantizer_matrix.is_none());

    let (_, extension) = parsed_fixture();
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition {
                byte_offset: 107,
                bit_offset: 6,
            },
            context: SyntaxContext::SequenceSubset,
            kind: UnsupportedKind::CustomQuantizerMatrix,
        }))
    );

    assert!(matches!(
        parse_sequence_header(direct_unit(0xb3, 100, &payload[..payload.len() - 1])),
        Err(DecodeError::Incomplete(IncompleteError { .. }))
    ));
}

#[test]
fn reports_dimension_limits_at_the_sequence_header() {
    let (header, extension) = parsed_fixture();
    let limits = DecodeLimits {
        max_width: 719,
        ..DecodeLimits::default()
    };
    assert_eq!(
        validate_sequence_subset(&header, &extension, limits),
        Err(DecodeError::Limit(LimitError {
            position: StreamPosition::byte(4),
            context: SyntaxContext::SequenceSubset,
            kind: LimitKind::Dimensions {
                width: 720,
                height: 576,
                max_width: 719,
                max_height: 576,
            },
        }))
    );
}

#[test]
fn rejects_valid_profile_signalling_outside_the_initial_subset() {
    let (header, mut extension) = parsed_fixture();
    extension.profile_and_level_indication = 0x58;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition {
                byte_offset: 16,
                bit_offset: 4,
            },
            context: SyntaxContext::SequenceSubset,
            kind: UnsupportedKind::ProfileAndLevel { indication: 0x58 },
        }))
    );
}

#[test]
fn enforces_main_profile_syntax_values() {
    let (mut header, mut extension) = parsed_fixture();
    header.aspect_ratio = AspectRatio::Ratio221By1;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition::byte(7),
            context: SyntaxContext::SequenceSubset,
            kind: UnsupportedKind::ProfileValue {
                field: SyntaxField::AspectRatioInformation,
                value: 4,
            },
        }))
    );

    header.aspect_ratio = AspectRatio::Ratio16By9;
    extension.frame_rate_extension_n = 1;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition {
                byte_offset: 21,
                bit_offset: 1,
            },
            context: SyntaxContext::SequenceSubset,
            kind: UnsupportedKind::ProfileValue {
                field: SyntaxField::FrameRateExtensionN,
                value: 1,
            },
        }))
    );
}

#[test]
fn enforces_main_level_parameter_limits_before_configured_limits() {
    let (mut header, extension) = parsed_fixture();
    let permissive_limits = DecodeLimits {
        max_width: u16::MAX,
        max_height: u16::MAX,
        ..DecodeLimits::default()
    };

    header.horizontal_size_value = 721;
    assert_eq!(
        validate_sequence_subset(&header, &extension, permissive_limits),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition::byte(4),
            context: SyntaxContext::SequenceSubset,
            kind: UnsupportedKind::ProfileLimit {
                field: SyntaxField::HorizontalSize,
                value: 721,
                maximum: 720,
            },
        }))
    );

    header.horizontal_size_value = 720;
    header.bit_rate_value = 37_501;
    assert_eq!(
        validate_sequence_subset(&header, &extension, permissive_limits),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition::byte(8),
            context: SyntaxContext::SequenceSubset,
            kind: UnsupportedKind::ProfileLimit {
                field: SyntaxField::BitRate,
                value: 37_501,
                maximum: 37_500,
            },
        }))
    );
}

#[test]
fn validates_mpeg2_only_sequence_header_constraints() {
    let (mut header, extension) = parsed_fixture();
    header.constrained_parameters = true;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition {
                byte_offset: 11,
                bit_offset: 5,
            },
            context: SyntaxContext::SequenceSubset,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::ConstrainedParametersFlag,
                value: 1,
            },
        }))
    );

    header.constrained_parameters = false;
    header.bit_rate_value = 0;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte(8),
            context: SyntaxContext::SequenceSubset,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::BitRate,
            },
        }))
    );
}
