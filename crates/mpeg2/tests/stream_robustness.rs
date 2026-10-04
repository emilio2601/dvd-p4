mod support;

use core::convert::Infallible;
use std::{collections::BTreeSet, fs, path::Path};

use dvd_p4_mpeg2::{
    DecodeLimits, FrameLayout, FrameStore, IntraSliceDecodeError, Mpeg2Decoder,
    PictureCodingExtension, PictureHeader, PredictedSliceDecodeError, PresentationInfo,
    StreamPosition, StreamingDecodeError, VideoEvent, VideoFormat, hash_visible_frame,
};
use support::PullDecoderTestExt;

#[derive(Clone, Copy, Debug, Default)]
struct VecFrameStore;

impl FrameStore for VecFrameStore {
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

#[derive(Clone, Debug, Eq, PartialEq)]
enum EventObservation {
    FormatChanged(VideoFormat),
    Picture {
        picture: PictureHeader,
        coding: PictureCodingExtension,
        layout: FrameLayout,
        slice_count: u16,
        presentation: PresentationInfo,
        visible_sha256: [u8; 32],
    },
    StreamEnded(StreamPosition),
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ErrorObservation {
    debug: String,
    byte_position: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct DecodeObservation {
    events: Vec<EventObservation>,
    result: Result<(), ErrorObservation>,
}

struct Fixture {
    name: String,
    bytes: Vec<u8>,
    exhaustive: bool,
}

#[test]
fn output_and_errors_are_invariant_across_chunk_partitions() {
    for fixture in fixtures() {
        let expected = decode_partition(&fixture.bytes, &[fixture.bytes.len()]);

        let one_byte = (1..=fixture.bytes.len()).collect::<Vec<_>>();
        assert_eq!(
            decode_partition(&fixture.bytes, &one_byte),
            expected,
            "{} one-byte chunks",
            fixture.name
        );

        let start_code_chunks = start_code_partition(&fixture.bytes);
        assert_eq!(
            decode_partition(&fixture.bytes, &start_code_chunks),
            expected,
            "{} start-code boundaries",
            fixture.name
        );

        if fixture.exhaustive {
            for split in 0..=fixture.bytes.len() {
                assert_eq!(
                    decode_partition(&fixture.bytes, &[split, fixture.bytes.len()]),
                    expected,
                    "{} split at {split}",
                    fixture.name
                );
            }
        }

        let seed_count = if fixture.exhaustive { 16 } else { 2 };
        for seed in 0..seed_count {
            let chunks = random_partition(&fixture.bytes, seed, fixture.exhaustive);
            assert_eq!(
                decode_partition(&fixture.bytes, &chunks),
                expected,
                "{} random seed {seed}",
                fixture.name
            );
        }
    }
}

#[test]
fn truncations_fail_unless_eof_follows_a_complete_picture() {
    for fixture in fixtures() {
        let complete = decode_partition(&fixture.bytes, &[fixture.bytes.len()]);
        let cuts = truncation_points(&fixture);
        for cut in cuts {
            let prefix = &fixture.bytes[..cut];
            let observation = decode_partition(prefix, &[prefix.len()]);
            match &observation.result {
                Ok(()) => {
                    assert!(
                        observation
                            .events
                            .iter()
                            .any(|event| matches!(event, EventObservation::Picture { .. })),
                        "{} cut {cut} accepted EOF without a complete picture",
                        fixture.name
                    );
                    assert!(matches!(
                        observation.events.last(),
                        Some(EventObservation::StreamEnded(position))
                            if *position == StreamPosition::byte(cut as u64)
                    ));
                }
                Err(error) => {
                    if let Some(position) = error.byte_position {
                        assert!(
                            position <= cut as u64,
                            "{} cut {cut} reported byte {position}",
                            fixture.name
                        );
                    }
                    assert!(
                        complete.events.starts_with(&observation.events),
                        "{} cut {cut} emitted a non-prefix event",
                        fixture.name
                    );
                }
            }

            if fixture.exhaustive {
                let one_byte = (1..=prefix.len()).collect::<Vec<_>>();
                assert_eq!(
                    decode_partition(prefix, &one_byte),
                    observation,
                    "{} truncated cut {cut} changed with one-byte chunks",
                    fixture.name
                );
            }
        }
    }
}

fn fixtures() -> Vec<Fixture> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut paths = [
        root.join("testdata/generated/streams"),
        root.join("testdata/generated/malformed"),
    ]
    .into_iter()
    .flat_map(|directory| {
        fs::read_dir(&directory)
            .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
            .map(|entry| entry.expect("fixture directory entry is readable").path())
            .filter(|path| {
                matches!(
                    path.extension().and_then(|value| value.to_str()),
                    Some("hex" | "m2v")
                )
            })
            .collect::<Vec<_>>()
    })
    .collect::<Vec<_>>();
    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let bytes = match path.extension().and_then(|value| value.to_str()) {
                Some("hex") => decode_hex(&path),
                Some("m2v") => fs::read(&path)
                    .unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
                _ => unreachable!("fixture extension was filtered"),
            };
            Fixture {
                name: path
                    .file_name()
                    .expect("fixture has a file name")
                    .to_string_lossy()
                    .into_owned(),
                exhaustive: bytes.len() <= 512,
                bytes,
            }
        })
        .collect()
}

