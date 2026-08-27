//! Streaming reconstruction of Main Profile 4:2:0 frame I/P/B pictures from
//! ITU-T H.262 (02/2000), clauses 6.1.1.4, 6.1.2, 6.1.2.2, 6.2.3.7,
//! 6.2.3.2, 6.2.4 through 6.2.6, 6.3.11, 6.3.16 through 6.3.18,
//! 7.1 through 7.4, and Table 8-5.

use crate::{
    DecodeError, DecodeLimits, FrameLayout, FrameStore, HeaderTraceEvent, IntraQuantizerMatrix,
    IntraSliceDecodeError, MalformedError, MalformedKind, PictureBlockCodingOptions,
    PictureCodingExtension, PictureHeader, PresentationInfo, QuantizerScaleType,
    SequenceParameters, StartCode, StartCodeUnit, StartCodeUnitAssembler, StreamPosition,
    SyntaxContext, VideoFormat,
    anchor_reorder::{
        AnchorReorder, CadenceError, CompletePictureError, ReferenceCompatibility, ReferenceError,
    },
    b_slice::{
        BidirectionalReferences, BidirectionalSliceContext, decode_prepared_progressive_b_slice,
    },
    intra_slice::decode_prepared_intra_slice,
    macroblock::parse_intra_slice_start_for_picture,
    motion::FrameMotionFCode,
    output::frame_presentation,
    p_slice::{
        PredictedSliceContext, decode_prepared_progressive_p_slice, parse_predicted_slice_start,
    },
    stream::HeaderState,
};

