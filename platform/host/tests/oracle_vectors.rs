#[path = "../../../testdata/mpeg2_catalog.rs"]
mod catalog;

use std::{collections::BTreeSet, fmt::Write as _, fs, path::PathBuf};

use dvd_p4_host::{HostDecodeError, drive_m2v_events, write_visible_frame};
use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, HeaderTraceEvent, IntraSliceDecodeError, MalformedKind,
    Mpeg2HeaderParser, PictureStructure, StreamEndReason, StreamPosition, StreamingDecodeError,
    SyntaxContext, VideoEvent,
};
use sha2::{Digest as _, Sha256};

use catalog::{Expected, FIXTURES, Fixture, Picture, Rejection};

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Format,
    Frame(Picture),
    End(StreamEndReason),
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut output, byte| {
            write!(output, "{byte:02x}").unwrap();
            output
        })
}

fn read_fixture(fixture: &Fixture) -> Vec<u8> {
    let path = root().join(fixture.path);
    let bytes = if path.extension().is_some_and(|extension| extension == "hex") {
        fs::read_to_string(path)
            .expect("read hexadecimal fixture")
            .split_ascii_whitespace()
            .map(|byte| u8::from_str_radix(byte, 16).expect("fixture byte"))
            .collect()
    } else {
        fs::read(path).expect("read binary fixture")
    };
    assert_eq!(digest(&bytes), fixture.sha256, "{} input", fixture.path);
    bytes
}

