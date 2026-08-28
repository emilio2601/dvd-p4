mod support;

use core::convert::Infallible;

use dvd_p4_mpeg2::{
    CopyrightExtension, DecodeError, DecodeLimits, FrameCentreOffset, FrameLayout, FrameStore,
    HeaderTraceEvent, IncompleteError, MalformedError, MalformedKind, Mpeg2Decoder,
    Mpeg2HeaderParser, PictureCodingExtension, PictureStructure, StartCode, StartCodeUnit,
    StreamPosition, SyntaxContext, SyntaxField, UnsupportedError, UnsupportedKind, VideoEvent,
    parse_copyright_extension, parse_picture_coding_extension, parse_picture_display_extension,
};
use support::PullDecoderTestExt;

const FIXTURE_HEX: &str =
    include_str!("../../../testdata/generated/streams/header-trace-progressive-intra.hex");
const DECODER_FIXTURE_HEX: &str =
    include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex");
const PAYLOAD_OFFSET: u64 = 100;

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
                self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
            }
            self.bit_len += 1;
        }
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

fn direct_unit(payload: &[u8]) -> StartCodeUnit<'_> {
    StartCodeUnit {
        start_code: StartCode {
            prefix_offset: PAYLOAD_OFFSET - 4,
            code: 0xb5,
            payload_offset: PAYLOAD_OFFSET,
        },
        payload,
    }
}

fn append_unit(stream: &mut Vec<u8>, payload: &[u8]) {
    stream.extend_from_slice(&[0, 0, 1, 0xb5]);
    stream.extend_from_slice(payload);
}

fn picture_coding(
    structure: PictureStructure,
    top_field_first: bool,
    repeat_first_field: bool,
) -> PictureCodingExtension {
    let mut bits = FixtureBits::default();
    bits.push(8, 4);
    for _ in 0..4 {
        bits.push(15, 4);
    }
    bits.push(0, 2);
    bits.push(
        match structure {
            PictureStructure::TopField => 1,
            PictureStructure::BottomField => 2,
            PictureStructure::Frame => 3,
        },
        2,
    );
    bits.push(u32::from(top_field_first), 1);
    bits.push(u32::from(structure == PictureStructure::Frame), 1);
    bits.push(0, 4);
    bits.push(u32::from(repeat_first_field), 1);
    bits.push(1, 1);
    bits.push(1, 1);
    bits.push(0, 1);
    parse_picture_coding_extension(direct_unit(&bits.finish()))
        .expect("literal picture-coding syntax is valid")
}

fn raw_offset(value: i16) -> u32 {
    u32::from(u16::from_be_bytes(value.to_be_bytes()))
}

fn display_payload(offsets: &[FrameCentreOffset], markers: &[bool]) -> Vec<u8> {
    assert_eq!(markers.len(), offsets.len() * 2);
    let mut bits = FixtureBits::default();
    bits.push(7, 4);
    for (index, offset) in offsets.iter().enumerate() {
        bits.push(raw_offset(offset.horizontal), 16);
        bits.push(u32::from(markers[index * 2]), 1);
        bits.push(raw_offset(offset.vertical), 16);
        bits.push(u32::from(markers[index * 2 + 1]), 1);
    }
    bits.finish()
}

fn copyright_payload(
    copyright_flag: bool,
    copyright_identifier: u8,
    original: bool,
    reserved: u8,
    markers: [bool; 3],
    copyright_number: u64,
) -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(4, 4);
    bits.push(u32::from(copyright_flag), 1);
    bits.push(u32::from(copyright_identifier), 8);
    bits.push(u32::from(original), 1);
    bits.push(u32::from(reserved), 7);
    bits.push(u32::from(markers[0]), 1);
    bits.push((copyright_number >> 44) as u32, 20);
    bits.push(u32::from(markers[1]), 1);
    bits.push(((copyright_number >> 22) & 0x3f_ffff) as u32, 22);
    bits.push(u32::from(markers[2]), 1);
    bits.push((copyright_number & 0x3f_ffff) as u32, 22);
    bits.finish()
}

fn sequence_display_payload() -> Vec<u8> {
    let mut bits = FixtureBits::default();
    bits.push(2, 4);
    bits.push(5, 3);
    bits.push(0, 1);
    bits.push(720, 14);
    bits.push(1, 1);
    bits.push(576, 14);
    bits.finish()
}

fn fixture_bytes() -> Vec<u8> {
    parse_hex(FIXTURE_HEX)
}

fn decoder_fixture_bytes() -> Vec<u8> {
    parse_hex(DECODER_FIXTURE_HEX)
}

fn parse_hex(hex: &str) -> Vec<u8> {
    hex.split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture hexadecimal is valid"))
        .collect()
}

