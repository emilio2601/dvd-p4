//! Streaming reconstruction of Main Profile 4:2:0 I/P/B frame pictures and
//! field-picture pairs from
//! ITU-T H.262 (02/2000), clauses 6.1.1.4, 6.1.2, 6.1.2.2, 6.2.3.7,
//! 6.2.3.2, 6.2.4 through 6.2.6, 6.3.11, 6.3.16 through 6.3.18,
//! 7.1 through 7.4, and Table 8-5.

use crate::{
    CodedFrameSyntax, CodedPictureInfo, CodedPictureRange, DecodeError, DecodeLimits, FrameLayout,
    FrameStore, HeaderTraceEvent, IntraQuantizerMatrix, IntraSliceDecodeError, MalformedError,
    MalformedKind, PictureBlockCodingOptions, PictureCodingExtension, PictureHeader,
    PictureStructure, PresentationInfo, QuantizerScaleType, SequenceParameters, StartCode,
    StartCodeUnit, StartCodeUnitAssembler, StreamPosition, SyntaxContext, VideoFormat,
    anchor_reorder::{
        AnchorReorder, CadenceError, CompleteFrameError, ReferenceCompatibility, ReferenceError,
    },
    b_slice::{
        BidirectionalReferences, BidirectionalSliceContext, decode_prepared_progressive_b_slice,
    },
    field_slice::{
        FieldPredictedSliceContext, PFieldReferences, decode_prepared_b_field_slice,
        decode_prepared_p_field_slice, parse_field_predicted_slice_start,
    },
    intra_slice::decode_prepared_intra_slice,
    macroblock::parse_intra_slice_start_for_picture,
    motion::FrameMotionFCode,
    output::{field_pair_presentation, frame_presentation},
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

/// One complete decoded frame with an owned immutable storage handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecodedFrame<Frame> {
    /// One frame picture or both field pictures in coded order.
    pub syntax: CodedFrameSyntax,
    /// Visible and macroblock-rounded frame layout.
    pub layout: FrameLayout,
    /// Complete immutable Y, Cb, and Cr storage handle.
    pub frame: Frame,
    /// Normative output cadence and exact duration.
    pub presentation: PresentationInfo,
}

/// Ordered decoder output independent of platform I/O and clocks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VideoEvent<Frame> {
    /// A validated sequence changed the decoded frame format.
    FormatChanged(VideoFormat),
    /// A complete decoded frame in normative presentation order.
    Frame(DecodedFrame<Frame>),
    /// The elementary sequence ended at this byte position.
    EndOfSequence(StreamPosition),
}

