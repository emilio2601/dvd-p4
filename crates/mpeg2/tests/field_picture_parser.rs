mod field_picture_fixture_support;

use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, HeaderTraceEvent, IncompleteCodedFrameError, MalformedKind,
    Mpeg2HeaderParser, PictureCodingType, PictureStructure, StreamExpectation, StreamPosition,
    SyntaxContext, SyntaxField,
};

use field_picture_fixture_support::{
    FieldFlags, FirstFieldBoundary, LiteralCodingType, LiteralFieldParity, first_field_boundary,
    neutral_i_i_stream, parser_frame_picture_as_second, parser_i_i_with_flags,
    parser_low_delay_mismatched_temporal_reference, parser_mismatched_temporal_reference,
    parser_pair_stream, parser_same_parity_pair,
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct ObservedField {
    temporal_reference: u16,
    coding_type: PictureCodingType,
    picture_structure: PictureStructure,
    concealment_motion_vectors: bool,
    f_code: [[u8; 2]; 2],
}

fn parse_fields(chunks: &[&[u8]]) -> Result<Vec<ObservedField>, DecodeError> {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut fields = Vec::new();
    let mut observe = |event| {
        if let HeaderTraceEvent::PictureCodingExtension {
            picture, coding, ..
        } = event
        {
            fields.push(ObservedField {
                temporal_reference: picture.temporal_reference,
                coding_type: picture.coding_type,
                picture_structure: coding.picture_structure,
                concealment_motion_vectors: coding.flags.concealment_motion_vectors(),
                f_code: coding.f_code,
            });
        }
    };
    for chunk in chunks {
        parser.push(chunk, &mut observe)?;
    }
    parser.finish(&mut observe)?;
    Ok(fields)
}

fn parse_error(bytes: &[u8]) -> DecodeError {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut error = parser.push(bytes, |_| {}).err();
    if error.is_none() {
        error = parser.finish(|_| {}).err();
    }
    error.expect("negative field fixture must fail")
}

#[test]
fn parses_i_i_fields_in_coded_order_at_every_split() {
    for first in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = neutral_i_i_stream(first);
        let expected = parse_fields(&[&fixture.bytes]).expect("literal I/I pair parses");
        assert_eq!(expected.len(), 2);
        assert_eq!(expected[0].coding_type, PictureCodingType::I);
        assert_eq!(expected[1].coding_type, PictureCodingType::I);
        assert_eq!(expected[0].temporal_reference, 0);
        assert_eq!(expected[1].temporal_reference, 0);
        assert_ne!(expected[0].picture_structure, expected[1].picture_structure);

        for split in 0..=fixture.bytes.len() {
            assert_eq!(
                parse_fields(&[&fixture.bytes[..split], &fixture.bytes[split..]])
                    .unwrap_or_else(|error| panic!("split {split}: {error:?}")),
                expected,
                "first parity {first:?}, split {split}"
            );
        }
    }
}

#[test]
fn accepts_exactly_the_four_legal_coding_type_pairs() {
    for (first, second) in [
        (LiteralCodingType::I, LiteralCodingType::I),
        (LiteralCodingType::I, LiteralCodingType::P),
        (LiteralCodingType::P, LiteralCodingType::P),
        (LiteralCodingType::B, LiteralCodingType::B),
    ] {
        for first_parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
            let fixture = parser_pair_stream(first, second, first_parity);
            let fields = parse_fields(&[&fixture.bytes]).unwrap_or_else(|error| {
                panic!("legal {first:?}/{second:?} {first_parity:?}: {error:?}")
            });
            assert_eq!(
                fields.len(),
                if first == LiteralCodingType::I { 2 } else { 4 }
            );
            let target = &fields[fields.len() - 2..];
            assert_ne!(target[0].picture_structure, target[1].picture_structure);
            assert_eq!(target[0].temporal_reference, target[1].temporal_reference);
        }
    }
}

#[test]
fn rejects_a_frame_picture_where_the_second_field_is_required() {
    for first in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = parser_frame_picture_as_second(first);
        let error = parse_error(&fixture.bytes);
        assert_eq!(
            error.position(),
            StreamPosition::from_relative_bits(fixture.positions.second_coding, 22)
        );
        assert!(matches!(error, DecodeError::Malformed(_)), "{error:?}");
    }
}

#[test]
fn rejects_every_other_ordered_coding_type_pair_at_the_second_type() {
    for (first, second) in [
        (LiteralCodingType::I, LiteralCodingType::B),
        (LiteralCodingType::P, LiteralCodingType::I),
        (LiteralCodingType::P, LiteralCodingType::B),
        (LiteralCodingType::B, LiteralCodingType::I),
        (LiteralCodingType::B, LiteralCodingType::P),
    ] {
        for first_parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
            let fixture = parser_pair_stream(first, second, first_parity);
            let error = parse_error(&fixture.bytes);
            assert_eq!(
                error.position(),
                StreamPosition::from_relative_bits(fixture.positions.second_picture, 10),
                "illegal {first:?}/{second:?} {first_parity:?}: {error:?}"
            );
            assert!(matches!(error, DecodeError::Malformed(_)), "{error:?}");
        }
    }
}

