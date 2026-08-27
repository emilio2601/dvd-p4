use dvd_p4_mpeg2::{
    ColourPrimaries, DecodeError, DecodeLimits, HeaderTraceEvent, MalformedError, MalformedKind,
    MatrixCoefficients, Mpeg2HeaderParser, SequenceVideoFormat, StreamExpectation, StreamPosition,
    SyntaxContext, TransferCharacteristics, UnsupportedError, UnsupportedKind,
};

const FIXTURE_HEX: &str =
    include_str!("../../../testdata/generated/streams/header-trace-progressive-intra.hex");

fn fixture_bytes() -> Vec<u8> {
    FIXTURE_HEX
        .split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture contains valid hexadecimal"))
        .collect()
}

fn collect_trace(
    chunks: &[&[u8]],
    max_unit_bytes: usize,
) -> Result<Vec<HeaderTraceEvent>, DecodeError> {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits {
        max_unit_bytes,
        ..DecodeLimits::default()
    });
    let mut events = Vec::new();
    for chunk in chunks {
        parser.push(chunk, |event| events.push(event))?;
    }
    parser.finish(|event| events.push(event))?;
    Ok(events)
}

fn start_code_offsets(bytes: &[u8]) -> Vec<usize> {
    bytes
        .windows(4)
        .enumerate()
        .filter_map(|(index, window)| (window[..3] == [0, 0, 1]).then_some(index))
        .collect()
}

fn sequence_display_unit() -> Vec<u8> {
    let mut unit = vec![0, 0, 1, 0xb5];
    let mut payload = Vec::new();
    let mut bit_len = 0_usize;
    for (value, width) in [
        (2_u32, 4_u8),
        (5, 3),
        (1, 1),
        (1, 8),
        (1, 8),
        (5, 8),
        (720, 14),
        (1, 1),
        (480, 14),
        (0, 3),
    ] {
        for shift in (0..width).rev() {
            if bit_len.is_multiple_of(8) {
                payload.push(0);
            }
            if ((value >> shift) & 1) != 0 {
                payload[bit_len / 8] |= 1 << (7 - (bit_len % 8));
            }
            bit_len += 1;
        }
    }
    unit.extend_from_slice(&payload);
    unit
}

#[test]
fn parses_the_independent_ordered_header_fixture() {
    let bytes = fixture_bytes();
    let events = collect_trace(&[&bytes], 64).expect("fixture is valid");
    assert_eq!(events.len(), 7);

    let HeaderTraceEvent::SequenceExtension { parameters, .. } = events[1] else {
        panic!("second event must validate the sequence extension");
    };
    assert_eq!((parameters.width, parameters.height), (720, 576));
    assert!(parameters.progressive_sequence);

    let HeaderTraceEvent::Group(group) = events[2] else {
        panic!("third event must be a group header");
    };
    assert!(group.closed_gop);

    let HeaderTraceEvent::Picture(picture) = events[3] else {
        panic!("fourth event must be a picture header");
    };
    assert_eq!(picture.temporal_reference, 0);

    let HeaderTraceEvent::Slice(slice) = events[5] else {
        panic!("sixth event must be a slice header");
    };
    assert_eq!(slice.macroblock_row, 0);
    assert_eq!(slice.macroblock_bit_offset, 6);

    let HeaderTraceEvent::SequenceEnd(end) = events[6] else {
        panic!("final event must be sequence end");
    };
    assert_eq!(end.prefix_offset, 52);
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

    let events = collect_trace(&[&with_display], 64).expect("display metadata is supported");
    assert_eq!(events.len(), 8);
    let HeaderTraceEvent::SequenceDisplayExtension(extension) = events[2] else {
        panic!("display extension must follow the sequence extension");
    };
    assert_eq!(
        extension.display.video_format,
        SequenceVideoFormat::Unspecified
    );
    let colour = extension
        .display
        .colour_description
        .expect("fixture includes explicit colour metadata");
    assert_eq!(colour.primaries, ColourPrimaries::Bt709);
    assert_eq!(
        colour.transfer_characteristics,
        TransferCharacteristics::Bt709
    );
    assert_eq!(
        colour.matrix_coefficients,
        MatrixCoefficients::Bt470SystemsBg
    );
    assert_eq!(
        (
            extension.display.display_horizontal_size,
            extension.display.display_vertical_size,
        ),
        (720, 480)
    );

    for split in 0..=with_display.len() {
        assert_eq!(
            collect_trace(&[&with_display[..split], &with_display[split..]], 64)
                .expect("chunking cannot change display syntax"),
            events,
            "split at byte {split}"
        );
    }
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
        collect_trace(&[&misplaced], 64),
        Err(DecodeError::Unsupported(UnsupportedError {
            context: SyntaxContext::Stream,
            kind: UnsupportedKind::Extension { identifier: 2 },
            ..
        }))
    ));
}

