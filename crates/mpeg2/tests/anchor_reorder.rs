mod support;

use std::{convert::Infallible, sync::Arc};

pub use dvd_p4_mpeg2::{
    CodedFrameKind, CodedFrameSyntax, CodedPictureInfo, DecodeLimits, DecodedFrame, FieldParity,
    FrameLayout, FrameStore, GroupHeader, Mpeg2Decoder, PictureCodingType, PresentationCadence,
    StreamEndReason, StreamPosition, TimeCode, VideoEvent, VideoFormat,
};

#[path = "../src/anchor_reorder.rs"]
mod anchor_reorder;

use anchor_reorder::{AnchorReorder, CompleteFrameError, ReferenceError};
use support::PullDecoderTestExt;

const GRAY_16_HEX: &str = include_str!("../../../testdata/generated/streams/intra-16x16-gray.hex");

#[derive(Clone, Debug)]
struct SharedFrame(Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedFrame {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

#[derive(Clone, Copy)]
struct VecStore;

impl FrameStore for VecStore {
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

fn template() -> DecodedFrame<Vec<u8>> {
    let bytes = GRAY_16_HEX
        .split_ascii_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).expect("fixture hex is valid"))
        .collect::<Vec<_>>();
    let mut decoder = Mpeg2Decoder::new(DecodeLimits::default(), VecStore);
    let mut picture = None;
    decoder
        .push(&bytes, |event| {
            if let VideoEvent::Frame(decoded) = event {
                picture = Some(decoded);
            }
        })
        .expect("template stream decodes");
    decoder
        .finish(|event| {
            if let VideoEvent::Frame(decoded) = event {
                picture = Some(decoded);
            }
        })
        .expect("template stream finishes");
    picture.expect("template stream emits a picture")
}

fn picture(
    template: &DecodedFrame<Vec<u8>>,
    temporal_reference: u16,
    coding_type: PictureCodingType,
) -> DecodedFrame<SharedFrame> {
    let mut header = template.syntax.first_picture().header;
    header.temporal_reference = temporal_reference;
    header.coding_type = coding_type;
    DecodedFrame {
        syntax: CodedFrameSyntax::frame(CodedPictureInfo {
            header,
            coding: template.syntax.first_picture().coding,
            slice_count: template.syntax.first_picture().slice_count,
            source_range: template.syntax.first_picture().source_range,
        })
        .expect("test value is a frame picture"),
        layout: template.layout,
        frame: SharedFrame(Arc::new(vec![
            u8::try_from(temporal_reference).expect(
                "test temporal reference fits one byte"
            );
            template.frame.len()
        ])),
        presentation: template.presentation,
    }
}

fn emitted_picture_order(events: &[VideoEvent<SharedFrame>]) -> Vec<u16> {
    events
        .iter()
        .filter_map(|event| match event {
            VideoEvent::Frame(picture) => {
                Some(picture.syntax.first_picture().header.temporal_reference)
            }
            VideoEvent::FormatChanged(_) | VideoEvent::StreamEnded { .. } => None,
        })
        .collect()
}

fn with_interlaced_cadence(
    mut picture: DecodedFrame<SharedFrame>,
    first: FieldParity,
    count: u8,
) -> DecodedFrame<SharedFrame> {
    picture.presentation.cadence = PresentationCadence::InterlacedFields {
        first,
        count,
        progressive_frame: count == 3,
    };
    picture
}

#[test]
fn coded_i_p_b_b_is_emitted_as_i_b_b_p() {
    let template = template();
    let mut reorder = AnchorReorder::new();
    let mut events = Vec::new();

    for (temporal_reference, coding_type) in [
        (0, PictureCodingType::I),
        (3, PictureCodingType::P),
        (1, PictureCodingType::B),
        (2, PictureCodingType::B),
    ] {
        reorder
            .checked_complete_frame(
                picture(&template, temporal_reference, coding_type),
                &mut |event| events.push(event),
            )
            .expect("picture has the required anchors");
    }
    reorder
        .end(
            StreamPosition::byte(100),
            StreamEndReason::SequenceEndCode,
            &mut |event| events.push(event),
        )
        .expect("output cadence remains valid");

    assert_eq!(emitted_picture_order(&events), [0, 1, 2, 3]);
    assert!(matches!(
        events.last(),
        Some(VideoEvent::StreamEnded { .. })
    ));
}

#[test]
fn a_next_anchor_emits_and_rotates_the_previous_future() {
    let template = template();
    let mut reorder = AnchorReorder::new();
    let mut events = Vec::new();

    for (temporal_reference, coding_type) in [
        (0, PictureCodingType::I),
        (3, PictureCodingType::P),
        (1, PictureCodingType::B),
        (2, PictureCodingType::B),
        (6, PictureCodingType::P),
    ] {
        reorder
            .checked_complete_frame(
                picture(&template, temporal_reference, coding_type),
                &mut |event| events.push(event),
            )
            .expect("picture has the required anchors");
    }

    assert_eq!(emitted_picture_order(&events), [0, 1, 2, 3]);
    let references = reorder.b_references().expect("rotated pair is available");
    assert_eq!(references.past.expect("past anchor").as_ref()[0], 3);
    assert_eq!(references.future.as_ref()[0], 6);
}

#[test]
fn sequence_end_flushes_only_the_final_delayed_anchor() {
    let template = template();
    let mut reorder = AnchorReorder::new();
    let mut events = Vec::new();
    reorder
        .checked_complete_frame(picture(&template, 0, PictureCodingType::I), &mut |_| {})
        .expect("I anchor completes");

    reorder
        .end(
            StreamPosition::byte(44),
            StreamEndReason::SequenceEndCode,
            &mut |event| events.push(event),
        )
        .expect("output cadence remains valid");

    assert_eq!(emitted_picture_order(&events), [0]);
    assert!(matches!(events[1], VideoEvent::StreamEnded { .. }));
    assert!(matches!(
        reorder.p_reference(),
        Err(ReferenceError::PreviousAnchorUnavailable)
    ));
}

#[test]
fn emitted_anchor_clone_shares_pixels_with_the_retained_past() {
    let template = template();
    let mut reorder = AnchorReorder::new();
    let i = picture(&template, 0, PictureCodingType::I);
    let allocation = i.frame.0.clone();
    reorder
        .checked_complete_frame(i, &mut |_| {})
        .expect("I anchor completes");
    let mut events = Vec::new();

    reorder
        .checked_complete_frame(picture(&template, 3, PictureCodingType::P), &mut |event| {
            events.push(event);
        })
        .expect("P anchor completes");

    let VideoEvent::Frame(emitted_i) = &events[0] else {
        panic!("P completion emits the prior I")
    };
    let retained_i = reorder
        .b_references()
        .expect("I/P pair is retained")
        .past
        .expect("I is the past anchor");
    assert!(Arc::ptr_eq(&allocation, &emitted_i.frame.0));
    assert!(Arc::ptr_eq(&emitted_i.frame.0, &retained_i.0));
}

#[test]
fn closed_and_broken_gops_withhold_the_pre_gop_past_anchor() {
    let template = template();
    for (closed_gop, broken_link) in [(true, false), (false, true)] {
        let mut reorder = AnchorReorder::new();
        reorder
            .checked_complete_frame(picture(&template, 9, PictureCodingType::P), &mut |_| {})
            .expect("old anchor completes");
        reorder.group(GroupHeader {
            position: StreamPosition::byte(10),
            time_code: TimeCode {
                drop_frame: false,
                hours: 0,
                minutes: 0,
                seconds: 0,
                pictures: 0,
            },
            closed_gop,
            broken_link,
        });
        reorder
            .checked_complete_frame(picture(&template, 2, PictureCodingType::I), &mut |_| {})
            .expect("new I completes");

        let references = reorder.b_references().expect("future I is available");
        assert!(references.past.is_none());
    }
}

#[test]
fn changed_format_flushes_the_old_delayed_anchor_first() {
    let template = template();
    let mut reorder = AnchorReorder::new();
    let format = VideoFormat {
        layout: template.layout,
        aspect_ratio: dvd_p4_mpeg2::AspectRatio::Ratio4By3,
        frame_rate: dvd_p4_mpeg2::ExactFrameRate {
            numerator: 25,
            denominator: 1,
        },
        progressive_sequence: true,
        chroma_format: dvd_p4_mpeg2::ChromaFormat::Chroma420,
        sequence_display: None,
    };
    let mut events = Vec::new();
    reorder
        .sequence(format, false, &mut |event| events.push(event))
        .expect("initial format has no pending cadence");
    reorder
        .checked_complete_frame(picture(&template, 0, PictureCodingType::I), &mut |event| {
            events.push(event);
        })
        .expect("I completes");
    let mut changed = format;
    changed.frame_rate.numerator = 30;
    reorder
        .sequence(changed, false, &mut |event| events.push(event))
        .expect("old-format cadence remains valid");
    assert!(
        matches!(events[1], VideoEvent::Frame(ref value) if value.syntax.first_picture().header.temporal_reference == 0)
    );
    assert!(matches!(events[2], VideoEvent::FormatChanged(value) if value == changed));
    reorder
        .checked_complete_frame(picture(&template, 1, PictureCodingType::P), &mut |event| {
            events.push(event);
        })
        .expect("P completes");

    assert!(matches!(events[0], VideoEvent::FormatChanged(value) if value == format));
    assert_eq!(emitted_picture_order(&events), [0]);
}

#[test]
fn output_fields_must_alternate_across_delayed_anchor_boundaries() {
    let template = template();
    let mut reorder = AnchorReorder::new();
    let mut events = Vec::new();
    reorder
        .checked_complete_frame(
            with_interlaced_cadence(
                picture(&template, 0, PictureCodingType::I),
                FieldParity::Top,
                2,
            ),
            &mut |event| events.push(event),
        )
        .expect("first anchor completes");
    reorder
        .checked_complete_frame(
            with_interlaced_cadence(
                picture(&template, 1, PictureCodingType::P),
                FieldParity::Bottom,
                2,
            ),
            &mut |event| events.push(event),
        )
        .expect("second anchor delays after publishing the first");

    let error = reorder
        .end(
            StreamPosition::byte(100),
            StreamEndReason::SequenceEndCode,
            &mut |event| events.push(event),
        )
        .expect_err("bottom-first picture would repeat bottom across the boundary");

    assert_eq!(error.expected, FieldParity::Top);
    assert_eq!(error.actual, FieldParity::Bottom);
    assert_eq!(emitted_picture_order(&events), [0]);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, VideoEvent::StreamEnded { .. }))
    );
}

