//! Fixed-state reference ownership and presentation reordering for progressive
//! frame pictures from ITU-T H.262 (02/2000), second edition, clauses 6.1.1.11,
//! 6.3.8 through 6.3.10, and 7.12.

use crate::{
    DecodedPicture, GroupHeader, PictureCodingType, StreamPosition, VideoEvent, VideoFormat,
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

/// Borrowed anchors for one B-picture reconstruction.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BReferences<'a, Frame> {
    pub(crate) past: Option<&'a Frame>,
    pub(crate) future: &'a Frame,
}

#[derive(Debug)]
struct Anchor<Frame> {
    picture: DecodedPicture<Frame>,
    pending_output: bool,
    reference_usable: bool,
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
        compatibility: ReferenceCompatibility,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) {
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
            return;
        }

        if let Some(future) = self.future.as_mut()
            && future.pending_output
        {
            emit(VideoEvent::Picture(future.picture.clone()));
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
            .map(|anchor| &anchor.picture.frame)
            .ok_or(ReferenceError::PreviousAnchorUnavailable)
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
            .map(|anchor| &anchor.picture.frame);
        Ok(BReferences {
            past,
            future: &future.picture.frame,
        })
    }

    /// Publishes one successfully completed picture without retaining B frames.
    pub(crate) fn complete_picture(
        &mut self,
        picture: DecodedPicture<Frame>,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) -> Result<(), ReferenceError> {
        match picture.picture.coding_type {
            PictureCodingType::I | PictureCodingType::P => {
                self.complete_anchor(picture, emit);
                Ok(())
            }
            PictureCodingType::B => {
                self.b_references()?;
                emit(VideoEvent::Picture(picture));
                Ok(())
            }
        }
    }

    /// Flushes the last delayed anchor before the sequence-end event.
    pub(crate) fn end(
        &mut self,
        position: StreamPosition,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) {
        self.past = None;
        if let Some(anchor) = self.future.take()
            && anchor.pending_output
        {
            emit(VideoEvent::Picture(anchor.picture));
        }
        self.pending_gop = None;
        self.leading_b_policy = None;
        emit(VideoEvent::EndOfSequence(position));
    }

    fn complete_anchor(
        &mut self,
        picture: DecodedPicture<Frame>,
        emit: &mut impl FnMut(VideoEvent<Frame>),
    ) {
        let coding_type = picture.picture.coding_type;
        let previous = self.future.take();

        if let Some(anchor) = previous.as_ref()
            && anchor.pending_output
        {
            emit(VideoEvent::Picture(anchor.picture.clone()));
        }
        let pair_policy = if coding_type == PictureCodingType::I {
            self.pending_gop.take().unwrap_or(GopReferencePolicy::Open)
        } else {
            GopReferencePolicy::Open
        };
        self.leading_b_policy = (coding_type == PictureCodingType::I).then_some(pair_policy);

        self.past = match pair_policy {
            GopReferencePolicy::Open => previous.filter(|anchor| anchor.reference_usable),
            GopReferencePolicy::Closed | GopReferencePolicy::BrokenLink => None,
        };

        let mut next = Anchor {
            picture,
            pending_output: !self.low_delay,
            reference_usable: true,
        };
        if self.low_delay {
            emit(VideoEvent::Picture(next.picture.clone()));
            next.pending_output = false;
            self.past = None;
            self.leading_b_policy = None;
        }
        self.future = Some(next);
    }
}
