mod common;

use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    panic,
};

use dvd_p4_host::{HostDecodeError, drive_m2v_events, write_visible_frame};
use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, HeaderTraceEvent, IntraSliceDecodeError, MalformedKind,
    Mpeg2HeaderParser, PictureCodingType, StreamEndReason, StreamPosition, StreamingDecodeError,
    SyntaxContext, VideoEvent,
};

use common::{
    ExpectedDecodeError, ExpectedDecodeErrorKind, ExpectedStreamEndReason, ExpectedVideoEvent,
    ManifestCatalog, PictureIdentity, Sha256Digest,
};

#[derive(Debug, Eq, PartialEq)]
enum ObservedVideoEvent {
    FormatChanged,
    Frame {
        group: u32,
        coding_type: char,
        temporal_reference: u16,
    },
    StreamEnded(StreamEndReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ParsedPictureIdentity {
    position: StreamPosition,
    group: u32,
    coding_type: char,
    temporal_reference: u16,
    field: Option<char>,
}

#[derive(Clone, Copy, Debug)]
enum PartitionPlan {
    Whole,
    Bytewise,
    StartCodeBoundaries,
    DeterministicRandom,
}

#[test]
fn every_generated_stream_has_one_valid_typed_manifest() {
    let catalog = ManifestCatalog::load();
    catalog.assert_complete_fixture_coverage();
}

#[test]
fn manifests_reject_unknown_duplicate_missing_and_inconsistent_facets() {
    let catalog = ManifestCatalog::load();
    let source = catalog
        .manifests()
        .iter()
        .find(|manifest| manifest.path().ends_with("intra-16x16-gray.txt"))
        .expect("representative manifest is present");
    let text = fs::read_to_string(source.path()).expect("manifest is readable");
    let invalid = [
        format!("{text}unknown_field=value\n"),
        format!("{text}schema_version=4\n"),
        text.replacen("coded_picture_order=g0:I:0\n", "", 1),
        text.replacen("source_kind=manual", "source_kind=tool-generated", 1),
        text.replacen(
            "redistribution_classification=project-authored redistributable fixture",
            "redistribution_classification=unknown",
            1,
        ),
        text.replacen("expected_error_position=none\n", "", 1),
        text.replacen(
            "expected_frame_sha256=g0:I:0@",
            "expected_frame_sha256=g0:P:0@",
            1,
        ),
    ];
    for record in invalid {
        assert!(
            panic::catch_unwind(|| catalog.parse_text_for_test(source.path(), &record)).is_err(),
            "strict facet validation must reject the record"
        );
    }
}

#[test]
fn negative_records_have_no_frame_or_sample_evidence() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests().iter().filter(|manifest| {
        manifest
            .stream_path()
            .to_string_lossy()
            .contains("/malformed/")
    }) {
        assert!(manifest.output_frame_order().is_empty());
        assert!(!manifest.coded_picture_order().is_empty());
        assert!(manifest.decoder_evidence().is_none());
        assert!(manifest.expected_frame_sha256().is_empty());
    }
}

#[test]
fn parser_only_manifest_vectors_match_under_all_partition_plans() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests().iter().filter(|manifest| {
        manifest.expected_error().is_none() && manifest.decoder_evidence().is_none()
    }) {
        let bytes = manifest.read_stream();
        let expected = observe_headers(&bytes, PartitionPlan::Whole);
        for plan in [
            PartitionPlan::Bytewise,
            PartitionPlan::StartCodeBoundaries,
            PartitionPlan::DeterministicRandom,
        ] {
            assert_eq!(
                observe_headers(&bytes, plan),
                expected,
                "{} header events differ with {plan:?}",
                manifest.path().display()
            );
        }
    }
}