/// Failure while incrementally reconstructing supported pictures.
#[derive(Debug)]
pub enum StreamingDecodeError<AllocationError> {
    /// Invalid, incomplete, limited, or unsupported elementary-stream syntax.
    Stream(DecodeError),
    /// The caller's frame store rejected a checked layout.
    Allocation {
        /// Picture-coding extension whose validated picture required storage.
        position: StreamPosition,
        /// Platform-specific allocation failure.
        error: AllocationError,
    },
    /// Slice coefficient decoding or macroblock reconstruction failed.
    IntraSlice(IntraSliceDecodeError),
    /// A predicted frame-picture slice failed during syntax or reconstruction.
    PredictedSlice(crate::PredictedSliceDecodeError),
    /// A predicted picture appeared before a required anchor was available.
    ReferenceUnavailable {
        /// Position of the predicted picture coding type.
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
        Self::IntraSlice(error)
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
    /// Normative output cadence and exact duration.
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

/// Bounded incremental decoder for the supported frame-picture I/P/B subset.
///
/// Input is assembled into bounded start-code units. Full frames are obtained
/// through the caller's [`FrameStore`] and remain uniquely writable until a
/// non-slice start code terminates the current picture. Completion freezes the
/// storage. I/P anchors are retained and published in presentation order; B
/// pictures are published immediately and are never retained as references.
///
/// A decoder must not be reused after any returned error.
pub struct Mpeg2Decoder<Store>
where
    Store: FrameStore,
{
    assembler: StartCodeUnitAssembler,
    state: DecoderState<Store>,
}

impl<Store> Mpeg2Decoder<Store>
where
    Store: FrameStore,
{
    /// Creates a streaming decoder with explicit bounds and allocation policy.
    #[must_use]
    pub const fn new(limits: DecodeLimits, frame_store: Store) -> Self {
        Self {
            assembler: StartCodeUnitAssembler::new(limits.max_unit_bytes),
            state: DecoderState::new(limits, frame_store),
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
        mut emit: impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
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

    /// Finishes an elementary stream and processes its final unit.
    ///
    /// # Errors
    ///
    /// EOF after a complete coded picture acts as an implicit sequence end.
    /// Returns a typed error for truncated syntax, incomplete picture coverage,
    /// allocation failure, or slice failure.
    pub fn finish(
        self,
        mut emit: impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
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
        if !state.header.ended() {
            if state.active_picture.is_some() {
                state.complete_picture(StreamPosition::byte(position), &mut emit)?;
            }
            state
                .anchors
                .end(StreamPosition::byte(position), &mut emit)
                .map_err(cadence_error)?;
        }
        Ok(())
    }
}

struct DecoderState<Store>
where
    Store: FrameStore,
{
    limits: DecodeLimits,
    frame_store: Store,
    header: HeaderState,
    format: Option<VideoFormat>,
    pending_format: Option<PendingFormat>,
    active_picture: Option<ActivePicture<Store::WritableFrame>>,
    anchors: AnchorReorder<Store::SharedFrame>,
}

impl<Store> DecoderState<Store>
where
    Store: FrameStore,
{
    const fn new(limits: DecodeLimits, frame_store: Store) -> Self {
        Self {
            limits,
            frame_store,
            header: HeaderState::new(limits),
            format: None,
            pending_format: None,
            active_picture: None,
            anchors: AnchorReorder::new(),
        }
    }

    fn process_unit(
        &mut self,
        unit: StartCodeUnit<'_>,
        boundary: Option<StartCode>,
        emit: &mut impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let event = self.header.process_unit(unit)?;
        if !matches!(
            event,
            HeaderTraceEvent::SequenceExtension { .. }
                | HeaderTraceEvent::SequenceDisplayExtension(_)
                | HeaderTraceEvent::UserData { .. }
        ) {
            self.activate_pending_format(emit)?;
        }
        match event {
            HeaderTraceEvent::SequenceExtension { parameters, .. } => {
                let layout = FrameLayout::for_sequence(parameters, self.limits)?;
                self.pending_format = Some(PendingFormat {
                    format: VideoFormat::for_sequence(parameters, layout, None),
                    low_delay: parameters.low_delay,
                });
            }
            HeaderTraceEvent::SequenceDisplayExtension(extension) => {
                self.pending_format
                    .as_mut()
                    .expect("display extension follows a validated sequence extension")
                    .format
                    .sequence_display = Some(extension.display);
            }
            HeaderTraceEvent::PictureCodingExtension {
                picture,
                coding,
                parameters,
            } => {
                self.begin_picture(picture, coding, parameters)?;
            }
            HeaderTraceEvent::QuantMatrixExtension {
                intra_quantizer_matrix,
                non_intra_quantizer_matrix,
                ..
            } => {
                if let Some(matrix) = intra_quantizer_matrix {
                    self.active_picture
                        .as_mut()
                        .expect("matrix extension follows picture coding")
                        .intra_quantizer_matrix = matrix;
                }
                if let Some(matrix) = non_intra_quantizer_matrix {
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
                    self.complete_picture(
                        StreamPosition::byte(next_start_code.prefix_offset),
                        emit,
                    )?;
                }
            }
            HeaderTraceEvent::SequenceEnd(start_code) => self
                .anchors
                .end(StreamPosition::byte(start_code.prefix_offset), emit)
                .map_err(cadence_error)?,
            HeaderTraceEvent::Group(group) => self.anchors.group(group),
            HeaderTraceEvent::SequenceHeader(_)
            | HeaderTraceEvent::Picture(_)
            | HeaderTraceEvent::UserData { .. } => {}
        }
        Ok(())
    }

    fn activate_pending_format(
        &mut self,
        emit: &mut impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let Some(pending) = self.pending_format.take() else {
            return Ok(());
        };
        let compatibility = if self
            .format
            .is_none_or(|previous| previous.layout == pending.format.layout)
        {
            ReferenceCompatibility::Compatible
        } else {
            ReferenceCompatibility::Incompatible
        };
        self.anchors
            .sequence(pending.format, pending.low_delay, compatibility, emit)
            .map_err(cadence_error)?;
        self.format = Some(pending.format);
        Ok(())
    }

    fn begin_picture(
        &mut self,
        picture: PictureHeader,
        coding: PictureCodingExtension,
        sequence: SequenceParameters,
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let reference_position =
            StreamPosition::from_relative_bits(picture.position.byte_offset, 10);
        match picture.coding_type {
            crate::PictureCodingType::I => {}
            crate::PictureCodingType::P => {
                self.anchors
                    .p_reference()
                    .map_err(|error| reference_error(error, reference_position))?;
            }
            crate::PictureCodingType::B => {
                self.anchors
                    .b_references()
                    .map_err(|error| reference_error(error, reference_position))?;
            }
        }
        let layout = FrameLayout::for_sequence(sequence, self.limits)?;
        let frame = self.frame_store.allocate(layout).map_err(|error| {
            StreamingDecodeError::Allocation {
                position: coding.position,
                error,
            }
        })?;
        self.active_picture = Some(ActivePicture {
            sequence,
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
            block_coding_options: PictureBlockCodingOptions::for_picture(coding),
            frame,
            next_uncovered_address: 0,
            slice_count: 0,
            presentation: frame_presentation(sequence, coding),
        });
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn decode_slice(
        &mut self,
        unit: StartCodeUnit<'_>,
        slice: crate::SliceHeader,
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let active = self
            .active_picture
            .as_mut()
            .expect("header state emits slices only after picture coding");
        let prepared = match active.picture.coding_type {
            crate::PictureCodingType::I => {
                let start = parse_intra_slice_start_for_picture(
                    unit,
                    slice,
                    active.sequence,
                    !active.coding.flags.frame_pred_frame_dct(),
                )?;
                PreparedSlice::Intra(start)
            }
            crate::PictureCodingType::P | crate::PictureCodingType::B => {
                PreparedSlice::Predicted(parse_predicted_slice_start(unit, slice, active.layout)?)
            }
        };
        let (first_position, first_address) = prepared.position_and_address();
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
                let PreparedSlice::Intra(start) = prepared else {
                    unreachable!("I picture has prepared I slice state")
                };
                decode_prepared_intra_slice(
                    unit,
                    start,
                    active.layout,
                    &active.intra_quantizer_matrix,
                    active.quantizer_scale_type,
                    active.block_coding_options,
                    !active.coding.flags.frame_pred_frame_dct(),
                    concealment_f_code,
                    active.frame.as_mut(),
                )?
                .last_macroblock_address
            }
            crate::PictureCodingType::P => {
                let reference = self
                    .anchors
                    .p_reference()
                    .expect("P picture began with a reference");
                let PreparedSlice::Predicted(start) = prepared else {
                    unreachable!("P picture has prepared P slice state")
                };
                decode_prepared_progressive_p_slice(
                    unit,
                    slice,
                    start,
                    PredictedSliceContext {
                        layout: active.layout,
                        intra_matrix: &active.intra_quantizer_matrix,
                        non_intra_matrix: &active.non_intra_quantizer_matrix,
                        scale_type: active.quantizer_scale_type,
                        options: active.block_coding_options,
                        coding: active.coding,
                    },
                    active.frame.as_mut(),
                    reference.as_ref(),
                )?
                .last_macroblock_address
            }
            crate::PictureCodingType::B => {
                let references = self
                    .anchors
                    .b_references()
                    .expect("B picture began with a future anchor");
                let PreparedSlice::Predicted(start) = prepared else {
                    unreachable!("B picture has prepared predicted slice state")
                };
                decode_prepared_progressive_b_slice(
                    unit,
                    slice,
                    start,
                    BidirectionalSliceContext {
                        layout: active.layout,
                        intra_matrix: &active.intra_quantizer_matrix,
                        non_intra_matrix: &active.non_intra_quantizer_matrix,
                        scale_type: active.quantizer_scale_type,
                        options: active.block_coding_options,
                        coding: active.coding,
                    },
                    active.frame.as_mut(),
                    BidirectionalReferences {
                        forward: references.past.map(AsRef::as_ref),
                        backward: references.future.as_ref(),
                    },
                )?
                .last_macroblock_address
            }
        };
        active.next_uncovered_address = last_address.saturating_add(1);
        active.slice_count = active.slice_count.saturating_add(1);
        Ok(())
    }

    fn complete_picture(
        &mut self,
        boundary: StreamPosition,
        emit: &mut impl FnMut(VideoEvent<Store::SharedFrame>),
    ) -> Result<(), StreamingDecodeError<Store::Error>> {
        let active = self
            .active_picture
            .take()
            .expect("a decoded slice belongs to an active picture");
        let macroblock_count = (active.layout.coded_width / 16) * (active.layout.coded_height / 16);
        if active.next_uncovered_address != macroblock_count {
            return Err(coverage_error(
                boundary,
                MalformedKind::MissingMacroblocks {
                    first_address: active.next_uncovered_address,
                    count: macroblock_count - active.next_uncovered_address,
                },
            ));
        }

        let frame = self.frame_store.freeze(active.frame);
        let picture = DecodedPicture {
            picture: active.picture,
            coding: active.coding,
            layout: active.layout,
            frame,
            slice_count: active.slice_count,
            presentation: active.presentation,
        };
        let position = StreamPosition::from_relative_bits(picture.picture.position.byte_offset, 10);
        self.anchors
            .complete_picture(picture, emit)
            .map_err(|error| complete_picture_error(error, position))?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingFormat {
    format: VideoFormat,
    low_delay: bool,
}

#[derive(Clone, Copy, Debug)]
enum PreparedSlice {
    Intra(crate::IntraSliceStart),
    Predicted(crate::p_slice::PredictedSliceStart),
}

impl PreparedSlice {
    const fn position_and_address(self) -> (StreamPosition, u16) {
        match self {
            Self::Intra(start) => (start.macroblock.position, start.macroblock.address),
            Self::Predicted(start) => (start.position, start.address),
        }
    }
}

#[derive(Debug)]
struct ActivePicture<Frame> {
    sequence: SequenceParameters,
    picture: PictureHeader,
    coding: PictureCodingExtension,
    layout: FrameLayout,
    intra_quantizer_matrix: IntraQuantizerMatrix,
    non_intra_quantizer_matrix: crate::NonIntraQuantizerMatrix,
    quantizer_scale_type: QuantizerScaleType,
    block_coding_options: PictureBlockCodingOptions,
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

fn reference_error<AllocationError>(
    _error: ReferenceError,
    position: StreamPosition,
) -> StreamingDecodeError<AllocationError> {
    StreamingDecodeError::ReferenceUnavailable { position }
}

fn complete_picture_error<AllocationError>(
    error: CompletePictureError,
    reference_position: StreamPosition,
) -> StreamingDecodeError<AllocationError> {
    match error {
        CompletePictureError::Reference(error) => reference_error(error, reference_position),
        CompletePictureError::Cadence(error) => cadence_error(error),
    }
}

fn cadence_error<AllocationError>(error: CadenceError) -> StreamingDecodeError<AllocationError> {
    StreamingDecodeError::Stream(
        MalformedError {
            position: error.position,
            context: SyntaxContext::PictureSubset,
            kind: MalformedKind::ExpectedValue {
                field: crate::SyntaxField::TopFieldFirst,
                expected: parity_value(error.expected),
                actual: parity_value(error.actual),
            },
        }
        .into(),
    )
}

const fn parity_value(parity: crate::FieldParity) -> u32 {
    match parity {
        crate::FieldParity::Top => 1,
        crate::FieldParity::Bottom => 0,
    }
}