#[test]
fn three_field_picture_inverts_the_required_next_first_field() {
    let template = template();
    let mut reorder = AnchorReorder::new();
    let mut events = Vec::new();
    reorder
        .checked_complete_frame(
            with_interlaced_cadence(
                picture(&template, 0, PictureCodingType::I),
                FieldParity::Top,
                3,
            ),
            &mut |event| events.push(event),
        )
        .expect("first anchor completes");
    reorder
        .checked_complete_frame(
            with_interlaced_cadence(
                picture(&template, 1, PictureCodingType::P),
                FieldParity::Bottom,
                2,
            ),
            &mut |event| events.push(event),
        )
        .expect("three output fields make bottom the next valid first field");
    reorder
        .end(
            StreamPosition::byte(100),
            StreamEndReason::SequenceEndCode,
            &mut |event| events.push(event),
        )
        .expect("the delayed picture preserves field alternation");

    assert_eq!(emitted_picture_order(&events), [0, 1]);
}

#[test]
fn b_picture_cadence_is_checked_in_presentation_order() {
    let template = template();
    let mut reorder = AnchorReorder::new();
    let mut events = Vec::new();
    for (temporal_reference, coding_type) in [(0, PictureCodingType::I), (2, PictureCodingType::P)]
    {
        reorder
            .checked_complete_frame(
                with_interlaced_cadence(
                    picture(&template, temporal_reference, coding_type),
                    FieldParity::Top,
                    2,
                ),
                &mut |event| events.push(event),
            )
            .expect("anchor completes");
    }

    let error = reorder
        .checked_complete_frame(
            with_interlaced_cadence(
                picture(&template, 1, PictureCodingType::B),
                FieldParity::Bottom,
                2,
            ),
            &mut |event| events.push(event),
        )
        .expect_err("B picture follows the emitted I in presentation order");

    assert!(matches!(
        error,
        CompleteFrameError::Cadence(value)
            if value.expected == FieldParity::Top && value.actual == FieldParity::Bottom
    ));
    assert_eq!(emitted_picture_order(&events), [0]);
}
