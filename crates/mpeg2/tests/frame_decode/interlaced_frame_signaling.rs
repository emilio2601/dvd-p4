use crate::interlaced_fixture as interlaced_fixture_support;
use crate::support;

use dvd_p4_mpeg2::{
    DecodeError, DecodeLimits, FrameLayout, FrameStore, IncompleteError, MalformedError,
    MalformedKind, Mpeg2Decoder, PredictedSliceDecodeError, StreamPosition, StreamingDecodeError,
    SyntaxContext, SyntaxField, VideoEvent,
};

use crate::field_driver::{Counts, new_counts};
use crate::probes::CountingStore;
use interlaced_fixture_support::{
    FramePictureFixture, RejectedPictureControl, frame_dual_prime_followed_by_b_stream,
    mismatched_output_field_parity_stream, neutral_i_frame_stream,
    neutral_i_p_field_prediction_skip_stream, neutral_i_p_frame_dual_prime_stream,
    neutral_i_p_frame_prediction_stream, patterned_i_frame_stream,
    patterned_i_p_b_b_field_prediction_stream, patterned_i_p_b_field_prediction_skip_stream,
    patterned_i_p_field_prediction_stream, patterned_i_p_intra_concealment_stream,
    rejected_picture_control_stream, truncated_b_backward_second_field_vector_stream,
    truncated_second_field_vector_stream,
};
use support::{PullDecoderTestExt, VecFrameStore as VecStore};

fn decode_stream_error(chunks: &[&[u8]]) -> DecodeError {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    let mut pictures = 0;
    let mut observe = |event: VideoEvent<Vec<u8>>| {
        if matches!(event, VideoEvent::Frame(_)) {
            pictures += 1;
        }
    };
    let error = 'decode: {
        for chunk in chunks {
            if let Err(error) = decoder.push(chunk, &mut observe) {
                break 'decode error;
            }
        }
        break 'decode decoder
            .finish(&mut observe)
            .expect_err("rejected fixture must not finish successfully");
    };
    assert_eq!(pictures, 0, "rejected control cannot publish a picture");
    match error {
        StreamingDecodeError::Stream(error) => error,
        other => panic!("expected a stream-level control error, got {other:?}"),
    }
}

fn expected_patterned_luma(field_dct: bool) -> Vec<u8> {
    let mut luma = Vec::with_capacity(16 * 32);
    for row in 0..32 {
        let macroblock_row: usize = row % 16;
        let (left, right) = if field_dct {
            if macroblock_row.is_multiple_of(2) {
                (100, 110)
            } else {
                (120, 130)
            }
        } else if macroblock_row < 8 {
            (100, 110)
        } else {
            (120, 130)
        };
        luma.extend_from_slice(&[left; 8]);
        luma.extend_from_slice(&[right; 8]);
    }
    luma
}

fn expected_repeated_field_dct_luma(width: usize) -> Vec<u8> {
    let mut luma = Vec::with_capacity(width * 32);
    for row in 0_usize..32 {
        let values = if row.is_multiple_of(2) {
            (100, 110)
        } else {
            (120, 130)
        };
        for _ in 0..width / 16 {
            luma.extend_from_slice(&[values.0; 8]);
            luma.extend_from_slice(&[values.1; 8]);
        }
    }
    luma
}

fn patterned_frame_with_width(luma: Vec<u8>, width: usize) -> Vec<u8> {
    let mut frame = luma;
    frame.extend_from_slice(&vec![128; width * 16]);
    frame
}

