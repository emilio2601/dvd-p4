//! Fixed-state reference ownership and presentation reordering for complete
//! frames assembled from frame pictures or field-picture pairs, from ITU-T
//! H.262 (02/2000), second edition, clauses 6.1.1.11 and 6.3.8 through
//! 6.3.10. The 7.12 output-field alternation is not enforced: authored streams
//! break it at edits, and each frame carries its own first parity.

use crate::{
    CodedFrameKind, DecodedFrame, GroupHeader, StreamEndReason, StreamPosition, VideoEvent,
    VideoFormat,
};

/// Reference policy for the leading B pictures associated with a GOP header.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GopReferencePolicy {
    Open,
    Closed,
    BrokenLink,
}

/// Why references cannot be supplied for a picture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReferenceError {
    LowDelayBPicture,
    PreviousAnchorUnavailable,
    FutureAnchorUnavailable,
}

/// Borrowed anchors for one B-picture reconstruction.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BReferences<'a, Frame> {
    pub(crate) past: Option<&'a Frame>,
    pub(crate) future: &'a Frame,
}

#[derive(Debug)]
struct Anchor<Frame> {
    frame: DecodedFrame<Frame>,
    pending_output: bool,
    reference_usable: bool,
    #[allow(
        dead_code,
        reason = "standalone state-machine integration tests include this module without decoder gating"
    )]
    used_dual_prime: bool,
}

/// Two-anchor reference state and H.262 presentation-order publication.
///
/// `past` and `future` are the two possible prediction anchors for B pictures.
/// The future anchor is also the most recently decoded I/P picture. In a
/// non-low-delay sequence it remains pending until the next I/P completes or
/// the sequence ends. B pictures are emitted immediately and never retained.
#[derive(Debug)]
pub(crate) struct AnchorReorder<Frame> {
    past: Option<Anchor<Frame>>,
    future: Option<Anchor<Frame>>,
    low_delay: bool,
    active_format: Option<VideoFormat>,
    pending_gop: Option<GopReferencePolicy>,
    leading_b_policy: Option<GopReferencePolicy>,
}

