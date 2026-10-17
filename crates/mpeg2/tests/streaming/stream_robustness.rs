//! Transport partitions belong here, independently of the semantic fixture owners.
use crate::support;

use core::convert::Infallible;
use dvd_p4_mpeg2::{
    DecodeLimits, IntraSliceDecodeError, Mpeg2Decoder, PredictedSliceDecodeError, StreamPosition,
    StreamingDecodeError, VideoEvent,
};
use std::collections::BTreeSet;
use support::{PullDecoderTestExt, VecFrameStore, fixture_bytes};

#[derive(Debug, Eq, PartialEq)]
struct ErrorObservation {
    debug: String,
    byte_position: Option<u64>,
}

#[derive(Debug, PartialEq)]
struct DecodeObservation {
    events: Vec<VideoEvent<Vec<u8>>>,
    result: Result<(), ErrorObservation>,
}

// Each row exercises a different buffering or publication shape. Numerical,
// syntax and metadata permutations are owned by the reconstruction/syntax suites.
fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    [
        (
            "I",
            include_str!("../../../../testdata/generated/streams/intra-16x16-gray.hex"),
        ),
        (
            "P",
            include_str!("../../../../testdata/generated/streams/progressive-p-32x32-motion.hex"),
        ),
        (
            "B reorder",
            include_str!("../../../../testdata/generated/streams/progressive-b-16x16-ibbp.hex"),
        ),
        (
            "field pair",
            include_str!("../../../../testdata/generated/streams/field-i-i-16x32.hex"),
        ),
        (
            "padding",
            include_str!("../../../../testdata/generated/streams/intra-18x18-padded.hex"),
        ),
        (
            "late malformed",
            include_str!(
                "../../../../testdata/generated/malformed/intra-32x32-malformed-later-slice.hex"
            ),
        ),
        (
            "late truncated",
            include_str!(
                "../../../../testdata/generated/malformed/intra-32x32-truncated-later-slice.hex"
            ),
        ),
    ]
    .into_iter()
    .map(|(name, hex)| (name, fixture_bytes(hex)))
    .collect()
}

#[test]
fn output_and_errors_are_invariant_across_chunk_partitions() {
    for (name, bytes) in fixtures() {
        let expected = decode_partition(&bytes, &[bytes.len()]);
        for ends in [(1..=bytes.len()).collect(), start_code_partition(&bytes)] {
            assert_eq!(
                decode_partition(&bytes, &ends),
                expected,
                "{name} partition {ends:?}"
            );
        }
        for split in 0..=bytes.len() {
            assert_eq!(
                decode_partition(&bytes, &[split, bytes.len()]),
                expected,
                "{name} split at {split}"
            );
        }
    }
}

#[test]
fn truncations_publish_only_complete_pictures() {
    for (name, bytes) in fixtures() {
        let complete = decode_partition(&bytes, &[bytes.len()]);
        let mut cuts = start_code_partition(&bytes);
        cuts.extend([0, bytes.len() / 2, bytes.len() - 1]);
        if name == "I" {
            cuts.extend(0..bytes.len());
        }
        // Complete streams end at sequence_end_code; only truncations end at EOF.
        cuts.retain(|&cut| cut < bytes.len());
        cuts.sort_unstable();
        cuts.dedup();
        for cut in cuts {
            let prefix = &bytes[..cut];
            let observation = decode_partition(prefix, &[cut]);
            match &observation.result {
                Ok(()) => {
                    assert!(
                        observation
                            .events
                            .iter()
                            .any(|e| matches!(e, VideoEvent::Frame(_))),
                        "{name} cut {cut} accepted EOF without a complete picture"
                    );
                    assert!(
                        matches!(observation.events.last(), Some(VideoEvent::StreamEnded {position, ..})
                        if *position == StreamPosition::byte(cut as u64)),
                        "{name} cut {cut} must end at EOF"
                    );
                }
                Err(error) => {
                    assert!(
                        error
                            .byte_position
                            .is_none_or(|position| position <= cut as u64),
                        "{name} cut {cut}: {error:?}"
                    );
                    assert!(
                        complete.events.starts_with(&observation.events),
                        "{name} cut {cut} emitted a non-prefix event"
                    );
                }
            }
            assert_eq!(
                decode_partition(prefix, &(1..=cut).collect::<Vec<_>>()),
                observation,
                "{name} cut {cut} changed with one-byte chunks"
            );
        }
    }
}

fn decode_partition(bytes: &[u8], chunk_ends: &[usize]) -> DecodeObservation {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    let mut events = Vec::new();
    let mut start = 0;
    for &end in chunk_ends {
        assert!(end >= start && end <= bytes.len());
        if let Err(error) = decoder.push(&bytes[start..end], |event| events.push(event)) {
            return DecodeObservation {
                events,
                result: Err(observe_error(&error)),
            };
        }
        start = end;
    }
    assert_eq!(start, bytes.len(), "partition must consume every byte");
    let result = decoder
        .finish(|event| events.push(event))
        .map_err(|e| observe_error(&e));
    DecodeObservation { events, result }
}

fn observe_error(error: &StreamingDecodeError<Infallible>) -> ErrorObservation {
    let byte_position = match error {
        StreamingDecodeError::Stream(error) => Some(error.position().byte_offset),
        StreamingDecodeError::IntraSlice(IntraSliceDecodeError::Syntax(error))
        | StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(error)) => {
            Some(error.position().byte_offset)
        }
        StreamingDecodeError::PredictedSlice(
            PredictedSliceDecodeError::ForwardReferenceUnavailable { position }
            | PredictedSliceDecodeError::InterReconstruction { position, .. },
        )
        | StreamingDecodeError::ReferenceUnavailable { position } => Some(position.byte_offset),
        StreamingDecodeError::Allocation { .. }
        | StreamingDecodeError::ParallelSliceWorker(_)
        | StreamingDecodeError::PredictedSlice(
            PredictedSliceDecodeError::InverseQuantization(_)
            | PredictedSliceDecodeError::FrameStorage(_)
            | PredictedSliceDecodeError::IntraReconstruction(_),
        )
        | StreamingDecodeError::IntraSlice(
            IntraSliceDecodeError::InverseQuantization(_)
            | IntraSliceDecodeError::FrameStorage(_)
            | IntraSliceDecodeError::Reconstruction(_),
        ) => None,
    };
    ErrorObservation {
        debug: format!("{error:?}"),
        byte_position,
    }
}

fn start_code_partition(bytes: &[u8]) -> Vec<usize> {
    let mut ends = BTreeSet::from([bytes.len()]);
    for (offset, window) in bytes.windows(3).enumerate() {
        if window == [0, 0, 1] {
            for end in offset..=offset.saturating_add(4).min(bytes.len()) {
                if end != 0 {
                    ends.insert(end);
                }
            }
        }
    }
    ends.into_iter().collect()
}

#[test]
fn public_header_parser_retains_split_prefixes_and_finishes_the_same_trace() {
    use dvd_p4_mpeg2::Mpeg2HeaderParser;
    let bytes = support::fixture_bytes(include_str!(
        "../../../../testdata/generated/streams/header-trace-progressive-intra.hex"
    ));
    let collect = |chunk_size| {
        let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
        let mut events = Vec::new();
        for chunk in bytes.chunks(chunk_size) {
            parser
                .push(chunk, |event| events.push(event))
                .expect("valid header fixture");
        }
        parser
            .finish(|event| events.push(event))
            .expect("complete header fixture");
        events
    };
    assert_eq!(collect(1), collect(bytes.len()));
}
