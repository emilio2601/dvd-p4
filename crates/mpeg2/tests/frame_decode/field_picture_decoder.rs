use crate::field_driver::{decode_fields, new_counts};
use crate::field_fixture as field_picture_fixture_support;
use crate::probes::{CountingStore, SharedFrame};
use crate::support;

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
use support::{PullDecoderTestExt, fixture_bytes};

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
        let counts = new_counts();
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
        assert_eq!(counts.lock().unwrap().allocations, 1);
        assert_eq!(counts.lock().unwrap().freezes, 1);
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
        assert_eq!(counts.lock().unwrap().allocations, 1);
        assert_eq!(counts.lock().unwrap().freezes, 1);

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
fn field_i_i_concealment_vectors_are_syntax_only() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = concealment_i_i_stream(parity, true);
        let (frames, counts, error) = decode_fields(&fixture.bytes);
        assert!(error.is_none(), "{error:?}");
        assert_eq!(counts.lock().unwrap().allocations, 1, "{parity:?}");
        assert_eq!(counts.lock().unwrap().freezes, 1, "{parity:?}");
        assert_eq!(frames.len(), 1, "{parity:?}");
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

#[test]
fn checked_in_field_concealment_stream_matches_the_literal_builder() {
    let text =
        include_str!("../../../../testdata/generated/streams/field-i-i-concealment-16x32.hex");
    let bytes = fixture_bytes(text);
    assert_eq!(
        bytes,
        concealment_i_i_stream(LiteralFieldParity::Top, true).bytes
    );
}

#[test]
fn bad_second_field_concealment_marker_discards_the_pair() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = concealment_i_i_stream(parity, false);
        let (decoded, counts, error) = decode_fields(&fixture.bytes);
        let frames = decoded.len();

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
            "{parity:?}: {error:?}"
        );
        assert_eq!(counts.lock().unwrap().allocations, 1, "{parity:?}");
        assert_eq!(counts.lock().unwrap().freezes, 0, "{parity:?}");
        assert_eq!(frames, 0, "{parity:?}");
    }
}

#[test]
fn a_complete_first_field_is_neither_frozen_nor_published() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let bytes = neutral_first_i_field(parity);
        let counts = new_counts();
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
        assert_eq!(counts.lock().unwrap().allocations, 1);
        assert_eq!(counts.lock().unwrap().freezes, 0);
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
fn clean_eof_completes_the_second_field_and_flushes_one_frame() {
    let mut bytes = neutral_i_i_stream(LiteralFieldParity::Top).bytes;
    bytes.truncate(bytes.len() - 4);
    let counts = new_counts();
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
    assert_eq!(counts.lock().unwrap().allocations, 1);
    assert_eq!(counts.lock().unwrap().freezes, 1);
}

#[test]
fn reconstructs_two_slice_rows_per_field() {
    let fixture = neutral_i_i_16x64_stream(LiteralFieldParity::Bottom);
    let (frames, counts, error) = decode_fields(&fixture.bytes);
    assert!(error.is_none(), "{error:?}");
    assert_eq!(counts.lock().unwrap().allocations, 1, "whole stream");
    assert_eq!(counts.lock().unwrap().freezes, 1, "whole stream");
    assert_eq!(frames.len(), 1, "whole stream");
    assert_eq!(frames[0].layout.visible_height, 64);
    assert_eq!(frames[0].syntax.slice_count(), 4);
    assert_eq!(frames[0].frame.as_ref(), &[128; 1_536]);
}

#[test]
fn missing_first_field_tail_is_transactional_at_the_pair_boundary() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = missing_first_field_tail_stream(parity);
        let counts = new_counts();
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
        let mut frames = 0;
        let error = decoder
            .push(&fixture.bytes, |event| {
                frames += usize::from(matches!(event, VideoEvent::Frame(_)));
            })
            .expect_err("the first field omits its second macroblock row");
        assert_eq!(counts.lock().unwrap().allocations, 1);
        assert_eq!(counts.lock().unwrap().freezes, 0);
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