impl<Frame> AnchorReorder<Frame>
where
    Frame: Clone,
{
    pub(crate) const fn new() -> Self {
        Self {
            past: None,
            future: None,
            low_delay: false,
            active_format: None,
            pending_gop: None,
            leading_b_policy: None,
        }
    }

    /// Applies a validated sequence transition after publishing any delayed
    /// old-format anchor ahead of the new format event.
    pub(crate) fn sequence(
        &mut self,
        format: VideoFormat,
        low_delay: bool,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) {
        if self.active_format != Some(format)
            && let Some(future) = self.future.as_ref()
            && future.pending_output
        {
            emit(VideoEvent::Frame(future.frame.clone()));
        }

        self.low_delay = low_delay;
        self.past = None;
        self.leading_b_policy = None;
        self.pending_gop = None;

        if let Some(future) = self.future.as_mut()
            && self
                .active_format
                .is_some_and(|active| active.layout != format.layout)
        {
            future.reference_usable = false;
        }

        if self.active_format == Some(format) {
            return;
        }

        if let Some(future) = self.future.as_mut()
            && future.pending_output
        {
            future.pending_output = false;
        }
        self.active_format = Some(format);
        emit(VideoEvent::FormatChanged(format));
    }

    /// Records how the next leading B pictures may use the pre-GOP anchor.
    pub(crate) fn group(&mut self, group: GroupHeader) {
        self.pending_gop = Some(if group.broken_link {
            GopReferencePolicy::BrokenLink
        } else if group.closed_gop {
            GopReferencePolicy::Closed
        } else {
            GopReferencePolicy::Open
        });
    }

    /// Returns the latest usable I/P anchor for P-picture prediction.
    pub(crate) fn p_reference(&self) -> Result<&Frame, ReferenceError> {
        self.future
            .as_ref()
            .filter(|anchor| anchor.reference_usable)
            .map(|anchor| &anchor.frame.frame)
            .ok_or(ReferenceError::PreviousAnchorUnavailable)
    }

    /// Returns the latest usable anchor when field syntax may defer absence to
    /// the first selector that actually requires the older reference field.
    #[allow(dead_code)]
    pub(crate) fn optional_p_reference(&self) -> Option<&Frame> {
        self.future
            .as_ref()
            .filter(|anchor| anchor.reference_usable)
            .map(|anchor| &anchor.frame.frame)
    }

    /// Returns the retained B-picture anchors. `past` is absent for a closed or
    /// broken leading-GOP interval; reconstruction may still use `future` for
    /// backward-only prediction or decode an intra macroblock.
    pub(crate) fn b_references(&self) -> Result<BReferences<'_, Frame>, ReferenceError> {
        if self.low_delay {
            return Err(ReferenceError::LowDelayBPicture);
        }
        let future = self
            .future
            .as_ref()
            .filter(|anchor| anchor.reference_usable)
            .ok_or(ReferenceError::FutureAnchorUnavailable)?;
        let past = self
            .past
            .as_ref()
            .filter(|anchor| anchor.reference_usable)
            .map(|anchor| &anchor.frame.frame);
        Ok(BReferences {
            past,
            future: &future.frame.frame,
        })
    }

    /// An open GOP can start at its I picture. Its leading B pictures need
    /// the pre-GOP anchor, which a fresh seek does not have.
    #[allow(
        dead_code,
        reason = "standalone state-machine tests include this module without decoder gating"
    )]
    pub(crate) fn skip_unavailable_leading_b(&self) -> bool {
        self.leading_b_policy == Some(GopReferencePolicy::Open) && self.past.is_none()
    }

    /// Whether a B frame would violate the most recently decoded anchor's
    /// dual-prime no-intervening-B constraint.
    #[allow(
        dead_code,
        reason = "standalone state-machine integration tests include this module without decoder gating"
    )]
    pub(crate) fn dual_prime_blocks_b(&self) -> bool {
        self.future
            .as_ref()
            .is_some_and(|anchor| anchor.used_dual_prime)
    }

    /// Checks every rejectable reference condition before storage is frozen
    /// and ownership state is changed.
    pub(crate) fn preflight_complete_frame<CandidateFrame>(
        &self,
        frame: &DecodedFrame<CandidateFrame>,
    ) -> Result<(), ReferenceError> {
        if frame
            .syntax
            .kind()
            .expect("decoder assembles validated syntax")
            == CodedFrameKind::B
        {
            self.b_references()?;
        }
        Ok(())
    }

    /// Commits one preflighted frame without any further fallible work.
    pub(crate) fn complete_frame(
        &mut self,
        frame: DecodedFrame<Frame>,
        used_dual_prime: bool,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) {
        match frame
            .syntax
            .kind()
            .expect("decoder assembles validated syntax")
        {
            CodedFrameKind::I | CodedFrameKind::P => {
                self.complete_anchor(frame, used_dual_prime, emit);
            }
            CodedFrameKind::B => emit(VideoEvent::Frame(frame)),
        }
    }

    /// Checks and commits a frame when the caller does not have a separate
    /// fallible storage-freeze boundary (primarily direct state-machine tests).
    #[allow(dead_code)]
    pub(crate) fn checked_complete_frame(
        &mut self,
        frame: DecodedFrame<Frame>,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) -> Result<(), ReferenceError> {
        self.preflight_complete_frame(&frame)?;
        self.complete_frame(frame, false, emit);
        Ok(())
    }

    /// Publishes a caller-checked earliest I-picture while retaining references.
    #[allow(
        dead_code,
        reason = "standalone state-machine tests include this module without decoder gating"
    )]
    pub(crate) fn release_intra(&mut self, emit: &mut impl FnMut(VideoEvent<Frame>)) -> bool {
        if let Some(anchor) = self.future.as_mut()
            && anchor.pending_output
            && anchor.frame.syntax.kind() == Ok(CodedFrameKind::I)
            && anchor.frame.syntax.second_picture().is_none()
            && anchor
                .frame
                .syntax
                .first_picture()
                .header
                .temporal_reference
                == 0
        {
            emit(VideoEvent::Frame(anchor.frame.clone()));
            anchor.pending_output = false;
            return true;
        }
        false
    }

    /// Flushes the last delayed anchor before the sequence-end event.
    pub(crate) fn end(
        &mut self,
        position: StreamPosition,
        reason: StreamEndReason,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) {
        if let Some(anchor) = self.future.take()
            && anchor.pending_output
        {
            emit(VideoEvent::Frame(anchor.frame));
        }
        self.past = None;
        self.pending_gop = None;
        self.leading_b_policy = None;
        emit(VideoEvent::StreamEnded { position, reason });
    }

    fn complete_anchor(
        &mut self,
        frame: DecodedFrame<Frame>,
        used_dual_prime: bool,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) {
        let kind = frame
            .syntax
            .kind()
            .expect("decoder assembles validated complete-frame syntax");
        let previous = self.future.take();

        if let Some(anchor) = previous.as_ref()
            && anchor.pending_output
        {
            emit(VideoEvent::Frame(anchor.frame.clone()));
        }
        let pair_policy = if kind.starts_with_intra() {
            self.pending_gop.take().unwrap_or(GopReferencePolicy::Open)
        } else {
            GopReferencePolicy::Open
        };
        self.leading_b_policy = kind.starts_with_intra().then_some(pair_policy);

        self.past = match pair_policy {
            GopReferencePolicy::Open => previous.filter(|anchor| anchor.reference_usable),
            GopReferencePolicy::Closed | GopReferencePolicy::BrokenLink => None,
        };

        let mut next = Anchor {
            frame,
            pending_output: !self.low_delay,
            reference_usable: true,
            used_dual_prime,
        };
        if self.low_delay {
            emit(VideoEvent::Frame(next.frame.clone()));
            next.pending_output = false;
            self.past = None;
            self.leading_b_policy = None;
        }
        self.future = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CodedFrameSyntax, CodedPictureInfo, CodedPictureRange, FieldParity, FrameLayout,
        IntraDcPrecision, PictureCodingExtension, PictureCodingFlags, PictureCodingType,
        PictureDuration, PictureHeader, PictureStructure, PresentationCadence, PresentationInfo,
        TimeCode,
    };
    use alloc::{vec, vec::Vec};

    fn picture(temporal_reference: u16, coding_type: PictureCodingType) -> DecodedFrame<Vec<u8>> {
        DecodedFrame {
            syntax: CodedFrameSyntax::frame(CodedPictureInfo {
                header: PictureHeader {
                    position: StreamPosition::byte(0),
                    temporal_reference,
                    coding_type,
                    vbv_delay: 0xffff,
                    extra_information_bytes: 0,
                },
                coding: PictureCodingExtension {
                    position: StreamPosition::byte(0),
                    f_code: [[1; 2]; 2],
                    intra_dc_precision: IntraDcPrecision::EightBit,
                    picture_structure: PictureStructure::Frame,
                    flags: PictureCodingFlags::from_test_bits(0),
                    composite_display: None,
                },
                slice_count: 1,
                source_range: CodedPictureRange { start: 0, end: 1 },
            })
            .unwrap(),
            layout: FrameLayout {
                visible_width: 16,
                visible_height: 16,
                coded_width: 16,
                coded_height: 16,
                y_stride: 16,
                chroma_stride: 8,
                cb_offset: 256,
                cr_offset: 320,
                allocation_len: 384,
            },
            frame: vec![
                u8::try_from(temporal_reference)
                    .expect("fixture temporal reference fits a byte");
                384
            ],
            presentation: PresentationInfo {
                cadence: PresentationCadence::ProgressiveFrames { count: 1 },
                duration: PictureDuration {
                    numerator: 1,
                    denominator: 25,
                },
            },
        }
    }
    fn emitted_picture_order(events: &[VideoEvent<Vec<u8>>]) -> Vec<u16> {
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
        mut picture: DecodedFrame<Vec<u8>>,
        first: FieldParity,
        count: u8,
    ) -> DecodedFrame<Vec<u8>> {
        picture.presentation.cadence = PresentationCadence::InterlacedFields {
            first,
            count,
            progressive_frame: count == 3,
        };
        picture
    }

    #[test]
    fn a_next_anchor_emits_and_rotates_the_previous_future() {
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
                .checked_complete_frame(picture(temporal_reference, coding_type), &mut |event| {
                    events.push(event);
                })
                .expect("picture has the required anchors");
        }

        assert_eq!(emitted_picture_order(&events), [0, 1, 2, 3]);
        let references = reorder.b_references().expect("rotated pair is available");
        assert_eq!(references.past.expect("past anchor")[0], 3);
        assert_eq!(references.future[0], 6);
        reorder.end(
            StreamPosition::byte(100),
            StreamEndReason::SequenceEndCode,
            &mut |_| {},
        );
        assert!(matches!(
            reorder.p_reference(),
            Err(ReferenceError::PreviousAnchorUnavailable)
        ));
    }

    #[test]
    fn closed_and_broken_gops_withhold_the_pre_gop_past_anchor() {
        for (closed_gop, broken_link) in [(true, false), (false, true)] {
            let mut reorder = AnchorReorder::new();
            reorder
                .checked_complete_frame(picture(9, PictureCodingType::P), &mut |_| {})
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
                .checked_complete_frame(picture(2, PictureCodingType::I), &mut |_| {})
                .expect("new I completes");

            let references = reorder.b_references().expect("future I is available");
            assert!(references.past.is_none());
        }
    }

    #[test]
    fn changed_format_flushes_the_old_delayed_anchor_first() {
        let mut reorder = AnchorReorder::new();
        let format = VideoFormat {
            layout: picture(0, PictureCodingType::I).layout,
            aspect_ratio: crate::AspectRatio::Ratio4By3,
            frame_rate: crate::ExactFrameRate {
                numerator: 25,
                denominator: 1,
            },
            progressive_sequence: true,
            chroma_format: crate::ChromaFormat::Chroma420,
            sequence_display: None,
        };
        let mut events = Vec::new();
        reorder.sequence(format, false, &mut |event| events.push(event));
        reorder
            .checked_complete_frame(picture(0, PictureCodingType::I), &mut |event| {
                events.push(event);
            })
            .expect("I completes");
        let mut changed = format;
        changed.frame_rate.numerator = 30;
        reorder.sequence(changed, false, &mut |event| events.push(event));
        assert!(
            matches!(events[1], VideoEvent::Frame(ref value) if value.syntax.first_picture().header.temporal_reference == 0)
        );
        assert!(matches!(events[2], VideoEvent::FormatChanged(value) if value == changed));
        reorder
            .checked_complete_frame(picture(1, PictureCodingType::P), &mut |event| {
                events.push(event);
            })
            .expect("P completes");

        assert!(matches!(events[0], VideoEvent::FormatChanged(value) if value == format));
        assert_eq!(emitted_picture_order(&events), [0]);
    }

    #[test]
    fn sequence_end_flushes_a_delayed_anchor_across_a_cadence_break() {
        let mut reorder = AnchorReorder::new();
        let mut events = Vec::new();
        reorder
            .checked_complete_frame(
                with_interlaced_cadence(picture(0, PictureCodingType::I), FieldParity::Top, 2),
                &mut |event| events.push(event),
            )
            .expect("first anchor completes");
        reorder
            .checked_complete_frame(
                with_interlaced_cadence(picture(1, PictureCodingType::P), FieldParity::Bottom, 2),
                &mut |event| events.push(event),
            )
            .expect("second anchor delays after publishing the first");

        reorder.end(
            StreamPosition::byte(100),
            StreamEndReason::SequenceEndCode,
            &mut |event| events.push(event),
        );

        assert_eq!(emitted_picture_order(&events), [0, 1]);
        assert!(matches!(
            events.last(),
            Some(VideoEvent::StreamEnded { .. })
        ));
    }

    #[test]
    fn three_field_picture_inverts_the_required_next_first_field() {
        let mut reorder = AnchorReorder::new();
        let mut events = Vec::new();
        reorder
            .checked_complete_frame(
                with_interlaced_cadence(picture(0, PictureCodingType::I), FieldParity::Top, 3),
                &mut |event| events.push(event),
            )
            .expect("first anchor completes");
        reorder
            .checked_complete_frame(
                with_interlaced_cadence(picture(1, PictureCodingType::P), FieldParity::Bottom, 2),
                &mut |event| events.push(event),
            )
            .expect("three output fields make bottom the next valid first field");
        reorder.end(
            StreamPosition::byte(100),
            StreamEndReason::SequenceEndCode,
            &mut |event| events.push(event),
        );

        assert_eq!(emitted_picture_order(&events), [0, 1]);
    }

    #[test]
    fn b_picture_cadence_break_passes_through_in_presentation_order() {
        let mut reorder = AnchorReorder::new();
        let mut events = Vec::new();
        for (temporal_reference, coding_type) in
            [(0, PictureCodingType::I), (2, PictureCodingType::P)]
        {
            reorder
                .checked_complete_frame(
                    with_interlaced_cadence(
                        picture(temporal_reference, coding_type),
                        FieldParity::Top,
                        2,
                    ),
                    &mut |event| events.push(event),
                )
                .expect("anchor completes");
        }

        reorder
            .checked_complete_frame(
                with_interlaced_cadence(picture(1, PictureCodingType::B), FieldParity::Bottom, 2),
                &mut |event| events.push(event),
            )
            .expect("a bottom-first B picture after a top-ending I is an authored cadence break");

        assert_eq!(emitted_picture_order(&events), [0, 1]);
    }
}
