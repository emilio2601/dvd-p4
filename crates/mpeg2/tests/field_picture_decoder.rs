mod field_picture_fixture_support;
mod support;

use core::convert::Infallible;
use std::{cell::Cell, rc::Rc};

use dvd_p4_mpeg2::{
    CodedFrameKind, DecodeError, DecodeLimits, DecodeProfileStage, DecodeProfiler, FieldParity,
    FrameLayout, FrameStore, MalformedError, MalformedKind, Mpeg2Decoder, PictureCodingType,
    PictureStructure, PresentationCadence, StreamPosition, StreamingDecodeError, SyntaxContext,
    VideoEvent,
};

use field_picture_fixture_support::{
    LiteralFieldParity, concealment_i_i_stream, missing_first_field_tail_stream,
    neutral_first_i_field, neutral_i_i_16x64_stream, neutral_i_i_stream,
};
use support::PullDecoderTestExt;

#[derive(Clone, Debug)]
struct SharedFrame(Rc<Vec<u8>>);

impl AsRef<[u8]> for SharedFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Clone, Default)]
struct StoreCounts {
    allocations: Rc<Cell<usize>>,
    freezes: Rc<Cell<usize>>,
}

#[derive(Clone)]
struct CountingStore(StoreCounts);

impl FrameStore for CountingStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = SharedFrame;
    type Error = Infallible;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        self.0.allocations.set(self.0.allocations.get() + 1);
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0xee;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        self.0.freezes.set(self.0.freezes.get() + 1);
        SharedFrame(Rc::new(frame))
    }
}

#[derive(Clone)]
struct RejectingStore(Rc<Cell<usize>>);

impl FrameStore for RejectingStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = SharedFrame;
    type Error = ();

    fn try_allocate(
        &mut self,
        _layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        self.0.set(self.0.get() + 1);
        Err(())
    }

    fn freeze(&mut self, _frame: Self::WritableFrame) -> Self::SharedFrame {
        panic!("a rejected first-field allocation cannot be frozen")
    }
}

fn expected_parity(parity: LiteralFieldParity) -> FieldParity {
    match parity {
        LiteralFieldParity::Top => FieldParity::Top,
        LiteralFieldParity::Bottom => FieldParity::Bottom,
    }
}

struct PictureStartProbe(Rc<Cell<u32>>);

impl DecodeProfiler for PictureStartProbe {
    fn picture_started(&mut self) {
        self.0.set(self.0.get() + 1);
    }

    fn begin(&mut self, _stage: DecodeProfileStage) {}

    fn end(&mut self, _stage: DecodeProfileStage) {}
}