fn start_code_offsets(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(4)
        .enumerate()
        .filter_map(|(index, window)| (window[..3] == [0, 0, 1]).then_some(index))
        .collect()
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

fn opaque_decoder_stream() -> Vec<u8> {
    let bytes = decoder_fixture_bytes();
    let slice = start_code_offsets(&bytes)
        .into_iter()
        .find(|offset| (0x01..=0xaf).contains(&bytes[offset + 3]))
        .expect("decoder fixture contains a slice");
    let mut stream = Vec::new();
    stream.extend_from_slice(&bytes[..slice]);
    append_unit(&mut stream, &[0xb0]);
    append_unit(&mut stream, &[0xc0, 0x5a, 0xa5]);
    stream.extend_from_slice(&bytes[slice..]);
    stream
}

#[derive(Clone, Copy)]
struct VecStore;

impl FrameStore for VecStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = Infallible;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        frame
    }
}

fn collect_trace(chunks: &[&[u8]]) -> Result<Vec<HeaderTraceEvent>, DecodeError> {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut events = Vec::new();
    for chunk in chunks {
        parser.push(chunk, |event| events.push(event))?;
    }
    parser.finish(|event| events.push(event))?;
    Ok(events)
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
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition::from_relative_bits(PAYLOAD_OFFSET, relative_bits),
                context: SyntaxContext::PictureDisplayExtension,
                kind: MalformedKind::ExpectedMarkerBit,
            })),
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
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::from_relative_bits(PAYLOAD_OFFSET, 38),
            context: SyntaxContext::PictureDisplayExtension,
            kind: MalformedKind::NonZeroPadding,
        }))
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
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::from_relative_bits(PAYLOAD_OFFSET, 14),
            context: SyntaxContext::CopyrightExtension,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::CopyrightReserved,
                value: 3,
            },
        }))
    );

    for (marker_index, relative_bits) in [21, 42, 65].into_iter().enumerate() {
        let mut markers = [true; 3];
        markers[marker_index] = false;
        let payload = copyright_payload(true, 1, true, 0, markers, 0);
        assert_eq!(
            parse_copyright_extension(direct_unit(&payload)),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition::from_relative_bits(PAYLOAD_OFFSET, relative_bits),
                context: SyntaxContext::CopyrightExtension,
                kind: MalformedKind::ExpectedMarkerBit,
            }))
        );
    }

    let identifier_without_flag = copyright_payload(false, 3, false, 0, [true; 3], 0);
    assert_eq!(
        parse_copyright_extension(direct_unit(&identifier_without_flag)),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::from_relative_bits(PAYLOAD_OFFSET, 5),
            context: SyntaxContext::CopyrightExtension,
            kind: MalformedKind::ExpectedValue {
                field: SyntaxField::CopyrightIdentifier,
                expected: 0,
                actual: 3,
            },
        }))
    );

    for (number, relative_bits) in [(1_u64 << 44, 22), (1_u64 << 22, 43), (1, 66)] {
        let number_without_identifier = copyright_payload(true, 0, true, 0, [true; 3], number);
        assert_eq!(
            parse_copyright_extension(direct_unit(&number_without_identifier)),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition::from_relative_bits(PAYLOAD_OFFSET, relative_bits),
                context: SyntaxContext::CopyrightExtension,
                kind: MalformedKind::ForbiddenValue {
                    field: SyntaxField::CopyrightNumber,
                    value: 1,
                },
            }))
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
fn accepts_and_traces_both_picture_metadata_extensions_at_every_split() {
    let stream = metadata_stream(true, true, false);
    let expected = collect_trace(&[&stream]).expect("picture metadata stream is valid");
    let display = expected.iter().find_map(|event| match event {
        HeaderTraceEvent::PictureDisplayExtension(extension) => Some(extension),
        _ => None,
    });
    assert_eq!(
        display
            .expect("trace retains picture display metadata")
            .frame_centre_offsets
            .as_slice(),
        &[FrameCentreOffset {
            horizontal: -16,
            vertical: 32,
        }]
    );
    let copyright = expected.iter().find_map(|event| match event {
        HeaderTraceEvent::CopyrightExtension(extension) => Some(extension),
        _ => None,
    });
    assert_eq!(
        copyright.expect("trace retains copyright metadata"),
        &CopyrightExtension {
            position: copyright.expect("metadata exists").position,
            copyright_flag: true,
            copyright_identifier: 7,
            original: true,
            copyright_number: 0x1234_5678_9abc_def0,
        }
    );

    for split in 0..=stream.len() {
        assert_eq!(
            collect_trace(&[&stream[..split], &stream[split..]])
                .expect("chunking cannot change metadata syntax"),
            expected,
            "split {split}"
        );
    }
    let byte_chunks: Vec<&[u8]> = stream.chunks(1).collect();
    assert_eq!(
        collect_trace(&byte_chunks).expect("single-byte chunks remain valid"),
        expected
    );

    collect_trace(&[&metadata_stream(true, true, true)])
        .expect("picture-level extensions may occur in either order");
}

