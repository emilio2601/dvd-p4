use crate::literals::*;

use crate::support::fixture_bits::FixtureBits;

use crate::support;

use dvd_p4_mpeg2::{
    CopyrightExtension, DecodeError, FrameCentreOffset, HeaderTraceEvent, IncompleteError,
    MalformedKind, PictureCodingExtension, PictureStructure, StartCodeUnit, StreamPosition,
    SyntaxContext, SyntaxField, UnsupportedKind, parse_copyright_extension,
    parse_picture_coding_extension, parse_picture_display_extension,
};

const FIXTURE_HEX: &str =
    include_str!("../../../../testdata/generated/streams/header-trace-progressive-intra.hex");
const PAYLOAD_OFFSET: u64 = 100;

fn direct_unit(payload: &[u8]) -> StartCodeUnit<'_> {
    support::direct_unit(0xb5, PAYLOAD_OFFSET, payload)
}

fn append_unit(stream: &mut Vec<u8>, payload: &[u8]) {
    support::append_unit(stream, 0xb5, payload);
}

fn picture_coding(
    structure: PictureStructure,
    top_field_first: bool,
    repeat_first_field: bool,
) -> PictureCodingExtension {
    let structure_code = match structure {
        PictureStructure::TopField => 1,
        PictureStructure::BottomField => 2,
        PictureStructure::Frame => 3,
    };
    let payload = support::headers::coding_extension(
        [15; 4],
        structure_code,
        [
            top_field_first,
            structure == PictureStructure::Frame,
            false,
            false,
            false,
            false,
            repeat_first_field,
            true,
            true,
        ],
    );
    parse_picture_coding_extension(direct_unit(&payload)).unwrap()
}

fn display_payload(offsets: &[FrameCentreOffset], markers: &[bool]) -> Vec<u8> {
    assert_eq!(markers.len(), offsets.len() * 2);
    let mut bits = FixtureBits::default();
    bits.push_checked(7, 4);
    for (index, offset) in offsets.iter().enumerate() {
        bits.push_checked(u32::from(offset.horizontal.cast_unsigned()), 16);
        bits.push_checked(u32::from(markers[index * 2]), 1);
        bits.push_checked(u32::from(offset.vertical.cast_unsigned()), 16);
        bits.push_checked(u32::from(markers[index * 2 + 1]), 1);
    }
    bits.finish_padded()
}

fn copyright_payload(
    copyright_flag: bool,
    copyright_identifier: u8,
    original: bool,
    reserved: u8,
    markers: [bool; 3],
    copyright_number: u64,
) -> Vec<u8> {
    bits(&[
        (4, 4),
        (u32::from(copyright_flag), 1),
        (u32::from(copyright_identifier), 8),
        (u32::from(original), 1),
        (u32::from(reserved), 7),
        (u32::from(markers[0]), 1),
        ((copyright_number >> 44) as u32, 20),
        (u32::from(markers[1]), 1),
        (((copyright_number >> 22) & 0x3f_ffff) as u32, 22),
        (u32::from(markers[2]), 1),
        ((copyright_number & 0x3f_ffff) as u32, 22),
    ])
}

fn sequence_display_payload() -> Vec<u8> {
    sequence_display(5, None, 720, 576)
}

fn fixture_bytes() -> Vec<u8> {
    support::fixture_bytes(FIXTURE_HEX)
}

fn metadata_stream(
    include_sequence_display: bool,
    include_copyright: bool,
    display_first: bool,
) -> Vec<u8> {
    let bytes = fixture_bytes();
    let offsets = start_code_offsets(&bytes);
    let group = offsets[2];
    let slice = offsets[5];
    let mut stream = Vec::new();
    stream.extend_from_slice(&bytes[..group]);
    if include_sequence_display {
        append_unit(&mut stream, &sequence_display_payload());
    }
    stream.extend_from_slice(&bytes[group..slice]);
    let picture_display = display_payload(
        &[FrameCentreOffset {
            horizontal: -16,
            vertical: 32,
        }],
        &[true; 2],
    );
    if display_first {
        append_unit(&mut stream, &picture_display);
    }
    if include_copyright {
        append_unit(
            &mut stream,
            &copyright_payload(true, 7, true, 0, [true; 3], 0x1234_5678_9abc_def0),
        );
    }
    if !display_first {
        append_unit(&mut stream, &picture_display);
    }
    stream.extend_from_slice(&bytes[slice..]);
    stream
}

fn opaque_metadata_stream() -> Vec<u8> {
    let bytes = fixture_bytes();
    let slice = start_code_offsets(&bytes)[5];
    let mut stream = Vec::new();
    stream.extend_from_slice(&bytes[..slice]);
    append_unit(&mut stream, &[0xb0]); // camera_parameters_extension identifier
    append_unit(&mut stream, &[0xc0, 0x5a, 0xa5]); // opaque ITU-T data
    stream.extend_from_slice(&bytes[slice..]);
    stream
}