#[test]
fn reconstructs_i_i_into_one_neutral_frame_with_one_allocation_and_freeze() {
    for first_parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = neutral_i_i_stream(first_parity);
        let counts = StoreCounts::default();
        let starts = Rc::new(Cell::new(0));
        let mut decoder = Mpeg2Decoder::new_profiled(
            DecodeLimits::default(),
            CountingStore(counts.clone()),
            PictureStartProbe(starts.clone()),
        );
        let mut frames = Vec::new();
        let mut ends = 0;
        decoder
            .push(&fixture.bytes, |event| match event {
                VideoEvent::Frame(frame) => frames.push(frame),
                VideoEvent::StreamEnded { .. } => ends += 1,
                VideoEvent::FormatChanged(_) => {}
            })
            .expect("literal I/I bytes decode");
        assert!(
            frames.is_empty(),
            "the I anchor remains delayed until sequence end"
        );
        assert_eq!(counts.allocations.get(), 1);
        assert_eq!(counts.freezes.get(), 1);
        assert_eq!(starts.get(), 1);
        decoder
            .finish(|event| match event {
                VideoEvent::Frame(frame) => frames.push(frame),
                VideoEvent::StreamEnded { .. } => ends += 1,
                VideoEvent::FormatChanged(_) => {}
            })
            .expect("literal I/I stream finishes");

        assert_eq!(frames.len(), 1);
        assert_eq!(ends, 1);
        assert_eq!(counts.allocations.get(), 1);
        assert_eq!(counts.freezes.get(), 1);

        let frame = &frames[0];
        assert_eq!(
            (frame.layout.visible_width, frame.layout.visible_height),
            (16, 32)
        );
        assert_eq!(frame.frame.as_ref(), &[128; 768]);
        assert_eq!(frame.syntax.kind(), Ok(CodedFrameKind::I));
        assert_eq!(
            frame.presentation.cadence,
            PresentationCadence::InterlacedFields {
                first: expected_parity(first_parity),
                count: 2,
                progressive_frame: false,
            }
        );
        let first = frame.syntax.first_picture();
        let second = frame
            .syntax
            .second_picture()
            .expect("field-picture pair retains both records");
        assert_eq!(first.header.coding_type, PictureCodingType::I);
        assert_eq!(second.header.coding_type, PictureCodingType::I);
        assert_eq!(first.header.temporal_reference, 0);
        assert_eq!(second.header.temporal_reference, 0);
        assert_eq!(first.slice_count, 1);
        assert_eq!(second.slice_count, 1);
        assert_eq!(
            first.source_range.start,
            fixture.positions.first_picture - 4
        );
        assert_eq!(first.source_range.end, fixture.positions.second_picture - 4);
        assert_eq!(
            second.source_range.start,
            fixture.positions.second_picture - 4
        );
        assert_eq!(
            second.source_range.end,
            u64::try_from(fixture.bytes.len() - 4).expect("fixture length fits u64")
        );
        assert_ne!(
            first.coding.picture_structure,
            second.coding.picture_structure
        );
        assert_eq!(
            first.coding.picture_structure,
            match first_parity {
                LiteralFieldParity::Top => PictureStructure::TopField,
                LiteralFieldParity::Bottom => PictureStructure::BottomField,
            }
        );
    }
}

#[test]
fn field_i_i_concealment_vectors_are_syntax_only_at_every_split() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = concealment_i_i_stream(parity, true);
        for split in 0..=fixture.bytes.len() {
            let counts = StoreCounts::default();
            let mut decoder =
                Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
            let mut frames = Vec::new();
            let mut observe = |event: VideoEvent<SharedFrame>| {
                if let VideoEvent::Frame(frame) = event {
                    frames.push(frame);
                }
            };
            decoder
                .push(&fixture.bytes[..split], &mut observe)
                .unwrap_or_else(|error| panic!("first chunk {parity:?}/{split}: {error:?}"));
            decoder
                .push(&fixture.bytes[split..], &mut observe)
                .unwrap_or_else(|error| panic!("second chunk {parity:?}/{split}: {error:?}"));
            decoder
                .finish(&mut observe)
                .unwrap_or_else(|error| panic!("finish {parity:?}/{split}: {error:?}"));

            assert_eq!(counts.allocations.get(), 1, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 1, "{parity:?}, split {split}");
            assert_eq!(frames.len(), 1, "{parity:?}, split {split}");
            assert_eq!(frames[0].frame.as_ref(), &[128; 768]);
            let first = frames[0].syntax.first_picture();
            let second = frames[0]
                .syntax
                .second_picture()
                .expect("concealment pair retains both headers");
            for field in [first, second] {
                assert!(field.coding.flags.concealment_motion_vectors());
                assert_eq!(field.coding.f_code, [[1, 1], [15, 15]]);
            }
        }
    }
}