#[test]
fn identifies_and_skips_camera_and_itu_t_extensions_at_every_split() {
    let stream = opaque_metadata_stream();
    let expected = collect_trace(&[&stream]).expect("recognized opaque extensions are accepted");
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

    for split in 0..=stream.len() {
        assert_eq!(
            collect_trace(&[&stream[..split], &stream[split..]])
                .expect("opaque extension skip is chunk invariant"),
            expected,
            "split {split}"
        );
    }

    let decoder_stream = opaque_decoder_stream();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    let mut pictures = 0;
    decoder
        .push(&decoder_stream, |event| {
            pictures += usize::from(matches!(event, VideoEvent::Frame(_)));
        })
        .expect("opaque metadata does not affect reconstruction");
    decoder
        .finish(|event| {
            pictures += usize::from(matches!(event, VideoEvent::Frame(_)));
        })
        .expect("opaque metadata stream finishes");
    assert_eq!(pictures, 1);
}

#[test]
fn rejects_duplicate_opaque_picture_extensions() {
    let stream = opaque_metadata_stream();
    for identifier in [11_u8, 12_u8] {
        let offsets = start_code_offsets(&stream);
        let prefix = offsets
            .iter()
            .copied()
            .find(|offset| stream[offset + 3] == 0xb5 && stream[offset + 4] >> 4 == identifier)
            .expect("opaque extension is present");
        let following = offsets
            .iter()
            .copied()
            .find(|offset| *offset > prefix)
            .expect("another unit follows the opaque extension");
        let mut duplicate = Vec::new();
        duplicate.extend_from_slice(&stream[..following]);
        duplicate.extend_from_slice(&stream[prefix..following]);
        duplicate.extend_from_slice(&stream[following..]);
        assert_eq!(
            collect_trace(&[&duplicate]),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition::byte((following + 4) as u64),
                context: SyntaxContext::Stream,
                kind: MalformedKind::ForbiddenValue {
                    field: SyntaxField::ExtensionIdentifier,
                    value: u32::from(identifier),
                },
            }))
        );
    }
}

#[test]
fn requires_an_active_sequence_display_before_picture_display() {
    let stream = metadata_stream(false, false, false);
    let display_prefix = start_code_offsets(&stream)[5];
    assert_eq!(
        collect_trace(&[&stream]),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte((display_prefix + 4) as u64),
            context: SyntaxContext::Stream,
            kind: MalformedKind::ForbiddenValue {
                field: SyntaxField::ExtensionIdentifier,
                value: 7,
            },
        }))
    );
}

#[test]
fn rejects_duplicate_picture_metadata_extensions() {
    let stream = metadata_stream(true, true, false);
    let offsets = start_code_offsets(&stream);
    let copyright_prefix = offsets[6];
    let display_prefix = offsets[7];

    for (prefix, identifier) in [(copyright_prefix, 4_u8), (display_prefix, 7_u8)] {
        let following = start_code_offsets(&stream)
            .into_iter()
            .find(|offset| *offset > prefix)
            .expect("another unit follows each metadata extension");
        let mut duplicate = Vec::new();
        duplicate.extend_from_slice(&stream[..following]);
        duplicate.extend_from_slice(&stream[prefix..following]);
        duplicate.extend_from_slice(&stream[following..]);
        assert_eq!(
            collect_trace(&[&duplicate]),
            Err(DecodeError::Malformed(MalformedError {
                position: StreamPosition::byte((following + 4) as u64),
                context: SyntaxContext::Stream,
                kind: MalformedKind::ForbiddenValue {
                    field: SyntaxField::ExtensionIdentifier,
                    value: u32::from(identifier),
                },
            })),
            "identifier {identifier}"
        );
    }
}

#[test]
fn rejects_a_duplicate_sequence_display_extension() {
    let bytes = fixture_bytes();
    let group = start_code_offsets(&bytes)[2];
    let display = sequence_display_payload();
    let mut duplicate = Vec::new();
    duplicate.extend_from_slice(&bytes[..group]);
    append_unit(&mut duplicate, &display);
    let second_prefix = duplicate.len();
    append_unit(&mut duplicate, &display);
    duplicate.extend_from_slice(&bytes[group..]);

    assert_eq!(
        collect_trace(&[&duplicate]),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte((second_prefix + 4) as u64),
            context: SyntaxContext::Stream,
            kind: MalformedKind::ForbiddenValue {
                field: SyntaxField::ExtensionIdentifier,
                value: 2,
            },
        }))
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
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition::byte(PAYLOAD_OFFSET),
            context: SyntaxContext::PictureDisplayExtension,
            kind: UnsupportedKind::Extension { identifier: 4 },
        }))
    );

    let display = display_payload(&[FrameCentreOffset::default()], &[true; 2]);
    assert_eq!(
        parse_copyright_extension(direct_unit(&display)),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition::byte(PAYLOAD_OFFSET),
            context: SyntaxContext::CopyrightExtension,
            kind: UnsupportedKind::Extension { identifier: 7 },
        }))
    );
}
