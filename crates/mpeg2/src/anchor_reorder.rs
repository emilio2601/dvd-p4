//! Fixed-state reference ownership and presentation reordering for complete
//! frames assembled from frame pictures or field-picture pairs, from ITU-T
//! H.262 (02/2000), second edition, clauses 6.1.1.11, 6.3.8 through 6.3.10,
//! and 7.12.

use crate::{
    CodedFrameKind, DecodedFrame, FieldParity, GroupHeader, PresentationCadence, StreamPosition,
    VideoEvent, VideoFormat,
};

/// Whether a repeated sequence permits prediction from the retained anchor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReferenceCompatibility {
    Compatible,
    Incompatible,
}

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

/// Why a reconstructed picture cannot follow the already published fields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CadenceError {
    pub(crate) position: StreamPosition,
    pub(crate) expected: FieldParity,
    pub(crate) actual: FieldParity,
}

/// Failure while completing a picture in presentation order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CompleteFrameError {
    Reference(ReferenceError),
    Cadence(CadenceError),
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
    next_output_field: Option<FieldParity>,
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
            next_output_field: None,
        }
    }

    /// Applies a validated sequence transition after publishing any delayed
    /// old-format anchor ahead of the new format event.
    pub(crate) fn sequence(
        &mut self,
        format: VideoFormat,
        low_delay: bool,
        compatibility: ReferenceCompatibility,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) -> Result<(), CadenceError> {
        if self.active_format != Some(format)
            && let Some(future) = self.future.as_ref()
            && future.pending_output
        {
            let next_output_field = checked_cadence(self.next_output_field, &future.frame)?;
            emit(VideoEvent::Frame(future.frame.clone()));
            self.next_output_field = next_output_field;
        }

        self.low_delay = low_delay;
        self.past = None;
        self.leading_b_policy = None;
        self.pending_gop = None;

        if let Some(future) = self.future.as_mut()
            && compatibility == ReferenceCompatibility::Incompatible
        {
            future.reference_usable = false;
        }

        if self.active_format == Some(format) {
            return Ok(());
        }

        if let Some(future) = self.future.as_mut()
            && future.pending_output
        {
            future.pending_output = false;
        }
        self.next_output_field = None;
        self.active_format = Some(format);
        emit(VideoEvent::FormatChanged(format));
        Ok(())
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

    /// Checks every rejectable reference and cadence condition before storage
    /// is frozen and ownership state is changed.
    pub(crate) fn preflight_complete_frame<CandidateFrame>(
        &self,
        frame: &DecodedFrame<CandidateFrame>,
    ) -> Result<(), CompleteFrameError> {
        match frame
            .syntax
            .kind()
            .expect("decoder assembles validated syntax")
        {
            CodedFrameKind::B => {
                self.b_references().map_err(CompleteFrameError::Reference)?;
                checked_cadence(self.next_output_field, frame)
                    .map_err(CompleteFrameError::Cadence)?;
            }
            CodedFrameKind::I | CodedFrameKind::P => {
                let mut next_output_field = self.next_output_field;
                if let Some(anchor) = self.future.as_ref()
                    && anchor.pending_output
                {
                    next_output_field = checked_cadence(next_output_field, &anchor.frame)
                        .map_err(CompleteFrameError::Cadence)?;
                }
                if self.low_delay {
                    checked_cadence(next_output_field, frame)
                        .map_err(CompleteFrameError::Cadence)?;
                }
            }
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
            CodedFrameKind::B => {
                let next_output_field = checked_cadence(self.next_output_field, &frame)
                    .expect("frame cadence was checked before freezing storage");
                emit(VideoEvent::Frame(frame));
                self.next_output_field = next_output_field;
            }
        }
    }

    /// Checks and commits a frame when the caller does not have a separate
    /// fallible storage-freeze boundary (primarily direct state-machine tests).
    #[allow(dead_code)]
    pub(crate) fn checked_complete_frame(
        &mut self,
        frame: DecodedFrame<Frame>,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) -> Result<(), CompleteFrameError> {
        self.preflight_complete_frame(&frame)?;
        self.complete_frame(frame, false, emit);
        Ok(())
    }

    /// Flushes the last delayed anchor before the sequence-end event.
    pub(crate) fn end(
        &mut self,
        position: StreamPosition,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) -> Result<(), CadenceError> {
        let pending_cadence = self
            .future
            .as_ref()
            .filter(|anchor| anchor.pending_output)
            .map(|anchor| checked_cadence(self.next_output_field, &anchor.frame))
            .transpose()?;
        if let Some(anchor) = self.future.take()
            && anchor.pending_output
        {
            emit(VideoEvent::Frame(anchor.frame));
            self.next_output_field =
                pending_cadence.expect("pending anchor cadence was checked before taking it");
        }
        self.past = None;
        self.pending_gop = None;
        self.leading_b_policy = None;
        self.next_output_field = None;
        emit(VideoEvent::EndOfSequence(position));
        Ok(())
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
        let previous = self.future.as_ref();

        let mut next_output_field = self.next_output_field;
        if let Some(anchor) = previous
            && anchor.pending_output
        {
            next_output_field = checked_cadence(next_output_field, &anchor.frame)
                .expect("pending anchor cadence was checked before freezing storage");
        }
        if self.low_delay {
            next_output_field = checked_cadence(next_output_field, &frame)
                .expect("current cadence was checked before freezing storage");
        }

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
        self.next_output_field = next_output_field;
    }
}

fn checked_cadence<Frame>(
    current: Option<FieldParity>,
    frame: &DecodedFrame<Frame>,
) -> Result<Option<FieldParity>, CadenceError> {
    let PresentationCadence::InterlacedFields { first, count, .. } = frame.presentation.cadence
    else {
        return Ok(current);
    };
    if let Some(expected) = current
        && expected != first
    {
        return Err(CadenceError {
            position: cadence_position(frame),
            expected,
            actual: first,
        });
    }
    Ok(Some(if count % 2 == 0 {
        first
    } else {
        opposite(first)
    }))
}

fn cadence_position<Frame>(frame: &DecodedFrame<Frame>) -> StreamPosition {
    let first = frame.syntax.first_picture();
    match frame.syntax {
        crate::CodedFrameSyntax::Frame { .. } => {
            StreamPosition::from_relative_bits(first.coding.position.byte_offset, 24)
        }
        crate::CodedFrameSyntax::Fields { .. } => {
            StreamPosition::from_relative_bits(first.coding.position.byte_offset, 22)
        }
    }
}

const fn opposite(parity: FieldParity) -> FieldParity {
    match parity {
        FieldParity::Top => FieldParity::Bottom,
        FieldParity::Bottom => FieldParity::Top,
    }
}