#[test]
fn derives_every_normative_picture_display_offset_count() {
    let transmitted = [
        FrameCentreOffset {
            horizontal: -16,
            vertical: 32,
        },
        FrameCentreOffset {
            horizontal: i16::MAX,
            vertical: i16::MIN,
        },
        FrameCentreOffset {
            horizontal: -1,
            vertical: 1,
        },
    ];
    let cases = [
        (true, PictureStructure::Frame, false, false, 1),
        (true, PictureStructure::Frame, false, true, 2),
        (true, PictureStructure::Frame, true, true, 3),
        (false, PictureStructure::TopField, false, true, 1),
        (false, PictureStructure::BottomField, true, false, 1),
        (false, PictureStructure::Frame, true, false, 2),
        (false, PictureStructure::Frame, false, true, 3),
    ];

    for (progressive, structure, top_first, repeat_first, expected_count) in cases {
        let coding = picture_coding(structure, top_first, repeat_first);
        let payload = display_payload(
            &transmitted[..expected_count],
            &vec![true; expected_count * 2],
        );
        let extension = parse_picture_display_extension(direct_unit(&payload), progressive, coding)
            .expect("conditional offset count is valid");
        assert_eq!(
            extension.frame_centre_offsets.as_slice(),
            &transmitted[..expected_count]
        );
    }
}

#[test]
fn reports_every_picture_display_marker_at_its_exact_position() {
    let offsets = [FrameCentreOffset::default(); 3];
    for (marker_index, relative_bits) in [20, 37, 54, 71, 88, 105].into_iter().enumerate() {
        let mut markers = [true; 6];
        markers[marker_index] = false;
        let payload = display_payload(&offsets, &markers);
        assert_eq!(
            parse_picture_display_extension(
                direct_unit(&payload),
                true,
                picture_coding(PictureStructure::Frame, true, true),
            ),
            Err(malformed(
                StreamPosition::from_relative_bits(PAYLOAD_OFFSET, relative_bits),
                SyntaxContext::PictureDisplayExtension,
                MalformedKind::ExpectedMarkerBit
            )),
            "marker {marker_index}"
        );
    }
}

#[test]
fn picture_display_truncation_and_padding_are_positional() {
    let coding = picture_coding(PictureStructure::Frame, true, true);
    let payload = display_payload(&[FrameCentreOffset::default(); 3], &[true; 6]);
    for length in 0..payload.len() {
        assert!(
            matches!(
                parse_picture_display_extension(direct_unit(&payload[..length]), true, coding),
                Err(DecodeError::Incomplete(IncompleteError {
                    context: SyntaxContext::PictureDisplayExtension,
                    ..
                }))
            ),
            "length {length}"
        );
    }

    let coding = picture_coding(PictureStructure::Frame, false, false);
    let mut nonzero_tail = display_payload(&[FrameCentreOffset::default()], &[true; 2]);
    *nonzero_tail
        .last_mut()
        .expect("one-offset payload has padding") |= 0b10;
    assert_eq!(
        parse_picture_display_extension(direct_unit(&nonzero_tail), true, coding),
        Err(malformed(
            StreamPosition::from_relative_bits(PAYLOAD_OFFSET, 38),
            SyntaxContext::PictureDisplayExtension,
            MalformedKind::NonZeroPadding
        ))
    );
}

#[test]
fn parses_and_combines_copyright_metadata() {
    let number = 0x1234_5678_9abc_def0;
    let payload = copyright_payload(true, 9, true, 0, [true; 3], number);
    assert_eq!(
        parse_copyright_extension(direct_unit(&payload)),
        Ok(CopyrightExtension {
            position: StreamPosition::byte(PAYLOAD_OFFSET),
            copyright_flag: true,
            copyright_identifier: 9,
            original: true,
            copyright_number: number,
        })
    );
}

#[test]
fn validates_copyright_reserved_markers_and_zero_constraints() {
    let reserved = copyright_payload(true, 1, true, 3, [true; 3], 0);
    assert_eq!(
        parse_copyright_extension(direct_unit(&reserved)),
        Err(malformed(
            StreamPosition::from_relative_bits(PAYLOAD_OFFSET, 14),
            SyntaxContext::CopyrightExtension,
            MalformedKind::ReservedValue {
                field: SyntaxField::CopyrightReserved,
                value: 3,
            }
        ))
    );

    for (marker_index, relative_bits) in [21, 42, 65].into_iter().enumerate() {
        let mut markers = [true; 3];
        markers[marker_index] = false;
        let payload = copyright_payload(true, 1, true, 0, markers, 0);
        assert_eq!(
            parse_copyright_extension(direct_unit(&payload)),
            Err(malformed(
                StreamPosition::from_relative_bits(PAYLOAD_OFFSET, relative_bits),
                SyntaxContext::CopyrightExtension,
                MalformedKind::ExpectedMarkerBit
            ))
        );
    }

    let identifier_without_flag = copyright_payload(false, 3, false, 0, [true; 3], 0);
    assert_eq!(
        parse_copyright_extension(direct_unit(&identifier_without_flag)),
        Err(malformed(
            StreamPosition::from_relative_bits(PAYLOAD_OFFSET, 5),
            SyntaxContext::CopyrightExtension,
            MalformedKind::ExpectedValue {
                field: SyntaxField::CopyrightIdentifier,
                expected: 0,
                actual: 3,
            }
        ))
    );

    for (number, relative_bits) in [(1_u64 << 44, 22), (1_u64 << 22, 43), (1, 66)] {
        let number_without_identifier = copyright_payload(true, 0, true, 0, [true; 3], number);
        assert_eq!(
            parse_copyright_extension(direct_unit(&number_without_identifier)),
            Err(malformed(
                StreamPosition::from_relative_bits(PAYLOAD_OFFSET, relative_bits),
                SyntaxContext::CopyrightExtension,
                MalformedKind::ForbiddenValue {
                    field: SyntaxField::CopyrightNumber,
                    value: 1,
                }
            ))
        );
    }
}

