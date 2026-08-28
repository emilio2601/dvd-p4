mod common;

use dvd_p4_host::{HostDecodeError, decode_m2v_bytes, drive_m2v_bytes_events, write_visible_frame};
use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, HeaderTraceEvent, IntraSliceDecodeError, MalformedKind,
    Mpeg2HeaderParser, PictureCodingType, StreamPosition, StreamingDecodeError, SyntaxContext,
    VideoEvent,
};

use common::{
    ExpectedDecodeError, ExpectedDecodeErrorKind, ExpectedVideoEvent, ManifestCatalog,
    PictureIdentity, Sha256Digest,
};

#[derive(Debug, Eq, PartialEq)]
enum ObservedVideoEvent {
    FormatChanged,
    Picture {
        group: u32,
        coding_type: char,
        temporal_reference: u16,
    },
    EndOfSequence,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ParsedPictureIdentity {
    position: StreamPosition,
    group: u32,
    coding_type: char,
    temporal_reference: u16,
    field: Option<char>,
}

#[test]
fn manifest_decoder_vectors_are_chunk_invariant() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests() {
        let Some(expected) = manifest.decoder_evidence() else {
            continue;
        };
        let bytes = manifest.read_stream();
        let samples_per_picture = expected.visible_dimensions.samples_per_picture();
        let expected_visible_samples = samples_per_picture * expected.picture_count;

        for chunk_bytes in [1, 4_096, bytes.len()] {
            let mut output = Vec::with_capacity(
                usize::try_from(expected_visible_samples).expect("fixture output fits usize"),
            );
            let mut observed_dimensions = None;
            let report = decode_m2v_bytes(&bytes, chunk_bytes, |picture| {
                let dimensions = (picture.layout.visible_width, picture.layout.visible_height);
                if let Some(previous) = observed_dimensions {
                    assert_eq!(dimensions, previous);
                } else {
                    observed_dimensions = Some(dimensions);
                }
                write_visible_frame(&mut output, picture.layout, picture.frame.as_ref())
            })
            .unwrap_or_else(|error| panic!("decode {}: {error}", manifest.path().display()));

            assert_eq!(report.pictures, expected.picture_count);
            assert_eq!(report.visible_samples, expected_visible_samples);
            assert_eq!(
                observed_dimensions,
                Some((
                    expected.visible_dimensions.width,
                    expected.visible_dimensions.height
                ))
            );
            assert_eq!(Sha256Digest::of(&output), expected.output_sha256);

            let samples_per_picture = usize::try_from(samples_per_picture)
                .expect("fixture picture sample count fits usize");
            let picture_count =
                usize::try_from(expected.picture_count).expect("fixture picture count fits usize");
            assert_eq!(output.len(), samples_per_picture * picture_count);
            for (picture, expected_digest) in output
                .chunks_exact(samples_per_picture)
                .zip(manifest.expected_picture_sha256())
            {
                assert_eq!(Sha256Digest::of(picture), *expected_digest);
            }
            if let Some(expected_digest) = manifest.expected_final_picture_sha256() {
                assert_eq!(
                    Sha256Digest::of(&output[output.len() - samples_per_picture..]),
                    *expected_digest
                );
            }
        }
    }
}

#[test]
fn manifest_video_events_and_errors_match_decoder() {
    let catalog = ManifestCatalog::load();
    for manifest in catalog.manifests() {
        let Some(expected_events) = manifest.expected_video_events() else {
            continue;
        };
        let bytes = manifest.read_stream();
        let coded_pictures = parse_coded_pictures(&bytes);
        assert_coded_picture_order(
            manifest.path(),
            manifest.coded_picture_order(),
            &coded_pictures,
        );
        let mut observed_events = Vec::new();
        let result = drive_m2v_bytes_events(&bytes, bytes.len().max(1), |event| {
            observed_events.push(observe_video_event(event, &coded_pictures));
            Ok(())
        });

        assert_video_events(manifest.path(), expected_events, &observed_events);
        assert_decode_result(manifest.path(), manifest.expected_error(), result);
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
        VideoEvent::Frame(picture) => {
            let coded = coded_pictures
                .iter()
                .find(|coded| coded.position == picture.syntax.first_picture().header.position)
                .unwrap_or_else(|| {
                    panic!(
                        "decoded picture at {:?} lacks a parsed coded identity",
                        picture.syntax.first_picture().header.position
                    )
                });
            assert_eq!(
                coded.coding_type,
                coding_type_tag(picture.syntax.first_picture().header.coding_type)
            );
            assert_eq!(
                coded.temporal_reference,
                picture.syntax.first_picture().header.temporal_reference
            );
            ObservedVideoEvent::Picture {
                group: coded.group,
                coding_type: coded.coding_type,
                temporal_reference: coded.temporal_reference,
            }
        }
        VideoEvent::EndOfSequence(_) => ObservedVideoEvent::EndOfSequence,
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
            | (ExpectedVideoEvent::EndOfSequence, ObservedVideoEvent::EndOfSequence) => true,
            (
                ExpectedVideoEvent::Picture(expected),
                ObservedVideoEvent::Picture {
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
    match expected.kind {
        ExpectedDecodeErrorKind::None => {
            result.unwrap_or_else(|error| panic!("{}: unexpected {error:?}", manifest.display()));
        }
        ExpectedDecodeErrorKind::NotApplicable => {
            panic!(
                "{} unexpectedly has decoder error evidence",
                manifest.display()
            );
        }
        _ => {
            let error = result.expect_err("manifest expects decoding to fail with typed evidence");
            assert!(
                expected_error_matches(expected, &error),
                "{} error differs: expected {expected:?}, observed {error:?}",
                manifest.display()
            );
        }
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