#[test]
fn successful_manifest_vectors_match_with_representative_transport_plans() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests() {
        let Some(expected_samples) = manifest.decoder_evidence() else {
            continue;
        };
        let Some(expected_result) = manifest.expected_error() else {
            continue;
        };
        if expected_result.kind != ExpectedDecodeErrorKind::None {
            continue;
        }

        let bytes = manifest.read_stream();
        let coded_frames = parse_coded_pictures(&bytes);
        assert_coded_picture_order(
            manifest.path(),
            manifest.coded_picture_order(),
            &coded_frames,
        );
        let samples_per_frame = expected_samples.visible_dimensions.samples_per_frame();
        let expected_visible_samples = samples_per_frame * expected_samples.frame_count;

        for plan in [
            PartitionPlan::Whole,
            PartitionPlan::Bytewise,
            PartitionPlan::StartCodeBoundaries,
            PartitionPlan::DeterministicRandom,
        ] {
            let transport_fixture = matches!(
                manifest.path().file_stem().and_then(|name| name.to_str()),
                Some(
                    "intra-16x16-gray"
                        | "progressive-b-16x16-ibbp"
                        | "field-i-i-16x32"
                        | "intra-18x18-padded"
                )
            );
            if !matches!(plan, PartitionPlan::Whole) && !transport_fixture {
                continue;
            }
            let mut reader = PartitionedReader::new(&bytes, partition_ends(&bytes, plan));
            let mut output = Vec::with_capacity(
                usize::try_from(expected_visible_samples).expect("fixture output fits usize"),
            );
            let mut observed_dimensions = None;
            let mut observed_events = Vec::new();
            let report = drive_m2v_events(&mut reader, bytes.len().max(1), |event| {
                if let VideoEvent::Frame(frame) = &event {
                    let dimensions = (frame.layout.visible_width, frame.layout.visible_height);
                    if let Some(previous) = observed_dimensions {
                        assert_eq!(dimensions, previous);
                    } else {
                        observed_dimensions = Some(dimensions);
                    }
                    write_visible_frame(&mut output, frame.layout, frame.frame.as_ref())?;
                }
                observed_events.push(observe_video_event(event, &coded_frames));
                Ok(())
            })
            .unwrap_or_else(|error| {
                panic!(
                    "decode {} with {plan:?}: {error}",
                    manifest.path().display()
                )
            });

            assert_eq!(report.frames, expected_samples.frame_count);
            assert_eq!(report.visible_samples, expected_visible_samples);
            assert_eq!(
                observed_dimensions,
                Some((
                    expected_samples.visible_dimensions.width,
                    expected_samples.visible_dimensions.height
                ))
            );
            if let Some(expected_digest) = expected_samples.output_sha256.as_ref() {
                assert_eq!(Sha256Digest::of(&output), *expected_digest);
            }

            let samples_per_frame =
                usize::try_from(samples_per_frame).expect("fixture frame sample count fits usize");
            let frame_count = usize::try_from(expected_samples.frame_count)
                .expect("fixture frame count fits usize");
            assert_eq!(output.len(), samples_per_frame * frame_count);
            for (identity, expected_digest) in manifest.expected_frame_sha256() {
                let index = manifest
                    .output_frame_order()
                    .iter()
                    .position(|candidate| candidate == identity)
                    .expect("manifest parser validates keyed frame identities");
                let start = index * samples_per_frame;
                let end = start + samples_per_frame;
                assert_eq!(Sha256Digest::of(&output[start..end]), *expected_digest);
            }
            assert_video_events(
                manifest.path(),
                manifest
                    .expected_video_events()
                    .expect("successful decoder fixture has event evidence"),
                &observed_events,
            );
        }
    }
}

fn observe_headers(bytes: &[u8], plan: PartitionPlan) -> Vec<HeaderTraceEvent> {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut events = Vec::new();
    let mut start = 0;
    for end in partition_ends(bytes, plan) {
        parser
            .push(&bytes[start..end], &mut |event| events.push(event))
            .expect("manifest header partition parses");
        start = end;
    }
    parser
        .finish(&mut |event| events.push(event))
        .expect("manifest header partition finishes");
    events
}

#[test]
fn malformed_manifest_events_and_errors_match_decoder() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests() {
        let Some(expected_result) = manifest.expected_error() else {
            continue;
        };
        if expected_result.kind == ExpectedDecodeErrorKind::None {
            continue;
        }
        let bytes = manifest.read_stream();
        let coded_pictures = parse_coded_pictures(&bytes);
        assert_coded_picture_order(
            manifest.path(),
            manifest.coded_picture_order(),
            &coded_pictures,
        );
        let mut observed_events = Vec::new();
        let mut reader = PartitionedReader::new(&bytes, vec![bytes.len()]);
        let result = drive_m2v_events(&mut reader, bytes.len().max(1), |event| {
            observed_events.push(observe_video_event(event, &coded_pictures));
            Ok(())
        });

        assert_video_events(
            manifest.path(),
            manifest
                .expected_video_events()
                .expect("decoder fixture has event evidence"),
            &observed_events,
        );
        assert_decode_result(manifest.path(), expected_result, result);
    }
}