fn visible_samples(layout: FrameLayout, frame: &[u8]) -> Vec<u8> {
    let visible_width = usize::from(layout.visible_width);
    let visible_height = usize::from(layout.visible_height);
    let chroma_width = usize::from(layout.visible_chroma_width());
    let chroma_height = usize::from(layout.visible_chroma_height());
    let mut visible =
        Vec::with_capacity(visible_width * visible_height + 2 * chroma_width * chroma_height);
    for row in 0..visible_height {
        let start = row * layout.y_stride;
        visible.extend_from_slice(&frame[start..start + visible_width]);
    }
    for offset in [layout.cb_offset, layout.cr_offset] {
        for row in 0..chroma_height {
            let start = offset + row * layout.chroma_stride;
            visible.extend_from_slice(&frame[start..start + chroma_width]);
        }
    }
    visible
}

fn decode_picture_samples(bytes: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    let mut pictures = Vec::new();
    let mut observe = |event: VideoEvent<Vec<u8>>| {
        if let VideoEvent::Frame(picture) = event {
            pictures.push((
                picture.syntax.first_picture().header.temporal_reference,
                visible_samples(picture.layout, &picture.frame),
            ));
        }
    };
    decoder.push(bytes, &mut observe).expect("fixture decodes");
    decoder.finish(&mut observe).expect("stream finishes");
    pictures
}

#[test]
fn interlaced_sequence_accepts_frame_predicted_i_picture() {
    // Explicit frame/field DCT modes have patterned pixel oracles below.
    // This row owns acceptance when frame_pred_frame_dct omits dct_type.
    let bytes = neutral_i_frame_stream(FramePictureFixture::INTERLACED_FRAME_DCT);
    assert_eq!(decode_picture_samples(&bytes), vec![(0, vec![128; 768])]);
}

#[test]
fn interlaced_picture_controls_fail_at_the_exact_signalled_bits() {
    for control in [
        RejectedPictureControl::TopFieldPicture,
        RejectedPictureControl::Chroma420Mismatch,
        RejectedPictureControl::RepeatFirstField,
    ] {
        let (bytes, (byte_offset, bit_offset)) = rejected_picture_control_stream(control);
        let mut position = StreamPosition {
            byte_offset,
            bit_offset,
        };
        let expected = match control {
            RejectedPictureControl::TopFieldPicture => {
                position = StreamPosition::from_relative_bits(position.byte_offset, 8);
                DecodeError::Malformed(MalformedError {
                    position,
                    context: SyntaxContext::PictureSubset,
                    kind: MalformedKind::ExpectedValue {
                        field: SyntaxField::TopFieldFirst,
                        expected: 0,
                        actual: 1,
                    },
                })
            }
            RejectedPictureControl::Chroma420Mismatch => DecodeError::Malformed(MalformedError {
                position,
                context: SyntaxContext::PictureSubset,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::Chroma420Type,
                    expected: 0,
                    actual: 1,
                },
            }),
            RejectedPictureControl::RepeatFirstField => DecodeError::Malformed(MalformedError {
                position,
                context: SyntaxContext::PictureSubset,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::RepeatFirstField,
                    expected: 0,
                    actual: 1,
                },
            }),
        };
        assert_eq!(decode_stream_error(&[&bytes]), expected);
    }
}

#[test]
fn output_field_parity_break_passes_through_in_presentation_order() {
    let (bytes, _) = mismatched_output_field_parity_stream();

    let assert_both_published = |chunks: &[&[u8]]| {
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
        let mut pictures = 0;
        let mut observe = |event: VideoEvent<Vec<u8>>| {
            if matches!(event, VideoEvent::Frame(_)) {
                pictures += 1;
            }
        };
        for chunk in chunks {
            decoder
                .push(chunk, &mut observe)
                .expect("a cadence break is not a stream error");
        }
        decoder
            .finish(&mut observe)
            .expect("the delayed picture flushes at the end of the stream");
        assert_eq!(pictures, 2, "both pictures are published across the break");
    };

    assert_both_published(&[&bytes]);
}