fn decode_hex(path: &Path) -> Vec<u8> {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture hexadecimal byte is valid"))
        .collect()
}

fn decode_partition(bytes: &[u8], chunk_ends: &[usize]) -> DecodeObservation {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecFrameStore);
    let mut events = Vec::new();
    let mut start = 0;
    for &end in chunk_ends {
        assert!(end >= start && end <= bytes.len());
        if end == start {
            continue;
        }
        if let Err(error) = decoder.push(&bytes[start..end], |event| {
            events.push(observe_event(event));
        }) {
            return DecodeObservation {
                events,
                result: Err(observe_error(&error)),
            };
        }
        start = end;
    }
    assert_eq!(start, bytes.len(), "partition must consume every byte");
    let result = decoder
        .finish(|event| {
            events.push(observe_event(event));
        })
        .map_err(|error| observe_error(&error));
    DecodeObservation { events, result }
}

fn observe_event(event: VideoEvent<Vec<u8>>) -> EventObservation {
    match event {
        VideoEvent::FormatChanged(format) => EventObservation::FormatChanged(format),
        VideoEvent::Frame(picture) => EventObservation::Picture {
            picture: picture.syntax.first_picture().header,
            coding: picture.syntax.first_picture().coding,
            layout: picture.layout,
            slice_count: picture.syntax.first_picture().slice_count,
            presentation: picture.presentation,
            visible_sha256: hash_visible_frame(picture.layout, picture.frame.as_ref())
                .expect("decoder frame matches checked layout")
                .sha256,
        },
        VideoEvent::StreamEnded { position, .. } => EventObservation::StreamEnded(position),
    }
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

fn random_partition(bytes: &[u8], seed: u32, small_chunks: bool) -> Vec<usize> {
    let mut state = seed.wrapping_add(1);
    let mut position = 0;
    let mut ends = Vec::new();
    let maximum = if small_chunks { 17 } else { 8_192 };
    while position < bytes.len() {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        position = position
            .saturating_add((state as usize % maximum) + 1)
            .min(bytes.len());
        ends.push(position);
    }
    ends
}

fn truncation_points(fixture: &Fixture) -> Vec<usize> {
    if fixture.exhaustive {
        return (0..fixture.bytes.len()).collect();
    }

    let mut cuts = BTreeSet::from([0]);
    let start_codes = fixture
        .bytes
        .windows(3)
        .enumerate()
        .filter_map(|(offset, window)| (window == [0, 0, 1]).then_some(offset))
        .collect::<Vec<_>>();
    let stride = start_codes.len().div_ceil(4).max(1);
    for &offset in start_codes.iter().step_by(stride) {
        cuts.insert(offset);
    }
    cuts.extend((0..fixture.bytes.len()).step_by(64 * 1_024));
    cuts.extend(fixture.bytes.len().saturating_sub(2)..fixture.bytes.len());
    cuts.into_iter().collect()
}
