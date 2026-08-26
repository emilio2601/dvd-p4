//! Streaming reconstruction of progressive Main Profile I/P pictures from
//! ITU-T H.262 (02/2000), clauses 6.1.1.4, 6.1.2, 6.1.2.2, 6.2.3.7,
//! 6.2.3.2, 6.2.4 through 6.2.6, 6.3.11, 6.3.16 through 6.3.18,
//! 7.1 through 7.4, and Table 8-5.

use crate::{
    DecodeError, DecodeLimits, FrameLayout, FrameStore, HeaderTraceEvent, IntraCodingOptions,
    IntraQuantizerMatrix, IntraSliceDecodeError, MalformedError, MalformedKind,
    PictureCodingExtension, PictureHeader, PresentationInfo, QuantizerScaleType,
    SequenceParameters, StartCode, StartCodeUnit, StartCodeUnitAssembler, StreamPosition,
    SyntaxContext, VideoFormat,
    intra_slice::decode_intra_slice_with_picture_options,
    motion::FrameMotionFCode,
    output::progressive_presentation,
    p_slice::{decode_progressive_p_slice, first_predicted_macroblock},
    parse_intra_slice_start,
    stream::HeaderState,
};

/// Failure while incrementally reconstructing supported pictures.
#[derive(Debug)]
pub enum StreamingDecodeError<AllocationError> {
    /// Invalid, incomplete, limited, or unsupported elementary-stream syntax.
    Stream(DecodeError),
    /// The caller's frame allocator rejected a checked layout.
    Allocation {
        /// Picture-coding extension whose validated picture required storage.
        position: StreamPosition,
        /// Platform-specific allocation failure.
        error: AllocationError,
    },
    /// Slice coefficient decoding or macroblock reconstruction failed.
    Slice(IntraSliceDecodeError),
    /// A progressive P slice failed during syntax or reconstruction.
    PredictedSlice(crate::PredictedSliceDecodeError),
    /// A P picture appeared before a complete reference was available.
    ReferenceUnavailable {
        /// Position of the P picture coding type.
        position: StreamPosition,
    },
}

impl<AllocationError> From<DecodeError> for StreamingDecodeError<AllocationError> {
    fn from(error: DecodeError) -> Self {
        Self::Stream(error)
    }
}

impl<AllocationError> From<IntraSliceDecodeError> for StreamingDecodeError<AllocationError> {
    fn from(error: IntraSliceDecodeError) -> Self {
        Self::Slice(error)
    }
}

impl<AllocationError> From<crate::PredictedSliceDecodeError>
    for StreamingDecodeError<AllocationError>
{
    fn from(error: crate::PredictedSliceDecodeError) -> Self {
        Self::PredictedSlice(error)
    }
}

/// One complete decoded picture with an owned immutable frame handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedPicture<Frame> {
    /// Header that introduced the reconstructed picture.
    pub picture: PictureHeader,
    /// Validated coding controls used for reconstruction.
    pub coding: PictureCodingExtension,
    /// Visible and macroblock-rounded frame layout.
    pub layout: FrameLayout,
    /// Complete immutable Y, Cb, and Cr storage handle.
    pub frame: Frame,
    /// Number of slices contributing to this picture.
    pub slice_count: u16,
    /// Normative progressive output cadence and exact duration.
    pub presentation: PresentationInfo,
}

/// Ordered decoder output independent of platform I/O and clocks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VideoEvent<Frame> {
    /// A validated sequence changed the decoded frame format.
    FormatChanged(VideoFormat),
    /// A complete decoded picture in normative presentation order.
    Picture(DecodedPicture<Frame>),
    /// The elementary sequence ended at this byte position.
    EndOfSequence(StreamPosition),
}