#[test]
fn reset_resumes_decoding_from_the_next_sequence_header() {
    let bytes = patterned_i_frame_stream(FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT);
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    let mut pictures = 0;
    let mut observe = |event: VideoEvent<Vec<u8>>| {
        if matches!(event, VideoEvent::Frame(_)) {
            pictures += 1;
        }
    };
    decoder
        .push(&bytes[..bytes.len() / 2], &mut observe)
        .expect("a picture cut short is not yet an error");
    decoder.reset();
    decoder
        .push(&bytes, &mut observe)
        .expect("decoding restarts at the sequence header");
    decoder.finish(&mut observe).expect("clean end of stream");
    assert_eq!(
        pictures, 1,
        "only the complete picture after the reset is published"
    );
}

#[test]
fn explicit_frame_dct_places_luma_blocks_in_quadrants() {
    let bytes = patterned_i_frame_stream(FramePictureFixture::INTERLACED_EXPLICIT_FRAME_DCT);
    let mut expected = expected_patterned_luma(false);
    expected.extend_from_slice(&[128; 256]);
    assert_eq!(decode_picture_samples(&bytes), vec![(0, expected)]);
}

#[test]
fn field_dct_places_luma_blocks_on_alternating_lines() {
    let bytes = patterned_i_frame_stream(FramePictureFixture::INTERLACED_FIELD_DCT);
    let mut expected = expected_patterned_luma(true);
    expected.extend_from_slice(&[128; 256]);
    assert_eq!(decode_picture_samples(&bytes), vec![(0, expected)]);
}

#[test]
fn interlaced_p_picture_explicitly_selects_frame_prediction() {
    let bytes = neutral_i_p_frame_prediction_stream();
    let expected = vec![(0, vec![128; 768]), (1, vec![128; 768])];
    assert_eq!(decode_picture_samples(&bytes), expected);
}

#[test]
fn interlaced_p_skip_uses_frame_based_zero_prediction() {
    let bytes = neutral_i_p_field_prediction_skip_stream();
    let expected = vec![(0, vec![128; 2_304]), (1, vec![128; 2_304])];
    assert_eq!(decode_picture_samples(&bytes), expected);
}

fn expected_field_selected_luma(field_select: [bool; 2]) -> Vec<u8> {
    let mut luma = Vec::with_capacity(16 * 32);
    for row in 0_usize..32 {
        let selected_bottom = field_select[row % 2];
        let (left, right) = if selected_bottom {
            (120, 130)
        } else {
            (100, 110)
        };
        luma.extend_from_slice(&[left; 8]);
        luma.extend_from_slice(&[right; 8]);
    }
    luma
}

#[test]
fn p_frame_field_selection_materially_selects_top_and_bottom_source_lines() {
    let mut expected_i = expected_patterned_luma(true);
    expected_i.extend_from_slice(&[128; 256]);
    for field_select in [[false, false], [false, true], [true, false], [true, true]] {
        let bytes = patterned_i_p_field_prediction_stream(field_select);
        let mut expected_p = expected_field_selected_luma(field_select);
        expected_p.extend_from_slice(&[128; 256]);
        let expected = vec![(0, expected_i.clone()), (1, expected_p)];
        assert_eq!(decode_picture_samples(&bytes), expected);
    }
}

#[test]
fn frame_dual_prime_decodes_for_both_field_orders() {
    let expected = vec![(0, vec![128; 768]), (1, vec![128; 768])];
    for top_field_first in [false, true] {
        let bytes = neutral_i_p_frame_dual_prime_stream(top_field_first);
        assert_eq!(decode_picture_samples(&bytes), expected);
    }
}