#[test]
fn checked_in_field_concealment_stream_matches_the_literal_builder() {
    let text = include_str!("../../../testdata/generated/streams/field-i-i-concealment-16x32.hex");
    let digits: String = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let (pairs, remainder) = digits.as_bytes().as_chunks::<2>();
    assert!(
        remainder.is_empty(),
        "fixture contains complete byte tokens"
    );
    let bytes = pairs
        .iter()
        .map(|pair| {
            let text = core::str::from_utf8(pair).expect("fixture hex is ASCII");
            u8::from_str_radix(text, 16).expect("fixture contains lowercase hexadecimal bytes")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        bytes,
        concealment_i_i_stream(LiteralFieldParity::Top, true).bytes
    );
}

#[test]
fn bad_second_field_concealment_marker_discards_the_pair() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = concealment_i_i_stream(parity, false);
        for split in 0..=fixture.bytes.len() {
            let counts = StoreCounts::default();
            let mut decoder =
                Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
            let mut frames = 0;
            let mut observe = |event: VideoEvent<SharedFrame>| {
                frames += usize::from(matches!(event, VideoEvent::Frame(_)));
            };
            let mut error = decoder.push(&fixture.bytes[..split], &mut observe).err();
            if error.is_none() {
                error = decoder.push(&fixture.bytes[split..], &mut observe).err();
            }
            if error.is_none() {
                error = decoder.finish(&mut observe).err();
            }

            assert!(
                matches!(
                    error,
                    Some(StreamingDecodeError::IntraSlice(
                        dvd_p4_mpeg2::IntraSliceDecodeError::Syntax(
                            DecodeError::Malformed(MalformedError {
                                position,
                                context: SyntaxContext::MotionVector,
                                kind: MalformedKind::ExpectedMarkerBit,
                            })
                        )
                    )) if position == StreamPosition::from_relative_bits(
                        fixture.second_slice_payload,
                        fixture.second_marker_bit,
                    )
                ),
                "{parity:?}, split {split}: {error:?}"
            );
            assert_eq!(counts.allocations.get(), 1, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 0, "{parity:?}, split {split}");
            assert_eq!(frames, 0, "{parity:?}, split {split}");
        }
    }
}

#[test]
fn a_complete_first_field_is_neither_frozen_nor_published() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let bytes = neutral_first_i_field(parity);
        let counts = StoreCounts::default();
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
        let mut frames = 0;
        decoder
            .push(&bytes, |event| {
                if matches!(event, VideoEvent::Frame(_)) {
                    frames += 1;
                }
            })
            .expect("first-field bytes are incrementally valid");
        let error = decoder
            .finish(|event| {
                if matches!(event, VideoEvent::Frame(_)) {
                    frames += 1;
                }
            })
            .expect_err("EOF cannot complete a one-field coded frame");

        assert_eq!(frames, 0);
        assert_eq!(counts.allocations.get(), 1);
        assert_eq!(counts.freezes.get(), 0);
        assert!(matches!(
            error,
            StreamingDecodeError::Stream(DecodeError::IncompleteCodedFrame(_))
        ));
    }
}

#[test]
fn first_field_allocation_failure_occurs_once_without_publication() {
    let fixture = neutral_i_i_stream(LiteralFieldParity::Top);
    let attempts = Rc::new(Cell::new(0));
    let mut decoder = Mpeg2Decoder::new(
        DecodeLimits::default(),
        RejectingStore(Rc::clone(&attempts)),
    );
    let mut frames = 0;
    let error = decoder
        .push(&fixture.bytes, |event| {
            frames += usize::from(matches!(event, VideoEvent::Frame(_)));
        })
        .expect_err("the first field allocation is injected to fail");
    assert_eq!(attempts.get(), 1);
    assert_eq!(frames, 0);
    assert!(matches!(
        error,
        StreamingDecodeError::Allocation { position, error: () }
            if position == StreamPosition::byte(fixture.positions.first_coding)
    ));
}