/// Bounded incremental decoder for the supported progressive I/P subset.
///
/// Input is assembled into bounded start-code units. Full frames are obtained
/// through the caller's [`FrameStore`] and remain uniquely writable until a
/// non-slice start code terminates the current picture. Completion freezes the
/// storage, retains a shared I/P reference, and transfers another immutable
/// handle through the output event.
///
/// A decoder must not be reused after any returned error.
pub struct Mpeg2Decoder<Allocator>
where
    Allocator: FrameStore,
{
    assembler: StartCodeUnitAssembler,
    state: DecoderState<Allocator>,
}

impl<Allocator> Mpeg2Decoder<Allocator>
where
    Allocator: FrameStore,
{
    /// Creates a streaming decoder with explicit bounds and allocation policy.
    #[must_use]
    pub const fn new(limits: DecodeLimits, allocator: Allocator) -> Self {
        Self {
            assembler: StartCodeUnitAssembler::new(limits.max_unit_bytes),
            state: DecoderState::new(limits, allocator),
        }
    }

    /// Absolute offset immediately following all accepted input.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.assembler.position()
    }

    /// Pushes arbitrary elementary-stream bytes and emits completed pictures.
    ///
    /// A picture is emitted only after all macroblocks have been reconstructed
    /// exactly once and the following non-slice start code has been observed.
    /// Events emitted before a later error remain valid.
    ///
    /// # Errors
    ///
    /// Returns typed stream, allocation, slice, reconstruction, or coverage
    /// errors. The current picture is never emitted after one of these failures.
    pub fn push(
        &mut self,
        bytes: &[u8],
        mut emit: impl FnMut(VideoEvent<Allocator::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let state = &mut self.state;
        let mut decode_error = None;
        let assembly_result = self.assembler.push_with_boundary(bytes, |unit, boundary| {
            if decode_error.is_none()
                && let Err(error) = state.process_unit(unit, Some(boundary), &mut emit)
            {
                decode_error = Some(error);
            }
        });
        if let Some(error) = decode_error {
            return Err(error);
        }
        assembly_result.map_err(StreamingDecodeError::Stream)
    }

    /// Finishes a complete elementary stream and processes its final unit.
    ///
    /// # Errors
    ///
    /// Returns a typed error for truncated syntax, a missing sequence end,
    /// incomplete picture coverage, allocation failure, or slice failure.
    pub fn finish(
        self,
        mut emit: impl FnMut(VideoEvent<Allocator::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let position = self.assembler.position();
        let mut state = self.state;
        let mut decode_error = None;
        let assembly_result = self.assembler.finish(|unit| {
            if decode_error.is_none()
                && let Err(error) = state.process_unit(unit, None, &mut emit)
            {
                decode_error = Some(error);
            }
        });
        if let Some(error) = decode_error {
            return Err(error);
        }
        assembly_result.map_err(StreamingDecodeError::Stream)?;
        state.header.finish(position)?;
        Ok(())
    }
}

struct DecoderState<Allocator>
where
    Allocator: FrameStore,
{
    limits: DecodeLimits,
    allocator: Allocator,
    header: HeaderState,
    sequence: Option<SequenceParameters>,
    pending_picture: Option<PictureHeader>,
    active_picture: Option<ActivePicture<Allocator::WritableFrame>>,
    reference: Option<Allocator::SharedFrame>,
    reference_layout: Option<FrameLayout>,
}

impl<Allocator> DecoderState<Allocator>
where
    Allocator: FrameStore,
{
    const fn new(limits: DecodeLimits, allocator: Allocator) -> Self {
        Self {
            limits,
            allocator,
            header: HeaderState::new(limits),
            sequence: None,
            pending_picture: None,
            active_picture: None,
            reference: None,
            reference_layout: None,
        }
    }

    fn process_unit(
        &mut self,
        unit: StartCodeUnit<'_>,
        boundary: Option<StartCode>,
        emit: &mut impl FnMut(VideoEvent<Allocator::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let event = self.header.process_unit(unit)?;
        match event {
            HeaderTraceEvent::SequenceHeader(_) => {
                self.sequence = None;
            }
            HeaderTraceEvent::SequenceExtension { parameters, .. } => {
                let layout = FrameLayout::for_sequence(parameters, self.limits)?;
                if self
                    .reference_layout
                    .is_some_and(|previous| previous != layout)
                {
                    self.reference = None;
                    self.reference_layout = None;
                }
                self.sequence = Some(parameters);
                emit(VideoEvent::FormatChanged(VideoFormat::for_sequence(
                    parameters, layout,
                )));
            }
            HeaderTraceEvent::Picture(picture) => {
                self.pending_picture = Some(picture);
            }
            HeaderTraceEvent::PictureCodingExtension(coding) => {
                self.begin_picture(coding)?;
            }
            HeaderTraceEvent::QuantMatrixExtension {
                intra_quantizer_matrix,
                non_intra_quantizer_matrix,
                ..
            } => {
                if let Some(matrix) = intra_quantizer_matrix {
                    self.sequence
                        .as_mut()
                        .expect("matrix extension requires sequence state")
                        .intra_quantizer_matrix = matrix;
                    self.active_picture
                        .as_mut()
                        .expect("matrix extension follows picture coding")
                        .intra_quantizer_matrix = matrix;
                }
                if let Some(matrix) = non_intra_quantizer_matrix {
                    self.sequence
                        .as_mut()
                        .expect("matrix extension requires sequence state")
                        .non_intra_quantizer_matrix = matrix;
                    self.active_picture
                        .as_mut()
                        .expect("matrix extension follows picture coding")
                        .non_intra_quantizer_matrix = matrix;
                }
            }
            HeaderTraceEvent::Slice(slice) => {
                self.decode_slice(unit, slice)?;
                if let Some(next_start_code) = boundary
                    && !(0x01..=0xaf).contains(&next_start_code.code)
                {
                    self.complete_picture(next_start_code, emit)?;
                }
            }
            HeaderTraceEvent::SequenceEnd(start_code) => emit(VideoEvent::EndOfSequence(
                StreamPosition::byte(start_code.prefix_offset),
            )),
            HeaderTraceEvent::Group(_) | HeaderTraceEvent::UserData { .. } => {}
        }
        Ok(())
    }

    fn begin_picture(
        &mut self,
        coding: PictureCodingExtension,
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let sequence = self
            .sequence
            .expect("header state emits picture coding only within a sequence");
        let picture = self
            .pending_picture
            .take()
            .expect("header state emits picture coding only after a picture header");
        if picture.coding_type == crate::PictureCodingType::P && self.reference.is_none() {
            return Err(StreamingDecodeError::ReferenceUnavailable {
                position: StreamPosition::from_relative_bits(picture.position.byte_offset, 10),
            });
        }
        let layout = FrameLayout::for_sequence(sequence, self.limits)?;
        let frame =
            self.allocator
                .allocate(layout)
                .map_err(|error| StreamingDecodeError::Allocation {
                    position: coding.position,
                    error,
                })?;
        self.active_picture = Some(ActivePicture {
            picture,
            coding,
            layout,
            intra_quantizer_matrix: sequence.intra_quantizer_matrix,
            non_intra_quantizer_matrix: sequence.non_intra_quantizer_matrix,
            quantizer_scale_type: if coding.flags.q_scale_type() {
                QuantizerScaleType::NonLinear
            } else {
                QuantizerScaleType::Linear
            },
            intra_coding_options: IntraCodingOptions::for_picture(coding),
            frame,
            next_uncovered_address: 0,
            slice_count: 0,
            presentation: progressive_presentation(sequence, coding),
        });
        Ok(())
    }

    fn decode_slice(
        &mut self,
        unit: StartCodeUnit<'_>,
        slice: crate::SliceHeader,
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let sequence = self
            .sequence
            .expect("header state emits slices only within a sequence");
        let active = self
            .active_picture
            .as_mut()
            .expect("header state emits slices only after picture coding");
        let (first_position, first_address) = match active.picture.coding_type {
            crate::PictureCodingType::I => {
                let start = parse_intra_slice_start(unit, slice, sequence)?;
                (start.macroblock.position, start.macroblock.address)
            }
            crate::PictureCodingType::P => first_predicted_macroblock(unit, slice, active.layout)?,
            crate::PictureCodingType::B => unreachable!("B pictures fail subset validation"),
        };
        if first_address < active.next_uncovered_address {
            return Err(coverage_error(
                first_position,
                MalformedKind::OverlappingSlice {
                    first_address,
                    next_uncovered_address: active.next_uncovered_address,
                },
            ));
        }
        if first_address > active.next_uncovered_address {
            return Err(coverage_error(
                first_position,
                MalformedKind::MissingMacroblocks {
                    first_address: active.next_uncovered_address,
                    count: first_address - active.next_uncovered_address,
                },
            ));
        }

        let last_address = match active.picture.coding_type {
            crate::PictureCodingType::I => {
                let concealment_f_code =
                    active.coding.flags.concealment_motion_vectors().then(|| {
                        FrameMotionFCode::new(
                            active.coding.f_code[0][0],
                            active.coding.f_code[0][1],
                        )
                        .expect("validated concealment motion f_code values are usable")
                    });
                decode_intra_slice_with_picture_options(
                    unit,
                    slice,
                    active.layout,
                    &active.intra_quantizer_matrix,
                    active.quantizer_scale_type,
                    active.intra_coding_options,
                    concealment_f_code,
                    active.frame.as_mut(),
                )?
                .last_macroblock_address
            }
            crate::PictureCodingType::P => {
                let reference = self
                    .reference
                    .as_ref()
                    .expect("P picture began with a reference");
                decode_progressive_p_slice(
                    unit,
                    slice,
                    active.layout,
                    &active.intra_quantizer_matrix,
                    &active.non_intra_quantizer_matrix,
                    active.quantizer_scale_type,
                    active.intra_coding_options,
                    active.coding,
                    active.frame.as_mut(),
                    reference.as_ref(),
                )?
                .last_macroblock_address
            }
            crate::PictureCodingType::B => unreachable!("B pictures fail subset validation"),
        };
        active.next_uncovered_address = last_address.saturating_add(1);
        active.slice_count = active.slice_count.saturating_add(1);
        Ok(())
    }

    fn complete_picture(
        &mut self,
        boundary: StartCode,
        emit: &mut impl FnMut(VideoEvent<Allocator::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Allocator::Error>> {
        let active = self
            .active_picture
            .take()
            .expect("a decoded slice belongs to an active picture");
        let macroblock_count = (active.layout.coded_width / 16) * (active.layout.coded_height / 16);
        if active.next_uncovered_address != macroblock_count {
            return Err(coverage_error(
                StreamPosition::byte(boundary.prefix_offset),
                MalformedKind::MissingMacroblocks {
                    first_address: active.next_uncovered_address,
                    count: macroblock_count - active.next_uncovered_address,
                },
            ));
        }

        let frame = self.allocator.freeze(active.frame);
        self.reference = Some(frame.clone());
        self.reference_layout = Some(active.layout);
        emit(VideoEvent::Picture(DecodedPicture {
            picture: active.picture,
            coding: active.coding,
            layout: active.layout,
            frame,
            slice_count: active.slice_count,
            presentation: active.presentation,
        }));
        Ok(())
    }
}

#[derive(Debug)]
struct ActivePicture<Frame> {
    picture: PictureHeader,
    coding: PictureCodingExtension,
    layout: FrameLayout,
    intra_quantizer_matrix: IntraQuantizerMatrix,
    non_intra_quantizer_matrix: crate::NonIntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    intra_coding_options: IntraCodingOptions,
    frame: Frame,
    next_uncovered_address: u16,
    slice_count: u16,
    presentation: PresentationInfo,
}

fn coverage_error<AllocationError>(
    position: StreamPosition,
    kind: MalformedKind,
) -> StreamingDecodeError<AllocationError> {
    StreamingDecodeError::Stream(
        MalformedError {
            position,
            context: SyntaxContext::PictureData,
            kind,
        }
        .into(),
    )
}