struct PartitionedReader<'a> {
    bytes: &'a [u8],
    ends: Vec<usize>,
    position: usize,
    next_end: usize,
}

impl<'a> PartitionedReader<'a> {
    fn new(bytes: &'a [u8], ends: Vec<usize>) -> Self {
        assert_eq!(ends.last().copied(), Some(bytes.len()));
        assert!(ends.windows(2).all(|pair| pair[0] < pair[1]));
        Self {
            bytes,
            ends,
            position: 0,
            next_end: 0,
        }
    }
}

impl Read for PartitionedReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.position == self.bytes.len() {
            return Ok(0);
        }
        while self.ends[self.next_end] == self.position {
            self.next_end += 1;
        }
        let available = self.ends[self.next_end] - self.position;
        let count = available.min(buffer.len());
        buffer[..count].copy_from_slice(&self.bytes[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

fn partition_ends(bytes: &[u8], plan: PartitionPlan) -> Vec<usize> {
    match plan {
        PartitionPlan::Whole => vec![bytes.len()],
        PartitionPlan::Bytewise => (1..=bytes.len()).collect(),
        PartitionPlan::StartCodeBoundaries => {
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
        PartitionPlan::DeterministicRandom => {
            let mut state = bytes.iter().fold(0x811c_9dc5_u32, |state, byte| {
                state.wrapping_mul(16_777_619) ^ u32::from(*byte)
            });
            let mut position = 0;
            let mut ends = Vec::new();
            while position < bytes.len() {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                position = position
                    .saturating_add((state as usize % 8_192) + 1)
                    .min(bytes.len());
                ends.push(position);
            }
            ends
        }
    }
}

fn parse_coded_pictures(bytes: &[u8]) -> Vec<ParsedPictureIdentity> {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut pictures = Vec::new();
    let mut group = 0_u32;
    let mut saw_group = false;
    let mut saw_picture = false;
    let mut observe = |event| match event {
        HeaderTraceEvent::Group(_) => {
            if saw_group || saw_picture {
                group = group.checked_add(1).expect("fixture GOP index fits u32");
            }
            saw_group = true;
        }
        HeaderTraceEvent::Picture(picture) => {
            saw_picture = true;
            pictures.push(ParsedPictureIdentity {
                position: picture.position,
                group,
                coding_type: coding_type_tag(picture.coding_type),
                temporal_reference: picture.temporal_reference,
                field: None,
            });
        }
        HeaderTraceEvent::PictureCodingExtension {
            picture, coding, ..
        } => {
            let parsed = pictures
                .iter_mut()
                .rev()
                .find(|parsed| parsed.position == picture.position)
                .expect("coding extension follows its parsed picture header");
            parsed.field = match coding.picture_structure {
                dvd_p4_mpeg2::PictureStructure::TopField => Some('T'),
                dvd_p4_mpeg2::PictureStructure::BottomField => Some('B'),
                dvd_p4_mpeg2::PictureStructure::Frame => None,
            };
        }
        _ => {}
    };
    parser
        .push(bytes, &mut observe)
        .expect("manifest stream headers parse");
    parser
        .finish(&mut observe)
        .expect("manifest stream headers finish");
    pictures
}

fn assert_coded_picture_order(
    manifest: &std::path::Path,
    expected: &[PictureIdentity],
    observed: &[ParsedPictureIdentity],
) {
    assert_eq!(
        expected.len(),
        observed.len(),
        "{} coded picture count differs",
        manifest.display()
    );
    for (index, (expected, observed)) in expected.iter().zip(observed).enumerate() {
        assert!(
            expected.group() == observed.group
                && expected.coding_type() == observed.coding_type
                && expected.temporal_reference() == observed.temporal_reference
                && expected.field() == observed.field,
            "{} coded picture {index} differs: expected {expected:?}, observed {observed:?}",
            manifest.display()
        );
    }
}

fn observe_video_event(
    event: dvd_p4_host::HostVideoEvent,
    coded_pictures: &[ParsedPictureIdentity],
) -> ObservedVideoEvent {
    match event {
        VideoEvent::FormatChanged(_) => ObservedVideoEvent::FormatChanged,
        VideoEvent::Frame(frame) => {
            let coded = coded_pictures
                .iter()
                .find(|coded| coded.position == frame.syntax.first_picture().header.position)
                .unwrap_or_else(|| {
                    panic!(
                        "decoded frame at {:?} lacks a parsed coded identity",
                        frame.syntax.first_picture().header.position
                    )
                });
            assert_eq!(
                coded.coding_type,
                coding_type_tag(frame.syntax.first_picture().header.coding_type)
            );
            assert_eq!(
                coded.temporal_reference,
                frame.syntax.first_picture().header.temporal_reference
            );
            ObservedVideoEvent::Frame {
                group: coded.group,
                coding_type: coded.coding_type,
                temporal_reference: coded.temporal_reference,
            }
        }
        VideoEvent::StreamEnded { reason, .. } => ObservedVideoEvent::StreamEnded(reason),
    }
}

fn coding_type_tag(coding_type: PictureCodingType) -> char {
    match coding_type {
        PictureCodingType::I => 'I',
        PictureCodingType::P => 'P',
        PictureCodingType::B => 'B',
    }
}

fn assert_video_events(
    manifest: &std::path::Path,
    expected: &[ExpectedVideoEvent],
    observed: &[ObservedVideoEvent],
) {
    assert_eq!(
        expected.len(),
        observed.len(),
        "{} video event count differs",
        manifest.display()
    );
    for (index, (expected, observed)) in expected.iter().zip(observed).enumerate() {
        let matches = match (expected, observed) {
            (ExpectedVideoEvent::FormatChanged, ObservedVideoEvent::FormatChanged)
            | (
                ExpectedVideoEvent::StreamEnded(ExpectedStreamEndReason::SequenceEndCode),
                ObservedVideoEvent::StreamEnded(StreamEndReason::SequenceEndCode),
            )
            | (
                ExpectedVideoEvent::StreamEnded(ExpectedStreamEndReason::CleanEof),
                ObservedVideoEvent::StreamEnded(StreamEndReason::CleanEof),
            ) => true,
            (
                ExpectedVideoEvent::Frame(expected),
                ObservedVideoEvent::Frame {
                    group,
                    coding_type,
                    temporal_reference,
                },
            ) => {
                expected.group() == *group
                    && expected.coding_type() == *coding_type
                    && expected.temporal_reference() == *temporal_reference
            }
            _ => false,
        };
        assert!(
            matches,
            "{} video event {index} differs: expected {expected:?}, observed {observed:?}",
            manifest.display()
        );
    }
}

fn assert_decode_result(
    manifest: &std::path::Path,
    expected: ExpectedDecodeError,
    result: Result<dvd_p4_host::DecodeReport, HostDecodeError>,
) {
    if expected.kind == ExpectedDecodeErrorKind::None {
        result.unwrap_or_else(|error| panic!("{}: unexpected {error:?}", manifest.display()));
    } else {
        let error = result.expect_err("manifest expects decoding to fail with typed evidence");
        assert!(
            expected_error_matches(expected, &error),
            "{} error differs: expected {expected:?}, observed {error:?}",
            manifest.display()
        );
    }
}

fn expected_error_matches(expected: ExpectedDecodeError, error: &HostDecodeError) -> bool {
    let Some(expected_position) = expected.position else {
        return false;
    };
    match (expected.kind, error) {
        (
            ExpectedDecodeErrorKind::StreamMissingMacroblocks,
            HostDecodeError::Decoder(StreamingDecodeError::Stream(DecodeError::Malformed(error))),
        ) => {
            error.position == expected_position
                && error.context == SyntaxContext::PictureData
                && matches!(error.kind, MalformedKind::MissingMacroblocks { .. })
        }
        (
            ExpectedDecodeErrorKind::StreamOverlappingSlice,
            HostDecodeError::Decoder(StreamingDecodeError::Stream(DecodeError::Malformed(error))),
        ) => {
            error.position == expected_position
                && error.context == SyntaxContext::PictureData
                && matches!(error.kind, MalformedKind::OverlappingSlice { .. })
        }
        (
            ExpectedDecodeErrorKind::IntraSliceNonZeroPadding,
            HostDecodeError::Decoder(StreamingDecodeError::IntraSlice(
                IntraSliceDecodeError::Syntax(DecodeError::Malformed(error)),
            )),
        ) => {
            error.position == expected_position
                && error.context == SyntaxContext::Macroblock
                && error.kind == MalformedKind::NonZeroPadding
        }
        (
            ExpectedDecodeErrorKind::IntraSliceIncompleteBlock,
            HostDecodeError::Decoder(StreamingDecodeError::IntraSlice(
                IntraSliceDecodeError::Syntax(DecodeError::Incomplete(error)),
            )),
        ) => error.position == expected_position && error.context == SyntaxContext::Block,
        _ => false,
    }
}