#[test]
fn copyright_truncation_is_incomplete_at_every_byte() {
    let payload = copyright_payload(true, 1, true, 0, [true; 3], 1);
    for length in 0..payload.len() {
        assert!(
            matches!(
                parse_copyright_extension(direct_unit(&payload[..length])),
                Err(DecodeError::Incomplete(IncompleteError {
                    context: SyntaxContext::CopyrightExtension,
                    ..
                }))
            ),
            "length {length}"
        );
    }
}

#[test]
fn traces_picture_metadata_in_either_allowed_order() {
    for display_first in [false, true] {
        let events = header_trace(&metadata_stream(true, true, display_first), 1024).unwrap();
        let metadata: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HeaderTraceEvent::PictureDisplayExtension(_) => Some(7),
                HeaderTraceEvent::CopyrightExtension(_) => Some(4),
                _ => None,
            })
            .collect();
        assert_eq!(metadata, if display_first { [7, 4] } else { [4, 7] });
    }
}

#[test]
fn identifies_and_skips_camera_and_itu_t_extensions() {
    let stream = opaque_metadata_stream();
    let expected = header_trace(&stream, 1024).expect("recognized opaque extensions are accepted");
    let observed: Vec<_> = expected
        .iter()
        .filter_map(|event| match event {
            HeaderTraceEvent::OpaquePictureExtension {
                identifier,
                payload_len,
                ..
            } => Some((*identifier, *payload_len)),
            _ => None,
        })
        .collect();
    assert_eq!(observed, [(11, 1), (12, 3)]);
}

#[test]
fn requires_an_active_sequence_display_before_picture_display() {
    let stream = metadata_stream(false, false, false);
    let display_prefix = start_code_offsets(&stream)[5];
    assert_eq!(
        header_trace(&stream, 1024),
        Err(malformed(
            StreamPosition::byte((display_prefix + 4) as u64),
            SyntaxContext::Stream,
            MalformedKind::ForbiddenValue {
                field: SyntaxField::ExtensionIdentifier,
                value: 7,
            }
        ))
    );
}

#[test]
fn extension_specific_parsers_reject_other_identifiers() {
    let copyright = copyright_payload(true, 1, true, 0, [true; 3], 0);
    assert_eq!(
        parse_picture_display_extension(
            direct_unit(&copyright),
            true,
            picture_coding(PictureStructure::Frame, false, false),
        ),
        Err(unsupported(
            StreamPosition::byte(PAYLOAD_OFFSET),
            SyntaxContext::PictureDisplayExtension,
            UnsupportedKind::Extension { identifier: 4 }
        ))
    );

    let display = display_payload(&[FrameCentreOffset::default()], &[true; 2]);
    assert_eq!(
        parse_copyright_extension(direct_unit(&display)),
        Err(unsupported(
            StreamPosition::byte(PAYLOAD_OFFSET),
            SyntaxContext::CopyrightExtension,
            UnsupportedKind::Extension { identifier: 7 }
        ))
    );
}

#[test]
fn rejects_duplicate_extensions_in_their_sequence_or_picture_window() {
    for stream in [metadata_stream(true, true, false), opaque_metadata_stream()] {
        let offsets = start_code_offsets(&stream);
        for pair in offsets.windows(2) {
            let (prefix, following) = (pair[0], pair[1]);
            if stream[prefix + 3] != 0xb5 {
                continue;
            }
            let identifier = stream[prefix + 4] >> 4;
            if ![2, 4, 7, 11, 12].contains(&identifier) {
                continue;
            }
            let mut duplicate = stream.clone();
            duplicate.splice(
                following..following,
                stream[prefix..following].iter().copied(),
            );
            assert_eq!(
                header_trace(&duplicate, 1024),
                Err(malformed(
                    StreamPosition::byte((following + 4) as u64),
                    SyntaxContext::Stream,
                    MalformedKind::ForbiddenValue {
                        field: SyntaxField::ExtensionIdentifier,
                        value: u32::from(identifier)
                    }
                )),
                "identifier {identifier}"
            );
        }
    }
}
