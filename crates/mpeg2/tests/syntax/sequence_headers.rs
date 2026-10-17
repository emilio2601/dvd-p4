use crate::literals::*;
use support::direct_unit;

use crate::support;

use dvd_p4_mpeg2::{
    AspectRatio, ChromaFormat, ColourDescription, ColourPrimaries, DecodeError, DecodeLimits,
    FrameRate, IncompleteError, LimitError, LimitKind, MalformedKind, MatrixCoefficients,
    SequenceDisplay, SequenceExtension, SequenceHeader, SequenceVideoFormat, StreamPosition,
    SyntaxContext, SyntaxField, TransferCharacteristics, UnsupportedKind,
    parse_sequence_display_extension, parse_sequence_extension, parse_sequence_header,
    validate_sequence_subset,
};

const FIXTURE_HEX: &str =
    include_str!("../../../../testdata/generated/streams/header-trace-progressive-intra.hex");

fn fixture_bytes() -> Vec<u8> {
    support::fixture_bytes(FIXTURE_HEX)
}

fn parsed_fixture() -> (SequenceHeader, SequenceExtension) {
    let bytes = fixture_bytes();
    (
        parse_sequence_header(direct_unit(0xb3, 4, &bytes[4..12])).unwrap(),
        parse_sequence_extension(direct_unit(0xb5, 16, &bytes[16..22])).unwrap(),
    )
}

#[test]
fn parses_and_validates_the_independent_pal_fixture() {
    let (header, extension) = parsed_fixture();
    assert_eq!(header.position, StreamPosition::byte(4));
    assert_eq!(header.horizontal_size_value, 720);
    assert_eq!(header.vertical_size_value, 576);
    assert_eq!(header.aspect_ratio, AspectRatio::Ratio16By9);
    assert_eq!(header.frame_rate, FrameRate::Fps25);
    assert_eq!(header.bit_rate_value, 15_000);
    assert_eq!(header.vbv_buffer_size_value, 112);
    assert!(header.intra_quantizer_matrix.is_none());
    assert!(header.non_intra_quantizer_matrix.is_none());

    assert_eq!(extension.position, StreamPosition::byte(16));
    assert_eq!(extension.profile_and_level_indication, 0x48);
    assert!(extension.progressive_sequence);
    assert_eq!(extension.chroma_format, ChromaFormat::Chroma420);

    let parameters = validate_sequence_subset(&header, &extension, DecodeLimits::default())
        .expect("fixture is in the initial subset");
    assert_eq!((parameters.width, parameters.height), (720, 576));
    assert!(parameters.progressive_sequence);
    assert_eq!(parameters.bit_rate_value, 15_000);
    assert_eq!(parameters.vbv_buffer_size_value, 112);
    assert_eq!(parameters.frame_rate.ratio(), (25, 1));
    assert_eq!(
        parameters.intra_quantizer_matrix,
        dvd_p4_mpeg2::IntraQuantizerMatrix::DEFAULT
    );
}

#[test]
fn accepts_and_retains_an_interlaced_main_profile_sequence() {
    let (header, mut extension) = parsed_fixture();
    extension.progressive_sequence = false;
    let parameters = validate_sequence_subset(&header, &extension, DecodeLimits::default())
        .expect("interlaced Main Profile 4:2:0 sequence signalling is supported");
    assert!(!parameters.progressive_sequence);
    assert_eq!((parameters.width, parameters.height), (720, 576));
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
fn parses_sequence_display_metadata_with_and_without_colour_description() {
    let colour_payload = sequence_display(5, Some((1, 1, 5)), 720, 480);
    let extension = parse_sequence_display_extension(direct_unit(0xb5, 200, &colour_payload))
        .expect("H.262 display metadata is valid");
    assert_eq!(extension.position, StreamPosition::byte(200));
    assert_eq!(
        extension.display,
        SequenceDisplay {
            video_format: SequenceVideoFormat::Unspecified,
            colour_description: Some(ColourDescription {
                primaries: ColourPrimaries::Bt709,
                transfer_characteristics: TransferCharacteristics::Bt709,
                matrix_coefficients: MatrixCoefficients::Bt470SystemsBg,
            }),
            display_horizontal_size: 720,
            display_vertical_size: 480,
        }
    );

    let plain_payload = sequence_display(2, None, 704, 480);
    let plain = parse_sequence_display_extension(direct_unit(0xb5, 300, &plain_payload))
        .expect("colour description is optional");
    assert_eq!(plain.display.video_format, SequenceVideoFormat::Ntsc);
    assert_eq!(plain.display.colour_description, None);
    assert_eq!(
        (
            plain.display.display_horizontal_size,
            plain.display.display_vertical_size,
        ),
        (704, 480)
    );
}

#[test]
fn sequence_display_errors_are_strict_and_positional() {
    let payload = sequence_display(5, Some((1, 1, 5)), 720, 480);
    for length in 0..payload.len() {
        assert!(
            matches!(
                parse_sequence_display_extension(direct_unit(0xb5, 400, &payload[..length])),
                Err(DecodeError::Incomplete(IncompleteError { .. }))
            ),
            "payload truncation at byte {length} must be incomplete"
        );
    }

    let reserved_video = sequence_display(6, None, 720, 480);
    assert_eq!(
        parse_sequence_display_extension(direct_unit(0xb5, 500, &reserved_video)),
        Err(malformed(
            pos(500, 4),
            SyntaxContext::SequenceDisplayExtension,
            MalformedKind::ReservedValue {
                field: SyntaxField::VideoFormat,
                value: 6,
            }
        ))
    );

    for (colour, relative_bits, field, value) in [
        ((0, 1, 5), 8, SyntaxField::ColourPrimaries, 0),
        ((1, 3, 5), 16, SyntaxField::TransferCharacteristics, 3),
        ((1, 1, 8), 24, SyntaxField::MatrixCoefficients, 8),
    ] {
        let reserved = sequence_display(5, Some(colour), 720, 480);
        assert_eq!(
            parse_sequence_display_extension(direct_unit(0xb5, 600, &reserved)),
            Err(malformed(
                StreamPosition::from_relative_bits(600, relative_bits),
                SyntaxContext::SequenceDisplayExtension,
                MalformedKind::ReservedValue { field, value }
            ))
        );
    }

    let mut bad_marker = payload.clone();
    bad_marker[5] &= !0x02;
    assert_eq!(
        parse_sequence_display_extension(direct_unit(0xb5, 700, &bad_marker)),
        Err(malformed(
            pos(705, 6),
            SyntaxContext::SequenceDisplayExtension,
            MalformedKind::ExpectedMarkerBit
        ))
    );

    let mut nonzero_padding = payload;
    *nonzero_padding.last_mut().expect("payload is non-empty") |= 1;
    assert_eq!(
        parse_sequence_display_extension(direct_unit(0xb5, 800, &nonzero_padding)),
        Err(malformed(
            pos(807, 7),
            SyntaxContext::SequenceDisplayExtension,
            MalformedKind::NonZeroPadding
        ))
    );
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
        Err(unsupported(
            pos(16, 4),
            SyntaxContext::SequenceSubset,
            UnsupportedKind::ProfileAndLevel { indication: 0x58 }
        ))
    );
}