#[test]
fn i_i_reconstruction_and_store_counts_are_invariant_at_every_split() {
    let fixture = neutral_i_i_stream(LiteralFieldParity::Top);
    let mut expected_samples = None;
    for split in 0..=fixture.bytes.len() {
        let counts = StoreCounts::default();
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
        let mut samples = Vec::new();
        let mut observe = |event: VideoEvent<SharedFrame>| {
            if let VideoEvent::Frame(frame) = event {
                samples.push(frame.frame.as_ref().to_vec());
            }
        };
        decoder
            .push(&fixture.bytes[..split], &mut observe)
            .unwrap_or_else(|error| panic!("first chunk at {split}: {error:?}"));
        decoder
            .push(&fixture.bytes[split..], &mut observe)
            .unwrap_or_else(|error| panic!("second chunk at {split}: {error:?}"));
        decoder
            .finish(&mut observe)
            .unwrap_or_else(|error| panic!("finish at {split}: {error:?}"));

        assert_eq!(counts.allocations.get(), 1, "split {split}");
        assert_eq!(counts.freezes.get(), 1, "split {split}");
        assert_eq!(samples.len(), 1, "split {split}");
        if let Some(expected) = expected_samples.as_ref() {
            assert_eq!(&samples, expected, "split {split}");
        } else {
            expected_samples = Some(samples);
        }
    }
}

#[test]
fn clean_eof_completes_the_second_field_and_flushes_one_frame() {
    let mut bytes = neutral_i_i_stream(LiteralFieldParity::Top).bytes;
    bytes.truncate(bytes.len() - 4);
    let counts = StoreCounts::default();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let mut frames = 0;
    let mut ends = 0;
    decoder
        .push(&bytes, |_| {})
        .expect("a complete final field slice is incrementally valid");
    decoder
        .finish(|event| match event {
            VideoEvent::Frame(_) => frames += 1,
            VideoEvent::StreamEnded { .. } => ends += 1,
            VideoEvent::FormatChanged(_) => {}
        })
        .expect("clean EOF completes a full field pair");
    assert_eq!((frames, ends), (1, 1));
    assert_eq!(counts.allocations.get(), 1);
    assert_eq!(counts.freezes.get(), 1);
}

#[test]
fn reconstructs_two_slice_rows_per_field_at_every_split() {
    let fixture = neutral_i_i_16x64_stream(LiteralFieldParity::Bottom);
    for split in 0..=fixture.bytes.len() {
        let counts = StoreCounts::default();
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
        let mut frames = Vec::new();
        let mut observe = |event: VideoEvent<SharedFrame>| {
            if let VideoEvent::Frame(frame) = event {
                frames.push(frame);
            }
        };
        decoder
            .push(&fixture.bytes[..split], &mut observe)
            .unwrap_or_else(|error| panic!("first chunk at {split}: {error:?}"));
        decoder
            .push(&fixture.bytes[split..], &mut observe)
            .unwrap_or_else(|error| panic!("second chunk at {split}: {error:?}"));
        decoder
            .finish(&mut observe)
            .unwrap_or_else(|error| panic!("finish at {split}: {error:?}"));

        assert_eq!(counts.allocations.get(), 1, "split {split}");
        assert_eq!(counts.freezes.get(), 1, "split {split}");
        assert_eq!(frames.len(), 1, "split {split}");
        assert_eq!(frames[0].layout.visible_height, 64);
        assert_eq!(frames[0].syntax.slice_count(), 4);
        assert_eq!(frames[0].frame.as_ref(), &[128; 1_536]);
    }
}

#[test]
fn missing_first_field_tail_is_transactional_at_the_pair_boundary() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = missing_first_field_tail_stream(parity);
        let counts = StoreCounts::default();
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
        let mut frames = 0;
        let error = decoder
            .push(&fixture.bytes, |event| {
                frames += usize::from(matches!(event, VideoEvent::Frame(_)));
            })
            .expect_err("the first field omits its second macroblock row");
        assert_eq!(counts.allocations.get(), 1);
        assert_eq!(counts.freezes.get(), 0);
        assert_eq!(frames, 0);
        assert!(matches!(
            error,
            StreamingDecodeError::Stream(DecodeError::Malformed(MalformedError {
                position,
                context: SyntaxContext::PictureData,
                kind: MalformedKind::MissingMacroblocks {
                    first_address: 1,
                    count: 1,
                },
            })) if position == StreamPosition::byte(fixture.positions.second_picture - 4)
        ));
    }
}