#[test]
fn catalog_covers_generated_inputs_and_verifies_their_digests() {
    let actual: BTreeSet<_> = ["streams", "malformed"]
        .into_iter()
        .flat_map(|directory| {
            fs::read_dir(root().join("testdata/generated").join(directory))
                .expect("fixture directory")
                .map(|entry| entry.expect("fixture entry").path())
                .filter(|path| {
                    path.extension()
                        .is_some_and(|extension| extension == "hex" || extension == "m2v")
                })
        })
        .map(|path| {
            path.strip_prefix(root())
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let declared: BTreeSet<_> = FIXTURES
        .iter()
        .map(|fixture| fixture.path.to_owned())
        .collect();
    assert_eq!(declared.len(), FIXTURES.len(), "duplicate catalog inputs");
    assert_eq!(declared, actual);
    for fixture in FIXTURES {
        read_fixture(fixture);
    }
}

#[test]
fn fixture_oracles_match_coded_order_pixels_events_and_errors() {
    for fixture in FIXTURES {
        check_fixture(fixture, usize::MAX);
    }
}

#[test]
fn host_bytewise_reads_preserve_b_picture_output_order() {
    // Stage 1 owns the full transport matrix. This checks the host Read adapter.
    let fixture = FIXTURES
        .iter()
        .find(|fixture| fixture.path.ends_with("progressive-b-16x16-ibbp.hex"))
        .expect("B-picture host transport fixture");
    check_fixture(fixture, 1);
}

// Keep each fixture's input, output, event, and failure assertions together.
#[allow(clippy::too_many_lines)]
fn check_fixture(fixture: &Fixture, chunk_size: usize) {
    let bytes = read_fixture(fixture);
    let coded = coded_pictures(&bytes);
    assert_eq!(
        coded
            .iter()
            .map(|(_, picture)| *picture)
            .collect::<Vec<_>>(),
        fixture.coded,
        "{} coded picture order",
        fixture.path
    );
    if matches!(fixture.expected, Expected::HeadersOnly) {
        assert_header_fixture(&bytes);
        return;
    }
    let mut output = Vec::new();
    let mut events = Vec::new();
    let mut dimensions = Vec::new();
    let result = drive_m2v_events(
        &mut bytes.as_slice(),
        chunk_size.min(bytes.len()).max(1),
        |event| {
            events.push(match event {
                VideoEvent::FormatChanged(_) => Event::Format,
                VideoEvent::Frame(frame) => {
                    let header = frame.syntax.first_picture().header;
                    let (_, picture) = coded
                        .iter()
                        .find(|(position, _)| *position == header.position)
                        .expect("output frame refers to a coded picture");
                    assert_eq!(
                        (header.coding_type, header.temporal_reference),
                        (picture.1, picture.2)
                    );
                    dimensions.push((frame.layout.visible_width, frame.layout.visible_height));
                    write_visible_frame(&mut output, frame.layout, frame.frame.as_ref())?;
                    Event::Frame((picture.0, picture.1, picture.2, None))
                }
                VideoEvent::StreamEnded { reason, .. } => Event::End(reason),
            });
            Ok(())
        },
    );
    match &fixture.expected {
        Expected::Decoded {
            dimensions: expected_dimensions,
            frames,
            sha256,
        } => {
            assert!(
                sha256.is_some()
                    || (!frames.is_empty() && frames.iter().all(|(_, hash)| hash.is_some())),
                "{} lacks complete pixel evidence",
                fixture.path
            );
            let report = result.unwrap_or_else(|error| panic!("{}: {error}", fixture.path));
            let (width, height) = *expected_dimensions;
            let samples = usize::from(width) * usize::from(height)
                + 2 * usize::from(width.div_ceil(2)) * usize::from(height.div_ceil(2));
            assert_eq!(
                dimensions,
                vec![*expected_dimensions; frames.len()],
                "{} dimensions",
                fixture.path
            );
            assert_eq!(report.frames, frames.len() as u64);
            assert_eq!(report.visible_samples, (samples * frames.len()) as u64);
            assert_eq!(output.len(), samples * frames.len());
            if let Some(expected) = sha256 {
                assert_eq!(digest(&output), *expected, "{} output", fixture.path);
            }
            for ((picture, expected), pixels) in frames.iter().zip(output.chunks_exact(samples)) {
                if let Some(expected) = expected {
                    assert_eq!(
                        digest(pixels),
                        *expected,
                        "{} {picture:?} pixels",
                        fixture.path
                    );
                }
            }
            let expected: Vec<_> = std::iter::once(Event::Format)
                .chain(frames.iter().map(|(picture, _)| Event::Frame(*picture)))
                .chain(std::iter::once(Event::End(
                    StreamEndReason::SequenceEndCode,
                )))
                .collect();
            assert_eq!(events, expected, "{} event sequence", fixture.path);
        }
        Expected::Rejected(kind, position) => {
            assert_eq!(events, [Event::Format], "{} partial output", fixture.path);
            assert!(output.is_empty());
            let error = result.expect_err("fixture must fail");
            assert_eq!(
                rejection(&error),
                Some((kind, *position)),
                "{} {error:?}",
                fixture.path
            );
        }
        Expected::HeadersOnly => unreachable!(),
    }
}

fn coded_pictures(bytes: &[u8]) -> Vec<(StreamPosition, Picture)> {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut pictures = Vec::new();
    let mut group = 0;
    let mut saw_group = false;
    let mut observe = |event| match event {
        HeaderTraceEvent::Group(_) => {
            if saw_group || !pictures.is_empty() {
                group += 1;
            }
            saw_group = true;
        }
        HeaderTraceEvent::Picture(picture) => pictures.push((
            picture.position,
            (group, picture.coding_type, picture.temporal_reference, None),
        )),
        HeaderTraceEvent::PictureCodingExtension {
            picture, coding, ..
        } => {
            let (_, identity) = pictures
                .iter_mut()
                .rev()
                .find(|(position, _)| *position == picture.position)
                .expect("coding extension follows picture");
            identity.3 = match coding.picture_structure {
                PictureStructure::Frame => None,
                field => Some(field),
            };
        }
        _ => {}
    };
    parser
        .push(bytes, &mut observe)
        .expect("fixture headers parse");
    parser.finish(&mut observe).expect("fixture headers finish");
    pictures
}

fn rejection(error: &HostDecodeError) -> Option<(&Rejection, StreamPosition)> {
    match error {
        HostDecodeError::Decoder(StreamingDecodeError::Stream(DecodeError::Malformed(error)))
            if error.context == SyntaxContext::PictureData =>
        {
            match error.kind {
                MalformedKind::MissingMacroblocks { .. } => {
                    Some((&Rejection::MissingMacroblocks, error.position))
                }
                MalformedKind::OverlappingSlice { .. } => {
                    Some((&Rejection::OverlappingSlice, error.position))
                }
                _ => None,
            }
        }
        HostDecodeError::Decoder(StreamingDecodeError::IntraSlice(
            IntraSliceDecodeError::Syntax(DecodeError::Malformed(error)),
        )) if error.context == SyntaxContext::Macroblock
            && error.kind == MalformedKind::NonZeroPadding =>
        {
            Some((&Rejection::NonZeroPadding, error.position))
        }
        HostDecodeError::Decoder(StreamingDecodeError::IntraSlice(
            IntraSliceDecodeError::Syntax(DecodeError::Incomplete(error)),
        )) if error.context == SyntaxContext::Block => {
            Some((&Rejection::IncompleteBlock, error.position))
        }
        _ => None,
    }
}

fn assert_header_fixture(bytes: &[u8]) {
    let mut parser = Mpeg2HeaderParser::new(DecodeLimits::default());
    let mut events = Vec::new();
    parser.push(bytes, &mut |event| events.push(event)).unwrap();
    parser.finish(&mut |event| events.push(event)).unwrap();
    let [
        HeaderTraceEvent::SequenceHeader(sequence),
        HeaderTraceEvent::SequenceExtension { extension, .. },
        HeaderTraceEvent::Group(_),
        HeaderTraceEvent::Picture(_),
        HeaderTraceEvent::PictureCodingExtension { .. },
        HeaderTraceEvent::Slice(slice),
        HeaderTraceEvent::SequenceEnd(end),
    ] = events.as_slice()
    else {
        panic!("header fixture event order: {events:?}")
    };
    assert_eq!(
        (sequence.horizontal_size_value, sequence.vertical_size_value),
        (720, 576)
    );
    assert_eq!(extension.profile_and_level_indication, 0x48);
    assert!(extension.progressive_sequence);
    assert_eq!(
        (
            slice.macroblock_row,
            slice.quantizer_scale_code,
            slice.macroblock_bit_offset
        ),
        (0, 8, 6)
    );
    assert_eq!(
        slice.position,
        StreamPosition {
            byte_offset: 51,
            bit_offset: 0
        }
    );
    assert_eq!((end.prefix_offset, end.payload_offset), (52, 56));
}