#[test]
fn b_after_frame_dual_prime_is_rejected_before_publication() {
    let (bytes, (byte_offset, bit_offset)) = frame_dual_prime_followed_by_b_stream();
    let expected = DecodeError::Malformed(MalformedError {
        position: StreamPosition {
            byte_offset,
            bit_offset,
        },
        context: SyntaxContext::PictureSubset,
        kind: MalformedKind::ForbiddenValue {
            field: SyntaxField::PictureCodingType,
            value: 3,
        },
    });

    {
        let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
        let mut pictures = 0;
        let mut observe = |event: VideoEvent<Vec<u8>>| {
            pictures += usize::from(matches!(event, VideoEvent::Frame(_)));
        };
        let error = decoder
            .push(&bytes, &mut observe)
            .expect_err("B after a dual-prime anchor is forbidden");
        match error {
            StreamingDecodeError::Stream(error) => {
                assert_eq!(error, expected);
            }
            other => panic!("expected stream error, got {other:?}"),
        }
        assert_eq!(pictures, 1, "only the preceding I anchor is published");
    }
}

fn patterned_frame_from_luma(luma: Vec<u8>) -> Vec<u8> {
    let mut frame = luma;
    frame.extend_from_slice(&[128; 256]);
    frame
}

#[test]
fn b_frame_field_prediction_selects_and_averages_source_fields() {
    let bytes = patterned_i_p_b_b_field_prediction_stream();
    let i = patterned_frame_from_luma(expected_patterned_luma(true));

    let mut b1_luma = Vec::with_capacity(16 * 32);
    let mut p_luma = Vec::with_capacity(16 * 32);
    for row in 0_usize..32 {
        let b1_values = if row.is_multiple_of(2) {
            (110, 120)
        } else {
            (120, 130)
        };
        b1_luma.extend_from_slice(&[b1_values.0; 8]);
        b1_luma.extend_from_slice(&[b1_values.1; 8]);
        p_luma.extend_from_slice(&[120; 8]);
        p_luma.extend_from_slice(&[130; 8]);
    }
    let b1 = patterned_frame_from_luma(b1_luma);
    let p = patterned_frame_from_luma(p_luma);
    let expected = vec![(0, i), (1, b1), (2, p.clone()), (3, p)];

    assert_eq!(decode_picture_samples(&bytes), expected);
}

#[test]
fn interlaced_b_skip_inherits_primary_pmv_as_a_frame_vector() {
    let bytes = patterned_i_p_b_field_prediction_skip_stream();
    let anchor = patterned_frame_with_width(expected_repeated_field_dct_luma(48), 48);
    let mut b_luma = Vec::with_capacity(48 * 32);
    for row in 0_usize..32 {
        let (low, high) = if row.is_multiple_of(2) {
            (100, 110)
        } else {
            (120, 130)
        };
        for x in 0_usize..48 {
            let source_x = if (x < 16 && row.is_multiple_of(2)) || (16..32).contains(&x) {
                x + 1
            } else {
                x
            };
            b_luma.push(if source_x % 16 < 8 { low } else { high });
        }
    }
    let b = patterned_frame_with_width(b_luma, 48);
    let expected = vec![(0, anchor.clone()), (1, b), (3, anchor)];
    assert_eq!(decode_picture_samples(&bytes), expected);
}

#[test]
fn interlaced_intra_concealment_carries_pmv_after_explicit_dct_type() {
    let bytes = patterned_i_p_intra_concealment_stream();
    let anchor = patterned_frame_with_width(expected_repeated_field_dct_luma(32), 32);
    let mut predicted_luma = Vec::with_capacity(32 * 32);
    for row in 0_usize..32 {
        let (low, high) = if row.is_multiple_of(2) {
            (100, 110)
        } else {
            (120, 130)
        };
        predicted_luma.extend_from_slice(&[128; 16]);
        for x in 16_usize..32 {
            let source_x = x - 1;
            predicted_luma.push(if source_x % 16 < 8 { low } else { high });
        }
    }
    let predicted = patterned_frame_with_width(predicted_luma, 32);
    let expected = vec![(0, anchor), (1, predicted)];
    assert_eq!(decode_picture_samples(&bytes), expected);
}