#[test]
fn trace_is_invariant_at_every_boundary_and_random_partition() {
    let bytes = fixture_bytes();
    let expected = collect_trace(&[&bytes], 64).expect("fixture is valid");

    for split in 0..=bytes.len() {
        let actual = collect_trace(&[&bytes[..split], &bytes[split..]], 64)
            .expect("a split cannot change validity");
        assert_eq!(actual, expected, "split at byte {split}");
    }

    let byte_chunks: Vec<&[u8]> = bytes.chunks(1).collect();
    assert_eq!(
        collect_trace(&byte_chunks, 64).expect("byte chunks are valid"),
        expected
    );

    for seed in 0..64_u32 {
        let mut state = seed.wrapping_add(1);
        let mut position = 0_usize;
        let mut chunks = Vec::new();
        while position < bytes.len() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let end = position
                .saturating_add((state as usize % 11) + 1)
                .min(bytes.len());
            chunks.push(&bytes[position..end]);
            position = end;
        }
        assert_eq!(
            collect_trace(&chunks, 64).expect("random chunks are valid"),
            expected,
            "seed {seed}"
        );
    }
}

#[test]
fn truncation_is_incomplete_until_a_complete_slice_header() {
    let bytes = fixture_bytes();
    let slice_payload = start_code_offsets(&bytes)[5] + 4;
    for length in 0..=slice_payload {
        let error = collect_trace(&[&bytes[..length]], 64)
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
    let events = collect_trace(&[&bytes[..sequence_end]], 64)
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
        collect_trace(&[&without_extension], 64),
        Err(DecodeError::Unsupported(UnsupportedError {
            position: StreamPosition::byte(4),
            context: SyntaxContext::Stream,
            kind: UnsupportedKind::Mpeg1Sequence,
        }))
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
        collect_trace(&[&without_coding], 64),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte(offsets[4] as u64),
            context: SyntaxContext::Stream,
            kind: MalformedKind::UnexpectedUnit {
                expected: StreamExpectation::PictureCodingExtension,
                actual: 0x01,
            },
        }))
    );

    let mut without_slice = Vec::new();
    without_slice.extend_from_slice(&bytes[..offsets[5]]);
    without_slice.extend_from_slice(&bytes[offsets[6]..]);
    assert_eq!(
        collect_trace(&[&without_slice], 64),
        Err(DecodeError::Malformed(MalformedError {
            position: StreamPosition::byte(offsets[5] as u64),
            context: SyntaxContext::Stream,
            kind: MalformedKind::UnexpectedUnit {
                expected: StreamExpectation::Slice,
                actual: 0xb7,
            },
        }))
    );
}

#[test]
fn preserves_the_unit_allocation_limit() {
    let bytes = fixture_bytes();
    let error = collect_trace(&[&bytes], 7).expect_err("sequence header has an eight-byte payload");
    assert!(matches!(error, DecodeError::Limit(_)));
    assert_eq!(error.position(), StreamPosition::byte(11));
}