#[test]
fn rejects_matching_field_parity_at_the_second_picture_structure() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = parser_same_parity_pair(parity);
        let error = parse_error(&fixture.bytes);
        assert_eq!(
            error.position(),
            StreamPosition::from_relative_bits(fixture.positions.second_coding, 22)
        );
        assert!(matches!(error, DecodeError::Malformed(_)), "{error:?}");
    }
}

#[test]
fn ordinary_sequence_rejects_a_mismatched_second_temporal_reference() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = parser_mismatched_temporal_reference(parity);
        let error = parse_error(&fixture.bytes);
        assert_eq!(
            error.position(),
            StreamPosition::byte(fixture.positions.second_picture)
        );
        assert!(matches!(error, DecodeError::Malformed(_)), "{error:?}");
    }
}

#[test]
fn low_delay_sequence_allows_independently_coded_temporal_references() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = parser_low_delay_mismatched_temporal_reference(parity);
        let fields = parse_fields(&[&fixture.bytes]).expect("low-delay exception parses");
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].temporal_reference, 0);
        assert_eq!(fields[1].temporal_reference, 1);
        assert_ne!(fields[0].picture_structure, fields[1].picture_structure);
    }
}

#[test]
fn field_only_flags_fail_at_their_controlling_bits() {
    for (flags, relative_bit, field) in [
        (
            FieldFlags {
                top_field_first: true,
                ..FieldFlags::default()
            },
            24,
            SyntaxField::TopFieldFirst,
        ),
        (
            FieldFlags {
                frame_pred_frame_dct: true,
                ..FieldFlags::default()
            },
            25,
            SyntaxField::FramePredFrameDct,
        ),
        (
            FieldFlags {
                repeat_first_field: true,
                ..FieldFlags::default()
            },
            30,
            SyntaxField::RepeatFirstField,
        ),
        (
            FieldFlags {
                chroma_420_type: true,
                ..FieldFlags::default()
            },
            31,
            SyntaxField::Chroma420Type,
        ),
        (
            FieldFlags {
                progressive_frame: true,
                ..FieldFlags::default()
            },
            32,
            SyntaxField::ProgressiveFrame,
        ),
    ] {
        let fixture = parser_i_i_with_flags(LiteralFieldParity::Top, FieldFlags::default(), flags);
        let error = parse_error(&fixture.bytes);
        assert_eq!(
            error,
            DecodeError::Malformed(dvd_p4_mpeg2::MalformedError {
                position: StreamPosition::from_relative_bits(
                    fixture.positions.second_coding,
                    relative_bit,
                ),
                context: SyntaxContext::PictureSubset,
                kind: MalformedKind::ExpectedValue {
                    field,
                    expected: 0,
                    actual: 1,
                },
            })
        );
    }
}

#[test]
fn field_concealment_vectors_are_accepted_with_usable_forward_f_codes() {
    let flags = FieldFlags {
        concealment_motion_vectors: true,
        ..FieldFlags::default()
    };
    let fixture = parser_i_i_with_flags(LiteralFieldParity::Top, FieldFlags::default(), flags);
    let fields = parse_fields(&[&fixture.bytes]).expect("field concealment flag is supported");
    assert_eq!(fields.len(), 2);
    assert!(!fields[0].concealment_motion_vectors);
    assert!(fields[1].concealment_motion_vectors);
    assert_eq!(fields[1].f_code, [[1, 1], [15, 15]]);
}

#[test]
fn incomplete_first_field_rejects_every_sequence_boundary() {
    for boundary in [
        FirstFieldBoundary::SequenceEnd,
        FirstFieldBoundary::Group,
        FirstFieldBoundary::SequenceHeader,
    ] {
        let fixture = first_field_boundary(boundary);
        let error = parse_error(&fixture.bytes);
        assert_eq!(
            error.position(),
            StreamPosition::byte(fixture.boundary_prefix),
            "boundary {boundary:?}: {error:?}"
        );
        assert!(matches!(error, DecodeError::Malformed(_)), "{error:?}");
    }
}

#[test]
fn eof_after_only_the_first_field_is_a_distinct_incomplete_frame() {
    let fixture = first_field_boundary(FirstFieldBoundary::Eof);
    assert_eq!(
        parse_error(&fixture.bytes),
        DecodeError::IncompleteCodedFrame(IncompleteCodedFrameError {
            position: StreamPosition::byte(fixture.boundary_prefix),
            expected: StreamExpectation::SecondField,
        })
    );
}