#[test]
fn truncated_second_field_vector_is_positional_and_never_published() {
    let (bytes, missing_vector_position) = truncated_second_field_vector_stream();
    let counts = new_counts();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let mut pictures = 0;
    let error = decoder
        .push(&bytes, |event| {
            if matches!(event, VideoEvent::Frame(_)) {
                pictures += 1;
            }
        })
        .expect_err("second field vector is truncated");

    assert_eq!(pictures, 0);
    assert_eq!(counts.lock().unwrap().allocations, 2);
    assert_eq!(counts.lock().unwrap().freezes, 1);
    assert!(
        matches!(
            error,
            StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(
                DecodeError::Incomplete(IncompleteError {
                    position,
                    context: SyntaxContext::MotionVector,
                    needed_bits: 1,
                    remaining_bits: 0,
                })
            )) if position == StreamPosition::byte(missing_vector_position)
        ),
        "{error:?}, expected missing position {missing_vector_position}"
    );
}

#[test]
fn truncated_b_backward_field_vector_does_not_publish_or_rotate() {
    let (bytes, missing_vector_position) = truncated_b_backward_second_field_vector_stream();
    let counts = new_counts();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), CountingStore(counts.clone()));
    let mut pictures = Vec::new();
    let error = decoder
        .push(&bytes, |event| {
            if let VideoEvent::Frame(picture) = event {
                pictures.push(picture.syntax.first_picture().header.temporal_reference);
            }
        })
        .expect_err("backward second field vector is truncated");

    assert_eq!(pictures, [0]);
    assert_eq!(counts.lock().unwrap().allocations, 3);
    assert_eq!(counts.lock().unwrap().freezes, 2);
    assert!(
        matches!(
            error,
            StreamingDecodeError::PredictedSlice(PredictedSliceDecodeError::Syntax(
                DecodeError::Incomplete(IncompleteError {
                    position,
                    context: SyntaxContext::MotionVector,
                    needed_bits: 1,
                    remaining_bits: 0,
                })
            )) if position == StreamPosition::byte(missing_vector_position)
        ),
        "{error:?}, expected missing position {missing_vector_position}"
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AllocationError;

#[derive(Clone)]
struct FailingStore {
    counts: Counts,
    fail_at: usize,
}

impl FrameStore for FailingStore {
    type WritableFrame = Vec<u8>;
    type SharedFrame = Vec<u8>;
    type Error = AllocationError;

    fn try_allocate(
        &mut self,
        layout: FrameLayout,
    ) -> Result<dvd_p4_mpeg2::FrameAllocation<Self::WritableFrame>, Self::Error> {
        let attempt = self.counts.lock().unwrap().allocations + 1;
        self.counts.lock().unwrap().allocations = attempt;
        if attempt == self.fail_at {
            return Err(AllocationError);
        }
        Ok(dvd_p4_mpeg2::FrameAllocation::Ready(vec![
            0;
            layout
                .allocation_len(
                )
        ]))
    }

    fn freeze(&mut self, frame: Self::WritableFrame) -> Self::SharedFrame {
        self.counts.lock().unwrap().freezes += 1;
        frame
    }
}

#[test]
fn p_field_prediction_allocation_failure_keeps_the_anchor_private() {
    let bytes = patterned_i_p_field_prediction_stream([false, true]);
    let counts = new_counts();
    let mut decoder = Mpeg2Decoder::new(
        DecodeLimits::default(),
        FailingStore {
            counts: counts.clone(),
            fail_at: 2,
        },
    );
    let mut pictures = 0;
    let error = decoder
        .push(&bytes, |event| {
            if matches!(event, VideoEvent::Frame(_)) {
                pictures += 1;
            }
        })
        .expect_err("P candidate allocation is rejected");

    assert_eq!(pictures, 0);
    assert_eq!(counts.lock().unwrap().allocations, 2);
    assert_eq!(counts.lock().unwrap().freezes, 1);
    assert!(matches!(
        error,
        StreamingDecodeError::Allocation {
            error: AllocationError,
            ..
        }
    ));
}
