use crate::literals::*;

use crate::support;
use dvd_p4_mpeg2::{
    DecodeError, HeaderTraceEvent, MalformedKind, StreamExpectation, StreamPosition, SyntaxContext,
    UnsupportedError, UnsupportedKind,
};

const FIXTURE_HEX: &str =
    include_str!("../../../../testdata/generated/streams/header-trace-progressive-intra.hex");

fn fixture_bytes() -> Vec<u8> {
    support::fixture_bytes(FIXTURE_HEX)
}

fn sequence_display_unit() -> Vec<u8> {
    let mut stream = Vec::new();
    support::append_unit(
        &mut stream,
        0xb5,
        &sequence_display(5, Some((1, 1, 5)), 720, 480),
    );
    stream
}

#[test]
fn emits_header_contract_events_in_protocol_order() {
    use HeaderTraceEvent::*;
    let events = header_trace(&fixture_bytes(), 64).unwrap();
    assert!(matches!(
        events.as_slice(),
        [
            SequenceHeader(_),
            SequenceExtension { .. },
            Group(_),
            Picture(_),
            PictureCodingExtension { .. },
            Slice(_),
            SequenceEnd(_)
        ]
    ));
}

#[test]
fn accepts_sequence_display_metadata_in_its_sequence_extension_window() {
    let bytes = fixture_bytes();
    let group_offset = start_code_offsets(&bytes)[2];
    let display_unit = sequence_display_unit();
    let mut with_display = Vec::with_capacity(bytes.len() + display_unit.len());
    with_display.extend_from_slice(&bytes[..group_offset]);
    with_display.extend_from_slice(&display_unit);
    with_display.extend_from_slice(&bytes[group_offset..]);

    let events = header_trace(&with_display, 64).expect("display metadata is supported");
    assert_eq!(events.len(), 8);
    assert!(matches!(
        events[2],
        HeaderTraceEvent::SequenceDisplayExtension(_)
    ));
}

#[test]
fn rejects_sequence_display_metadata_after_the_window_closes() {
    let bytes = fixture_bytes();
    let picture_offset = start_code_offsets(&bytes)[3];
    let display_unit = sequence_display_unit();
    let mut misplaced = Vec::with_capacity(bytes.len() + display_unit.len());
    misplaced.extend_from_slice(&bytes[..picture_offset]);
    misplaced.extend_from_slice(&display_unit);
    misplaced.extend_from_slice(&bytes[picture_offset..]);

    assert!(matches!(
        header_trace(&misplaced, 64),
        Err(DecodeError::Unsupported(UnsupportedError {
            context: SyntaxContext::Stream,
            kind: UnsupportedKind::Extension { identifier: 2 },
            ..
        }))
    ));
}

#[test]
fn truncation_is_incomplete_until_a_complete_slice_header() {
    let bytes = fixture_bytes();
    let slice_payload = start_code_offsets(&bytes)[5] + 4;
    for length in 0..=slice_payload {
        let error = header_trace(&bytes[..length], 64)
            .expect_err("the final slice header is still incomplete");
        assert!(
            matches!(error, DecodeError::Incomplete(_)),
            "length {length}: {error:?}"
        );
    }
}

#[test]
fn accepts_clean_eof_without_a_sequence_end_code() {
    let bytes = fixture_bytes();
    let sequence_end = *start_code_offsets(&bytes)
        .last()
        .expect("fixture contains sequence_end_code");
    let events = header_trace(&bytes[..sequence_end], 64)
        .expect("EOF after a complete slice header is a valid parser boundary");

    assert_eq!(events.len(), 6);
    assert!(matches!(events.last(), Some(HeaderTraceEvent::Slice(_))));
}

#[test]
fn classifies_a_sequence_without_its_mpeg2_extension() {
    let bytes = fixture_bytes();
    let mut without_extension = Vec::new();
    without_extension.extend_from_slice(&bytes[..12]);
    without_extension.extend_from_slice(&bytes[22..]);

    assert_eq!(
        header_trace(&without_extension, 64),
        Err(unsupported(
            StreamPosition::byte(4),
            SyntaxContext::Stream,
            UnsupportedKind::Mpeg1Sequence
        ))
    );
}

#[test]
fn requires_picture_coding_extension_and_slice_in_order() {
    let bytes = fixture_bytes();
    let offsets = start_code_offsets(&bytes);

    let mut without_coding = Vec::new();
    without_coding.extend_from_slice(&bytes[..offsets[4]]);
    without_coding.extend_from_slice(&bytes[offsets[5]..]);
    assert_eq!(
        header_trace(&without_coding, 64),
        Err(malformed(
            StreamPosition::byte(offsets[4] as u64),
            SyntaxContext::Stream,
            MalformedKind::UnexpectedUnit {
                expected: StreamExpectation::PictureCodingExtension,
                actual: 0x01,
            }
        ))
    );

    let mut without_slice = Vec::new();
    without_slice.extend_from_slice(&bytes[..offsets[5]]);
    without_slice.extend_from_slice(&bytes[offsets[6]..]);
    assert_eq!(
        header_trace(&without_slice, 64),
        Err(malformed(
            StreamPosition::byte(offsets[5] as u64),
            SyntaxContext::Stream,
            MalformedKind::UnexpectedUnit {
                expected: StreamExpectation::Slice,
                actual: 0xb7,
            }
        ))
    );
}

#[test]
fn preserves_the_unit_allocation_limit() {
    let bytes = fixture_bytes();
    let error = header_trace(&bytes, 7).expect_err("sequence header has an eight-byte payload");
    assert!(matches!(error, DecodeError::Limit(_)));
    assert_eq!(error.position(), StreamPosition::byte(11));
}
