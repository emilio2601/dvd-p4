mod field_picture_fixture_support;

use core::convert::Infallible;
use std::{cell::Cell, rc::Rc};

use dvd_p4_mpeg2::{
    CodedFrameKind, CodedFrameSyntax, DecodeError, DecodeLimits, FrameLayout, FrameStore,
    Mpeg2Decoder, PictureCodingType, PredictedSliceDecodeError, StreamPosition,
    StreamingDecodeError, SyntaxContext, SyntaxField, UnsupportedError, UnsupportedKind,
    VideoEvent,
};

use field_picture_fixture_support::{
    LiteralFieldParity, b_b_backward_stream, i_p_dual_prime_stream, i_p_self_reference_stream,
    p_p_missing_previous_reference_stream, p_p_sixteen_by_eight_stream,
};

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

    fn allocate(&mut self, layout: FrameLayout) -> Result<Self::WritableFrame, Self::Error> {
        self.0.allocations.set(self.0.allocations.get() + 1);
        Ok(vec![0xee; layout.allocation_len()])
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        self.0.freezes.set(self.0.freezes.get() + 1);
        SharedFrame(Rc::new(frame))
    }
}

fn decode_success(
    bytes: &[u8],
    split: usize,
) -> (Vec<dvd_p4_mpeg2::DecodedFrame<SharedFrame>>, StoreCounts) {
    let counts = StoreCounts::default();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let mut frames = Vec::new();
    decoder
        .push(&bytes[..split], |event| {
            if let VideoEvent::Frame(frame) = event {
                frames.push(frame);
            }
        })
        .unwrap_or_else(|error| panic!("first chunk at {split}: {error:?}"));
    decoder
        .push(&bytes[split..], |event| {
            if let VideoEvent::Frame(frame) = event {
                frames.push(frame);
            }
        })
        .unwrap_or_else(|error| panic!("second chunk at {split}: {error:?}"));
    decoder
        .finish(|event| {
            if let VideoEvent::Frame(frame) = event {
                frames.push(frame);
            }
        })
        .unwrap_or_else(|error| panic!("finish at {split}: {error:?}"));
    (frames, counts)
}

#[test]
fn sequence_start_i_p_self_reference_decodes_for_both_parities_and_every_split() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = i_p_self_reference_stream(parity);
        for split in 0..=fixture.bytes.len() {
            let (frames, counts) = decode_success(&fixture.bytes, split);
            assert_eq!(counts.allocations.get(), 1, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 1, "{parity:?}, split {split}");
            assert_eq!(frames.len(), 1, "{parity:?}, split {split}");
            let frame = &frames[0];
            assert_eq!(frame.syntax.kind(), Ok(CodedFrameKind::I));
            assert_eq!(frame.frame.as_ref(), &[128; 768]);
            let CodedFrameSyntax::Fields { first, second } = frame.syntax else {
                panic!("I/P must remain a two-field syntax record")
            };
            assert_eq!(first.header.coding_type, PictureCodingType::I);
            assert_eq!(second.header.coding_type, PictureCodingType::P);
            assert_ne!(
                first.coding.picture_structure,
                second.coding.picture_structure
            );
        }
    }
}

#[test]
fn p_p_16x8_selectors_choose_current_upper_and_older_lower_fields() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = p_p_sixteen_by_eight_stream(parity);
        for split in 0..=fixture.bytes.len() {
            let (frames, counts) = decode_success(&fixture.bytes, split);
            assert_eq!(counts.allocations.get(), 2, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 2, "{parity:?}, split {split}");
            assert_eq!(frames.len(), 2, "{parity:?}, split {split}");
            let predicted = frames
                .iter()
                .find(|frame| frame.syntax.kind() == Ok(CodedFrameKind::P))
                .expect("target P/P frame is emitted");
            assert_selected_luma_halves(predicted, parity);
        }
    }
}

#[test]
fn b_b_backward_fields_use_complete_future_anchor() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = b_b_backward_stream(parity);
        for split in 0..=fixture.bytes.len() {
            let (frames, counts) = decode_success(&fixture.bytes, split);
            assert_eq!(counts.allocations.get(), 3, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 3, "{parity:?}, split {split}");
            assert_eq!(frames.len(), 3, "{parity:?}, split {split}");
            let bidirectional = frames
                .iter()
                .find(|frame| frame.syntax.kind() == Ok(CodedFrameKind::B))
                .expect("B/B frame is emitted between its anchors");
            assert_matching_parity_luma(bidirectional, parity);
        }
    }
}

