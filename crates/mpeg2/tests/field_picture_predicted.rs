mod field_picture_fixture_support;
mod support;

use core::convert::Infallible;
use std::{cell::Cell, rc::Rc};

use dvd_p4_mpeg2::{
    CodedFrameKind, DecodeError, DecodeLimits, FrameLayout, FrameStore, MalformedError,
    MalformedKind, Mpeg2Decoder, PictureCodingType, PredictedSliceDecodeError, StreamPosition,
    StreamingDecodeError, SyntaxContext, SyntaxField, VideoEvent,
};

use field_picture_fixture_support::{
    LiteralFieldParity, b_b_backward_stream, concealment_b_b_stream, concealment_p_p_stream,
    dual_prime_followed_by_b_stream, i_p_dual_prime_stream, i_p_self_reference_stream,
    p_p_dual_prime_missing_previous_stream, p_p_dual_prime_stream,
    p_p_missing_previous_reference_stream, p_p_sixteen_by_eight_stream,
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
            let first = frame.syntax.first_picture();
            let second = frame
                .syntax
                .second_picture()
                .expect("I/P must retain both fields");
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
fn predicted_field_intra_concealment_vectors_do_not_form_predictions() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        for (kind, fixture, allocation_count) in [
            (CodedFrameKind::P, concealment_p_p_stream(parity), 2),
            (CodedFrameKind::B, concealment_b_b_stream(parity), 3),
        ] {
            for split in 0..=fixture.bytes.len() {
                let (frames, counts) = decode_success(&fixture.bytes, split);
                assert_eq!(
                    counts.allocations.get(),
                    allocation_count,
                    "{kind:?}, {parity:?}, split {split}"
                );
                assert_eq!(
                    counts.freezes.get(),
                    allocation_count,
                    "{kind:?}, {parity:?}, split {split}"
                );
                assert_eq!(
                    frames.len(),
                    allocation_count,
                    "{kind:?}, {parity:?}, split {split}"
                );
                let concealed = frames
                    .iter()
                    .find(|frame| frame.syntax.kind() == Ok(kind))
                    .expect("target concealment pair is emitted");
                assert_eq!(concealed.frame.as_ref(), &[128; 768]);
                let first = concealed.syntax.first_picture();
                let second = concealed
                    .syntax
                    .second_picture()
                    .expect("field pair retains both headers");
                for field in [first, second] {
                    assert!(field.coding.flags.concealment_motion_vectors());
                }
            }
        }
    }
}

#[test]
fn i_p_second_field_forbids_dual_prime_at_exact_motion_type_bits() {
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
            let error = error.expect("I/P second-field dual-prime is forbidden");

            assert_eq!(counts.allocations.get(), 1, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 0, "{parity:?}, split {split}");
            assert_eq!(frame_count, 0, "{parity:?}, split {split}");
            assert!(
                matches!(
                    error,
                    StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(
                        DecodeError::Malformed(MalformedError {
                            position,
                            context: SyntaxContext::Macroblock,
                            kind: MalformedKind::ForbiddenValue {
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
fn p_p_dual_prime_averages_same_and_opposite_fields_for_every_split() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = p_p_dual_prime_stream(parity);
        for split in 0..=fixture.bytes.len() {
            let (frames, counts) = decode_success(&fixture.bytes, split);
            assert_eq!(counts.allocations.get(), 2, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 2, "{parity:?}, split {split}");
            assert_eq!(frames.len(), 2, "{parity:?}, split {split}");
            let predicted = frames
                .iter()
                .find(|frame| frame.syntax.kind() == Ok(CodedFrameKind::P))
                .expect("dual-prime P/P frame is emitted");
            assert_dual_prime_fields(predicted, parity);
        }
    }
}

#[test]
fn checked_in_dual_prime_stream_matches_the_literal_builder() {
    let text = include_str!("../../../testdata/generated/streams/field-p-p-dual-prime-16x32.hex");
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
    assert_eq!(bytes, p_p_dual_prime_stream(LiteralFieldParity::Top).bytes);
}

#[test]
fn truncated_second_dual_prime_field_never_freezes_the_candidate_pair() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = p_p_dual_prime_stream(parity);
        let slice_payload =
            usize::try_from(fixture.second_slice_payload).expect("fixture offset fits usize");
        let boundary = fixture.bytes[slice_payload..]
            .windows(4)
            .position(|window| window == [0, 0, 1, 0xb7])
            .map(|relative| slice_payload + relative)
            .expect("dual-prime fixture has sequence-end boundary");
        for cut in slice_payload..boundary {
            let counts = StoreCounts::default();
            let mut decoder =
                Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
            let mut frames = Vec::new();
            decoder
                .push(&fixture.bytes[..cut], |event| {
                    if let VideoEvent::Frame(frame) = event {
                        frames.push(frame);
                    }
                })
                .unwrap_or_else(|error| panic!("prefix cut {cut}: {error:?}"));
            let error = decoder
                .finish(|event| {
                    if let VideoEvent::Frame(frame) = event {
                        frames.push(frame);
                    }
                })
                .expect_err("truncated second dual-prime field must fail");

            assert_eq!(counts.allocations.get(), 2, "{parity:?}, cut {cut}");
            assert_eq!(counts.freezes.get(), 1, "{parity:?}, cut {cut}");
            assert!(frames.is_empty(), "{parity:?}, cut {cut}: {error:?}");
        }
    }
}

#[test]
fn dual_prime_without_older_same_parity_reference_fails_before_vectors() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = p_p_dual_prime_missing_previous_stream(parity);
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
                        10,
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

#[test]
fn b_after_dual_prime_anchor_is_rejected_before_allocation() {
    for parity in [LiteralFieldParity::Top, LiteralFieldParity::Bottom] {
        let fixture = dual_prime_followed_by_b_stream(parity);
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
                    Some(StreamingDecodeError::Stream(DecodeError::Malformed(MalformedError {
                        position,
                        context: SyntaxContext::PictureSubset,
                        kind: MalformedKind::ForbiddenValue {
                            field: SyntaxField::PictureCodingType,
                            value: 3,
                        },
                    }))) if position == StreamPosition::from_relative_bits(
                        fixture.b_picture_payload,
                        10,
                    )
                ),
                "{parity:?}, split {split}: {error:?}"
            );
            assert_eq!(counts.allocations.get(), 2, "{parity:?}, split {split}");
            assert_eq!(counts.freezes.get(), 2, "{parity:?}, split {split}");
            assert_eq!(frame_count, 1, "{parity:?}, split {split}");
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

fn assert_dual_prime_fields(
    frame: &dvd_p4_mpeg2::DecodedFrame<SharedFrame>,
    first: LiteralFieldParity,
) {
    let samples = frame.frame.as_ref();
    let first_row = usize::from(first == LiteralFieldParity::Bottom);
    for field_row in 0..16 {
        for (parity_row, expected) in [(first_row, 144), (1 - first_row, 152)] {
            let start = (field_row * 2 + parity_row) * frame.layout.y_stride;
            assert_eq!(&samples[start..start + 16], &[expected; 16]);
        }
    }
    for plane in [frame.layout.cb_offset, frame.layout.cr_offset] {
        for field_row in 0..8 {
            for (parity_row, expected) in [(first_row, 144), (1 - first_row, 152)] {
                let start = plane + (field_row * 2 + parity_row) * frame.layout.chroma_stride;
                assert_eq!(&samples[start..start + 8], &[expected; 8]);
            }
        }
    }
}