/// Bounded incremental decoder for the supported complete-frame I/P/B subset.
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

    /// Pushes arbitrary elementary-stream bytes and emits completed frames.
    ///
    /// A frame is emitted only after all contributing picture macroblocks have
    /// been reconstructed exactly once and the following non-slice start code
    /// has been observed.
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
    pending_frame: Option<FrameAssembler<Store::WritableFrame>>,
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
            pending_frame: None,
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
            | HeaderTraceEvent::PictureDisplayExtension(_)
            | HeaderTraceEvent::CopyrightExtension(_)
            | HeaderTraceEvent::OpaquePictureExtension { .. }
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
        if picture.coding_type == crate::PictureCodingType::B && self.anchors.dual_prime_blocks_b()
        {
            return Err(StreamingDecodeError::Stream(
                MalformedError {
                    position: reference_position,
                    context: SyntaxContext::PictureSubset,
                    kind: MalformedKind::ForbiddenValue {
                        field: crate::SyntaxField::PictureCodingType,
                        value: 3,
                    },
                }
                .into(),
            ));
        }
        let layout = FrameLayout::for_sequence(sequence, self.limits)?;
        let (frame, first_field, used_dual_prime) =
            if let Some(assembler) = self.pending_frame.take() {
                debug_assert_ne!(coding.picture_structure, PictureStructure::Frame);
                debug_assert_eq!(assembler.layout, layout);
                (
                    assembler.frame,
                    Some(assembler.first_field),
                    assembler.used_dual_prime,
                )
            } else {
                if coding.picture_structure == PictureStructure::Frame {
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
                } else if picture.coding_type == crate::PictureCodingType::B {
                    self.anchors
                        .b_references()
                        .map_err(|error| reference_error(error, reference_position))?;
                }
                let frame = self.frame_store.allocate(layout).map_err(|error| {
                    StreamingDecodeError::Allocation {
                        position: coding.position,
                        error,
                    }
                })?;
                (frame, None, false)
            };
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
            first_field,
            used_dual_prime,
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
                    active.coding.picture_structure,
                    active.coding.picture_structure == PictureStructure::Frame
                        && !active.coding.flags.frame_pred_frame_dct(),
                )?;
                PreparedSlice::Intra(start)
            }
            crate::PictureCodingType::P | crate::PictureCodingType::B => PreparedSlice::Predicted(
                if active.coding.picture_structure == PictureStructure::Frame {
                    parse_predicted_slice_start(unit, slice, active.layout)?
                } else {
                    parse_field_predicted_slice_start(unit, slice, active.layout)?
                },
            ),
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
                    active.coding.picture_structure == PictureStructure::Frame
                        && !active.coding.flags.frame_pred_frame_dct(),
                    active.coding.picture_structure,
                    concealment_f_code,
                    active.frame.as_mut(),
                )?
                .last_macroblock_address
            }
            crate::PictureCodingType::P => {
                let PreparedSlice::Predicted(start) = prepared else {
                    unreachable!("P picture has prepared P slice state")
                };
                if active.coding.picture_structure == PictureStructure::Frame {
                    let reference = self
                        .anchors
                        .p_reference()
                        .expect("P frame picture began with a reference");
                    let decoded = decode_prepared_progressive_p_slice(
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
                    )?;
                    active.used_dual_prime |= decoded.dual_prime_macroblock_count != 0;
                    decoded.last_macroblock_address
                } else {
                    let previous = self.anchors.optional_p_reference().map(AsRef::as_ref);
                    let current_first = active
                        .first_field
                        .and_then(|first| first.coding.picture_structure.field_parity());
                    let intra_first_pair = active.first_field.is_some_and(|first| {
                        first.header.coding_type == crate::PictureCodingType::I
                    });
                    let decoded = decode_prepared_p_field_slice(
                        unit,
                        slice,
                        start,
                        FieldPredictedSliceContext {
                            layout: active.layout,
                            intra_matrix: &active.intra_quantizer_matrix,
                            non_intra_matrix: &active.non_intra_quantizer_matrix,
                            scale_type: active.quantizer_scale_type,
                            options: active.block_coding_options,
                            coding: active.coding,
                        },
                        active.frame.as_mut(),
                        PFieldReferences {
                            previous,
                            current_first,
                            intra_first_pair,
                        },
                    )?;
                    active.used_dual_prime |= decoded.dual_prime_macroblock_count != 0;
                    decoded.last_macroblock_address
                }
            }
            crate::PictureCodingType::B => {
                let references = self
                    .anchors
                    .b_references()
                    .expect("B picture began with a future anchor");
                let PreparedSlice::Predicted(start) = prepared else {
                    unreachable!("B picture has prepared predicted slice state")
                };
                let references = BidirectionalReferences {
                    forward: references.past.map(AsRef::as_ref),
                    backward: references.future.as_ref(),
                };
                if active.coding.picture_structure == PictureStructure::Frame {
                    let decoded = decode_prepared_progressive_b_slice(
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
                        references,
                    )?;
                    active.used_dual_prime |= decoded.dual_prime_macroblock_count != 0;
                    decoded.last_macroblock_address
                } else {
                    let decoded = decode_prepared_b_field_slice(
                        unit,
                        slice,
                        start,
                        FieldPredictedSliceContext {
                            layout: active.layout,
                            intra_matrix: &active.intra_quantizer_matrix,
                            non_intra_matrix: &active.non_intra_quantizer_matrix,
                            scale_type: active.quantizer_scale_type,
                            options: active.block_coding_options,
                            coding: active.coding,
                        },
                        active.frame.as_mut(),
                        references,
                    )?;
                    active.used_dual_prime |= decoded.dual_prime_macroblock_count != 0;
                    decoded.last_macroblock_address
                }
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
        let macroblock_count = (active.layout.coded_width / 16)
            * match active.coding.picture_structure {
                PictureStructure::Frame => active.layout.coded_height / 16,
                PictureStructure::TopField | PictureStructure::BottomField => {
                    active.layout.coded_height / 32
                }
            };
        if active.next_uncovered_address != macroblock_count {
            return Err(coverage_error(
                boundary,
                MalformedKind::MissingMacroblocks {
                    first_address: active.next_uncovered_address,
                    count: macroblock_count - active.next_uncovered_address,
                },
            ));
        }

        let current = CodedPictureInfo {
            header: active.picture,
            coding: active.coding,
            slice_count: active.slice_count,
            source_range: CodedPictureRange {
                start: active.picture.position.byte_offset.saturating_sub(4),
                end: boundary.byte_offset,
            },
        };
        if active.coding.picture_structure != PictureStructure::Frame
            && active.first_field.is_none()
        {
            self.pending_frame = Some(FrameAssembler {
                layout: active.layout,
                frame: active.frame,
                first_field: current,
                used_dual_prime: active.used_dual_prime,
            });
            return Ok(());
        }

        let (syntax, presentation) = if let Some(first) = active.first_field {
            (
                CodedFrameSyntax::fields(first, current)
                    .expect("header state validated field-pair structure and coding types"),
                field_pair_presentation(active.sequence, first.coding.picture_structure),
            )
        } else {
            (
                CodedFrameSyntax::frame(current)
                    .expect("frame-picture completion retains frame structure"),
                active.presentation,
            )
        };
        let candidate = DecodedFrame {
            syntax,
            layout: active.layout,
            frame: active.frame,
            presentation,
        };
        let position = StreamPosition::from_relative_bits(
            candidate.syntax.first_picture().header.position.byte_offset,
            10,
        );
        self.anchors
            .preflight_complete_frame(&candidate)
            .map_err(|error| complete_frame_error(error, position))?;
        let DecodedFrame {
            syntax,
            layout,
            frame,
            presentation,
        } = candidate;
        let frame = self.frame_store.freeze(frame);
        self.anchors.complete_frame(
            DecodedFrame {
                syntax,
                layout,
                frame,
                presentation,
            },
            active.used_dual_prime,
            emit,
        );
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
    first_field: Option<CodedPictureInfo>,
    used_dual_prime: bool,
}

/// Private half-complete coded frame. The writable lease is retained rather
/// than frozen or copied between its two coded fields.
#[derive(Debug)]
struct FrameAssembler<Frame> {
    layout: FrameLayout,
    frame: Frame,
    first_field: CodedPictureInfo,
    used_dual_prime: bool,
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

fn complete_frame_error<AllocationError>(
    error: CompleteFrameError,
    reference_position: StreamPosition,
) -> StreamingDecodeError<AllocationError> {
    match error {
        CompleteFrameError::Reference(error) => reference_error(error, reference_position),
        CompleteFrameError::Cadence(error) => cadence_error(error),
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