#[test]
fn dual_prime_is_rejected_at_exact_motion_type_bits_without_freeze() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = i_p_dual_prime_stream(parity);
        for split in 0..=fixture.bytes.len() {
            let counts = StoreCounts::default();
            let mut decoder =
                Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
            let mut frame_count = 0;
            let mut observe = |event: VideoEvent<SharedFrame>| {
                if matches!(event, VideoEvent::Frame(_)) {
                    frame_count += 1;
                }
            };
            let mut error = decoder.push(&fixture.bytes[..split], &mut observe).err();
            if error.is_none() {
                error = decoder.push(&fixture.bytes[split..], &mut observe).err();
            }
            if error.is_none() {
                error = decoder.finish(&mut observe).err();
            }
            let error = error.expect("dual-prime M4 syntax remains unsupported");

            assert_eq!(counts.allocations.get(), 1, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 0, "{parity:?}, split {split}");
            assert_eq!(frame_count, 0, "{parity:?}, split {split}");
            assert!(
                matches!(
                    error,
                    StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(
                        DecodeError::Unsupported(UnsupportedError {
                            position,
                            context: SyntaxContext::Macroblock,
                            kind: UnsupportedKind::PictureValue {
                                field: SyntaxField::MotionType,
                                value: 3,
                            },
                        })
                    )) if position == StreamPosition::from_relative_bits(
                        fixture.second_slice_payload,
                        10,
                    )
                ),
                "{parity:?}, split {split}: {error:?}"
            );
        }
    }
}

#[test]
fn unavailable_older_p_field_fails_at_the_selecting_bit_without_freeze() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = p_p_missing_previous_reference_stream(parity);
        for split in 0..=fixture.bytes.len() {
            let counts = StoreCounts::default();
            let mut decoder =
                Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
            let mut frame_count = 0;
            let mut observe = |event: VideoEvent<SharedFrame>| {
                frame_count += usize::from(matches!(event, VideoEvent::Frame(_)));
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
                    Some(StreamingDecodeError::PredictedSlice(
                        PredictedSliceDecodeError::ForwardReferenceUnavailable { position }
                    )) if position == StreamPosition::from_relative_bits(
                        fixture.second_slice_payload,
                        12,
                    )
                ),
                "{parity:?}, split {split}: {error:?}"
            );
            assert_eq!(counts.allocations.get(), 1, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 0, "{parity:?}, split {split}");
            assert_eq!(frame_count, 0, "{parity:?}, split {split}");
        }
    }
}

fn assert_selected_luma_halves(
    frame: &dvd_p4_mpeg2::DecodedFrame<SharedFrame>,
    first: LiteralFieldParity,
) {
    let samples = frame.frame.as_ref();
    let first_row = usize::from(first == LiteralFieldParity::Bottom);
    let second_row = 1 - first_row;
    for field_row in 0..16 {
        let first_start = (field_row * 2 + first_row) * frame.layout.y_stride;
        assert_eq!(&samples[first_start..first_start + 16], &[128; 16]);

        let expected = if field_row < 8 { 128 } else { 160 };
        let second_start = (field_row * 2 + second_row) * frame.layout.y_stride;
        assert_eq!(
            &samples[second_start..second_start + 16],
            &[expected; 16],
            "second-field row {field_row}"
        );
    }
    for plane in [frame.layout.cb_offset, frame.layout.cr_offset] {
        for field_row in 0..8 {
            let first_start = plane + (field_row * 2 + first_row) * frame.layout.chroma_stride;
            assert_eq!(&samples[first_start..first_start + 8], &[128; 8]);
            let expected = if field_row < 4 { 128 } else { 160 };
            let second_start = plane + (field_row * 2 + second_row) * frame.layout.chroma_stride;
            assert_eq!(
                &samples[second_start..second_start + 8],
                &[expected; 8],
                "second-field chroma row {field_row}"
            );
        }
    }
}

fn assert_matching_parity_luma(
    frame: &dvd_p4_mpeg2::DecodedFrame<SharedFrame>,
    first: LiteralFieldParity,
) {
    let samples = frame.frame.as_ref();
    let first_row = usize::from(first == LiteralFieldParity::Bottom);
    for field_row in 0..16 {
        for (parity_row, expected) in [(first_row, 128), (1 - first_row, 160)] {
            let start = (field_row * 2 + parity_row) * frame.layout.y_stride;
            assert_eq!(&samples[start..start + 16], &[expected; 16]);
        }
    }
    for plane in [frame.layout.cb_offset, frame.layout.cr_offset] {
        for field_row in 0..8 {
            for (parity_row, expected) in [(first_row, 128), (1 - first_row, 160)] {
                let start = plane + (field_row * 2 + parity_row) * frame.layout.chroma_stride;
                assert_eq!(&samples[start..start + 8], &[expected; 8]);
            }
        }
    }
}