#[test]
fn enforces_main_profile_syntax_values() {
    let (mut header, mut extension) = parsed_fixture();
    header.aspect_ratio = AspectRatio::Ratio221By1;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(unsupported(
            StreamPosition::byte(7),
            SyntaxContext::SequenceSubset,
            UnsupportedKind::ProfileValue {
                field: SyntaxField::AspectRatioInformation,
                value: 4,
            }
        ))
    );

    header.aspect_ratio = AspectRatio::Ratio16By9;
    extension.frame_rate_extension_n = 1;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(unsupported(
            pos(21, 1),
            SyntaxContext::SequenceSubset,
            UnsupportedKind::ProfileValue {
                field: SyntaxField::FrameRateExtensionN,
                value: 1,
            }
        ))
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
        Err(unsupported(
            StreamPosition::byte(4),
            SyntaxContext::SequenceSubset,
            UnsupportedKind::ProfileLimit {
                field: SyntaxField::HorizontalSize,
                value: 721,
                maximum: 720,
            }
        ))
    );

    header.horizontal_size_value = 720;
    header.bit_rate_value = 37_501;
    assert_eq!(
        validate_sequence_subset(&header, &extension, permissive_limits),
        Err(unsupported(
            StreamPosition::byte(8),
            SyntaxContext::SequenceSubset,
            UnsupportedKind::ProfileLimit {
                field: SyntaxField::BitRate,
                value: 37_501,
                maximum: 37_500,
            }
        ))
    );
}

#[test]
fn requires_25_hz_for_main_level_sequences_taller_than_480_lines() {
    let (mut header, extension) = parsed_fixture();
    header.frame_rate = FrameRate::Fps29_97;

    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(malformed(
            pos(7, 4),
            SyntaxContext::SequenceSubset,
            MalformedKind::ExpectedValue {
                field: SyntaxField::FrameRateCode,
                expected: 3,
                actual: 4,
            }
        ))
    );
}

#[test]
fn validates_mpeg2_only_sequence_header_constraints() {
    let (mut header, extension) = parsed_fixture();
    header.constrained_parameters = true;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(malformed(
            pos(11, 5),
            SyntaxContext::SequenceSubset,
            MalformedKind::ReservedValue {
                field: SyntaxField::ConstrainedParametersFlag,
                value: 1,
            }
        ))
    );

    header.constrained_parameters = false;
    header.bit_rate_value = 0;
    assert_eq!(
        validate_sequence_subset(&header, &extension, DecodeLimits::default()),
        Err(malformed(
            StreamPosition::byte(8),
            SyntaxContext::SequenceSubset,
            MalformedKind::ZeroValue {
                field: SyntaxField::BitRate,
            }
        ))
    );
}

#[test]
fn sequence_markers_padding_and_extension_identity_are_positional() {
    let bytes = fixture_bytes();
    let mut header = bytes[4..12].to_vec();
    header[6] &= !0x20;
    assert_eq!(
        parse_sequence_header(direct_unit(0xb3, 4, &header)),
        Err(malformed(
            pos(10, 2),
            SyntaxContext::SequenceHeader,
            MalformedKind::ExpectedMarkerBit
        ))
    );
    let mut extension = bytes[16..22].to_vec();
    extension.push(0);
    assert!(parse_sequence_extension(direct_unit(0xb5, 16, &extension)).is_ok());
    extension[6] = 0x80;
    assert_eq!(
        parse_sequence_extension(direct_unit(0xb5, 16, &extension)),
        Err(malformed(
            pos(22, 0),
            SyntaxContext::SequenceExtension,
            MalformedKind::NonZeroPadding
        ))
    );
    extension.pop();
    extension[0] = 0x24;
    assert_eq!(
        parse_sequence_extension(direct_unit(0xb5, 16, &extension)),
        Err(unsupported(
            pos(16, 0),
            SyntaxContext::SequenceExtension,
            UnsupportedKind::Extension { identifier: 2 }
        ))
    );
}
