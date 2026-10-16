//! Field-picture P/B macroblock reconstruction for field-based, 16x8, and
//! dual-prime prediction from ITU-T H.262 (02/2000), clauses 6.2.5, 7.6.1,
//! 7.6.2.1, 7.6.3.5, 7.6.3.6, 7.6.6, 7.6.7.3, and 7.6.7.4.

use crate::{
    BitReader, DecodeError, DecodeProfiler, FieldParity, FrameLayout, InverseDctKernel,
    InverseQuantizationKernel, MalformedError, MalformedKind, MotionCompensationKernel,
    PictureBlockCodingOptions, PictureCodingExtension, PictureStructure, QuantizerScaleType,
    SliceHeader, SpatialBlock, StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField,
    b_slice::{
        B_MODE_LOOKUP, BMacroblockKind, BidirectionalReferences, FramePredictionMode,
        required_f_code, uses_direction,
    },
    dc::intra_dc_predictor_reset_value,
    intra_macroblock::{IntraMacroblockContext, decode_and_reconstruct_intra_macroblock_profiled},
    macroblock::{
        address_range_error, read_address_increment, read_vlc_lookup, skip_to_macroblock,
    },
    motion::{
        FieldPictureMotionSyntax, FieldPictureMotionVectors, MotionDirection, MotionVector,
        PmvState, SelectedFieldMotion, consume_field_concealment_motion_vector,
        consume_field_dual_prime_motion, consume_field_picture_motion,
    },
    p_slice::{CODED_BLOCK_PATTERN_LOOKUP, PREDICTED_MODE_LOOKUP},
    predicted_slice::{
        DecodedPredictedSlice, PredictedSliceDecodeError, PredictedSliceStart, reader_at,
        required_forward_f_code,
    },
    reconstruction::{
        FieldPictureDirection, FieldPictureMotion, FieldPicturePrediction, FieldPictureReference,
        FramePredictionReconstructionError, LumaDctType, reconstruct_field_picture_macroblock,
        validate_frame_len,
    },
    sequence::read_u8,
};

#[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
use crate::decode_non_intra_block;
#[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
use crate::{
    InverseQuantizedNonIntraBlock, NonIntraBlock, NonIntraQuantizerMatrix,
    block::{
        decode_quantized_default_matrix_non_intra_block_into_from_reader,
        decode_quantized_non_intra_block_into_from_reader,
    },
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct FieldPredictedSliceContext<'a> {
    pub layout: FrameLayout,
    pub intra_matrix: &'a crate::IntraQuantizerMatrix,
    pub non_intra_matrix: &'a crate::NonIntraQuantizerMatrix,
    pub scale_type: QuantizerScaleType,
    pub options: PictureBlockCodingOptions,
    pub coding: PictureCodingExtension,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PFieldReferences<'a> {
    pub previous: Option<&'a [u8]>,
    pub current_first: Option<FieldParity>,
    pub intra_first_pair: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FieldMotionType {
    Field,
    SixteenByEight,
    DualPrime,
}

pub(crate) fn parse_field_predicted_slice_start(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    layout: FrameLayout,
) -> Result<PredictedSliceStart, DecodeError> {
    let width = layout.coded_width / 16;
    let height = layout.coded_height / 32;
    if slice.macroblock_row >= height {
        return Err(address_range_error(
            slice.position,
            0,
            u32::from(height.saturating_sub(1)),
            u32::from(slice.macroblock_row),
            SyntaxField::MacroblockAddress,
        ));
    }
    let base_offset = unit.start_code.payload_offset;
    let mut reader = BitReader::new(unit.payload);
    skip_to_macroblock(&mut reader, slice.macroblock_bit_offset, base_offset)?;
    let position = StreamPosition::from_relative_bits(base_offset, reader.position());
    let increment = read_address_increment(&mut reader, base_offset, width)?;
    let row_start = u32::from(slice.macroblock_row) * u32::from(width);
    let row_end = row_start + u32::from(width) - 1;
    let address = row_start + u32::from(increment) - 1;
    if address > row_end {
        return Err(address_range_error(
            position,
            row_start,
            row_end,
            address,
            SyntaxField::MacroblockAddress,
        ));
    }
    Ok(PredictedSliceStart {
        position,
        address: u16::try_from(address).expect("validated field macroblock address fits u16"),
        next_bit_offset: reader.position(),
    })
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) fn decode_prepared_p_field_slice<
    Profiler: DecodeProfiler,
    Quantizer: InverseQuantizationKernel,
    Idct: InverseDctKernel,
    Motion: MotionCompensationKernel,
>(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    start: PredictedSliceStart,
    context: FieldPredictedSliceContext<'_>,
    frame: &mut [u8],
    references: PFieldReferences<'_>,
    profiler: &mut Profiler,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
    motion_kernel: &mut Motion,
) -> Result<DecodedPredictedSlice, PredictedSliceDecodeError> {
    validate_frame_len(context.layout, frame.len())?;
    let base_offset = unit.start_code.payload_offset;
    let width = context.layout.coded_width / 16;
    let row_start = u32::from(slice.macroblock_row) * u32::from(width);
    let row_end = row_start + u32::from(width) - 1;
    let destination = field_parity(context.coding.picture_structure);
    let mut reader = reader_at(unit, start.next_bit_offset)?;
    let first_address = start.address;
    let mut address = first_address;
    let mut quantizer_scale_code = slice.quantizer_scale_code;
    let reset = intra_dc_predictor_reset_value(context.options.dc_precision);
    let mut dc_predictors = [reset; 3];
    let mut pmv = PmvState::default();
    let mut count = 0_u16;
    let mut dual_prime_count = 0_u16;
    let zero_residuals = [SpatialBlock { samples: [0; 64] }; 6];

    loop {
        let mode_position = StreamPosition::from_relative_bits(base_offset, reader.position());
        let mode = read_vlc_lookup(
            &mut reader,
            base_offset,
            SyntaxField::MacroblockType,
            &PREDICTED_MODE_LOOKUP,
        )?;
        validate_intra_slice_mode(slice, mode.intra, mode_position)?;
        if references.intra_first_pair && !mode.intra && !mode.forward {
            return Err(
                expected_macroblock_mode(mode_position, SyntaxField::MacroblockType).into(),
            );
        }
        let motion_type_position =
            StreamPosition::from_relative_bits(base_offset, reader.position());
        let motion_type = if mode.forward {
            Some(read_field_motion_type(&mut reader, base_offset)?)
        } else {
            None
        };
        let mut draft_scale = quantizer_scale_code;
        if mode.quantizer {
            draft_scale = read_quantizer_scale(&mut reader, base_offset)?;
        }
        let mut draft_pmv = pmv;
        let mut draft_dc = dc_predictors;
        if mode.intra {
            if context.coding.flags.concealment_motion_vectors() {
                let f_code = required_forward_f_code(
                    context.coding,
                    StreamPosition::from_relative_bits(base_offset, reader.position()),
                )?;
                let next = consume_field_concealment_motion_vector(
                    unit,
                    reader.position(),
                    f_code,
                    &mut draft_pmv,
                )?;
                reader = reader_at(unit, next)?;
            } else {
                draft_pmv.reset();
            }
            let next = decode_and_reconstruct_intra_macroblock_profiled(
                IntraMacroblockContext {
                    layout: context.layout,
                    matrix: context.intra_matrix,
                    quantizer_scale_code: draft_scale,
                    scale_type: context.scale_type,
                    options: context.options,
                    picture_structure: context.coding.picture_structure,
                },
                unit,
                reader.position(),
                address,
                &mut draft_dc,
                frame,
                LumaDctType::Frame,
                profiler,
                quantizer,
                idct,
            )?;
            reader = reader_at(unit, next)?;
        } else {
            draft_dc = [reset; 3];
            let prediction = if mode.forward {
                let f_code = required_forward_f_code(
                    context.coding,
                    StreamPosition::from_relative_bits(base_offset, reader.position()),
                )?;
                match motion_type.expect("forward macroblock parsed a motion type") {
                    FieldMotionType::Field | FieldMotionType::SixteenByEight => {
                        let (motion, next) = consume_field_picture_motion(
                            unit,
                            reader.position(),
                            MotionDirection::Forward,
                            f_code,
                            motion_type == Some(FieldMotionType::SixteenByEight),
                            &mut draft_pmv,
                        )?;
                        reader = reader_at(unit, next)?;
                        FieldPicturePrediction::Forward(resolve_p_motion(
                            motion,
                            destination,
                            references,
                        )?)
                    }
                    FieldMotionType::DualPrime => {
                        if references.intra_first_pair {
                            return Err(forbidden_motion_type(motion_type_position, 3).into());
                        }
                        let Some(previous) = references.previous else {
                            return Err(PredictedSliceDecodeError::ForwardReferenceUnavailable {
                                position: motion_type_position,
                            });
                        };
                        let (motion, next) = consume_field_dual_prime_motion(
                            unit,
                            reader.position(),
                            f_code,
                            destination,
                            &mut draft_pmv,
                        )?;
                        reader = reader_at(unit, next)?;
                        let opposite_reference =
                            if references.current_first == Some(opposite(destination)) {
                                FieldPictureReference::CurrentFirstField
                            } else {
                                FieldPictureReference::External(previous)
                            };
                        dual_prime_count = dual_prime_count.saturating_add(1);
                        FieldPicturePrediction::DualPrime {
                            same: FieldPictureDirection::Field(FieldPictureMotion {
                                reference: FieldPictureReference::External(previous),
                                source: destination,
                                vector: motion.same,
                            }),
                            opposite: FieldPictureDirection::Field(FieldPictureMotion {
                                reference: opposite_reference,
                                source: opposite(destination),
                                vector: motion.opposite,
                            }),
                        }
                    }
                }
            } else {
                draft_pmv.reset();
                let Some(previous) = references.previous else {
                    return Err(PredictedSliceDecodeError::ForwardReferenceUnavailable {
                        position: mode_position,
                    });
                };
                FieldPicturePrediction::Forward(FieldPictureDirection::Field(FieldPictureMotion {
                    reference: FieldPictureReference::External(previous),
                    source: destination,
                    vector: MotionVector::default(),
                }))
            };
            let residuals = decode_residuals(
                unit,
                &mut reader,
                mode.pattern,
                draft_scale,
                &context,
                quantizer,
                idct,
            )?;
            reconstruct_field_picture_macroblock(
                context.layout,
                frame,
                destination,
                prediction,
                address,
                &residuals,
                motion_kernel,
            )
            .map_err(|error| map_prediction_error(error, mode_position))?;
        }
        quantizer_scale_code = draft_scale;
        pmv = draft_pmv;
        dc_predictors = draft_dc;
        count = count.saturating_add(1);
        if crate::slice_data::slice_ends_after(unit, reader.position())? {
            return Ok(DecodedPredictedSlice {
                first_macroblock_address: first_address,
                last_macroblock_address: address,
                macroblock_count: count,
                quantizer_scale_code,
                next_bit_offset: reader.position(),
                dual_prime_macroblock_count: dual_prime_count,
            });
        }

        let increment_position = StreamPosition::from_relative_bits(base_offset, reader.position());
        let increment = read_address_increment(&mut reader, base_offset, width)?;
        let target = u32::from(address) + u32::from(increment);
        if target > row_end {
            return Err(address_range_error(
                increment_position,
                row_start,
                row_end,
                target,
                SyntaxField::MacroblockAddress,
            )
            .into());
        }
        if increment > 1 {
            if references.intra_first_pair {
                return Err(expected_increment(increment_position, increment).into());
            }
            let Some(previous) = references.previous else {
                return Err(PredictedSliceDecodeError::ForwardReferenceUnavailable {
                    position: increment_position,
                });
            };
            for skipped in (u32::from(address) + 1)..target {
                reconstruct_field_picture_macroblock(
                    context.layout,
                    frame,
                    destination,
                    FieldPicturePrediction::Forward(FieldPictureDirection::Field(
                        FieldPictureMotion {
                            reference: FieldPictureReference::External(previous),
                            source: destination,
                            vector: MotionVector::default(),
                        },
                    )),
                    u16::try_from(skipped).expect("field row address fits u16"),
                    &zero_residuals,
                    motion_kernel,
                )
                .map_err(|error| map_prediction_error(error, increment_position))?;
                count = count.saturating_add(1);
            }
            dc_predictors = [reset; 3];
            pmv.reset();
        }
        address = u16::try_from(target).expect("field row address fits u16");
    }
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) fn decode_prepared_b_field_slice<
    Profiler: DecodeProfiler,
    Quantizer: InverseQuantizationKernel,
    Idct: InverseDctKernel,
    Motion: MotionCompensationKernel,
>(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    start: PredictedSliceStart,
    context: FieldPredictedSliceContext<'_>,
    frame: &mut [u8],
    references: BidirectionalReferences<'_>,
    profiler: &mut Profiler,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
    motion_kernel: &mut Motion,
) -> Result<DecodedPredictedSlice, PredictedSliceDecodeError> {
    validate_frame_len(context.layout, frame.len())?;
    let base_offset = unit.start_code.payload_offset;
    let width = context.layout.coded_width / 16;
    let row_start = u32::from(slice.macroblock_row) * u32::from(width);
    let row_end = row_start + u32::from(width) - 1;
    let destination = field_parity(context.coding.picture_structure);
    let mut reader = reader_at(unit, start.next_bit_offset)?;
    let first_address = start.address;
    let mut address = first_address;
    let mut quantizer_scale_code = slice.quantizer_scale_code;
    let reset = intra_dc_predictor_reset_value(context.options.dc_precision);
    let mut dc_predictors = [reset; 3];
    let mut pmv = PmvState::default();
    let mut count = 0_u16;
    let zero_residuals = [SpatialBlock { samples: [0; 64] }; 6];

    loop {
        let mode_position = StreamPosition::from_relative_bits(base_offset, reader.position());
        let mode = read_vlc_lookup(
            &mut reader,
            base_offset,
            SyntaxField::MacroblockType,
            &B_MODE_LOOKUP,
        )?;
        validate_intra_slice_mode(
            slice,
            matches!(mode.kind, BMacroblockKind::Intra),
            mode_position,
        )?;
        if let BMacroblockKind::Inter { prediction, .. } = mode.kind
            && uses_direction(prediction, MotionDirection::Forward)
            && references.forward.is_none()
        {
            return Err(PredictedSliceDecodeError::ForwardReferenceUnavailable {
                position: mode_position,
            });
        }
        let motion_type_position =
            StreamPosition::from_relative_bits(base_offset, reader.position());
        let motion_type = matches!(mode.kind, BMacroblockKind::Inter { .. })
            .then(|| read_field_motion_type(&mut reader, base_offset))
            .transpose()?;
        if motion_type == Some(FieldMotionType::DualPrime) {
            return Err(forbidden_motion_type(motion_type_position, 3).into());
        }
        let mut draft_scale = quantizer_scale_code;
        if mode.quantizer {
            draft_scale = read_quantizer_scale(&mut reader, base_offset)?;
        }
        let mut draft_pmv = pmv;
        let mut draft_dc = dc_predictors;
        let next_prediction = match mode.kind {
            BMacroblockKind::Intra => {
                if context.coding.flags.concealment_motion_vectors() {
                    let f_code = required_f_code(context.coding, MotionDirection::Forward)?;
                    let next = consume_field_concealment_motion_vector(
                        unit,
                        reader.position(),
                        f_code,
                        &mut draft_pmv,
                    )?;
                    reader = reader_at(unit, next)?;
                } else {
                    draft_pmv.reset();
                }
                let next = decode_and_reconstruct_intra_macroblock_profiled(
                    IntraMacroblockContext {
                        layout: context.layout,
                        matrix: context.intra_matrix,
                        quantizer_scale_code: draft_scale,
                        scale_type: context.scale_type,
                        options: context.options,
                        picture_structure: context.coding.picture_structure,
                    },
                    unit,
                    reader.position(),
                    address,
                    &mut draft_dc,
                    frame,
                    LumaDctType::Frame,
                    profiler,
                    quantizer,
                    idct,
                )?;
                reader = reader_at(unit, next)?;
                None
            }
            BMacroblockKind::Inter {
                prediction,
                pattern,
            } => {
                draft_dc = [reset; 3];
                let sixteen = motion_type == Some(FieldMotionType::SixteenByEight);
                let forward = if uses_direction(prediction, MotionDirection::Forward) {
                    let f_code = required_f_code(context.coding, MotionDirection::Forward)?;
                    let (motion, next) = consume_field_picture_motion(
                        unit,
                        reader.position(),
                        MotionDirection::Forward,
                        f_code,
                        sixteen,
                        &mut draft_pmv,
                    )?;
                    reader = reader_at(unit, next)?;
                    Some(resolve_external_motion(
                        motion,
                        references.forward.expect("availability checked at mode"),
                    ))
                } else {
                    None
                };
                let backward = if uses_direction(prediction, MotionDirection::Backward) {
                    let f_code = required_f_code(context.coding, MotionDirection::Backward)?;
                    let (motion, next) = consume_field_picture_motion(
                        unit,
                        reader.position(),
                        MotionDirection::Backward,
                        f_code,
                        sixteen,
                        &mut draft_pmv,
                    )?;
                    reader = reader_at(unit, next)?;
                    Some(resolve_external_motion(motion, references.backward))
                } else {
                    None
                };
                let prediction = make_b_prediction(prediction, forward, backward);
                let residuals = decode_residuals(
                    unit,
                    &mut reader,
                    pattern,
                    draft_scale,
                    &context,
                    quantizer,
                    idct,
                )?;
                reconstruct_field_picture_macroblock(
                    context.layout,
                    frame,
                    destination,
                    prediction,
                    address,
                    &residuals,
                    motion_kernel,
                )
                .map_err(|error| map_prediction_error(error, mode_position))?;
                Some(prediction)
            }
        };
        quantizer_scale_code = draft_scale;
        pmv = draft_pmv;
        dc_predictors = draft_dc;
        count = count.saturating_add(1);
        if crate::slice_data::slice_ends_after(unit, reader.position())? {
            return Ok(DecodedPredictedSlice {
                first_macroblock_address: first_address,
                last_macroblock_address: address,
                macroblock_count: count,
                quantizer_scale_code,
                next_bit_offset: reader.position(),
                dual_prime_macroblock_count: 0,
            });
        }
        let increment_position = StreamPosition::from_relative_bits(base_offset, reader.position());
        let increment = read_address_increment(&mut reader, base_offset, width)?;
        let target = u32::from(address) + u32::from(increment);
        if target > row_end {
            return Err(address_range_error(
                increment_position,
                row_start,
                row_end,
                target,
                SyntaxField::MacroblockAddress,
            )
            .into());
        }
        if increment > 1 {
            let Some(prediction) = next_prediction else {
                return Err(expected_increment(increment_position, increment).into());
            };
            for skipped in (u32::from(address) + 1)..target {
                reconstruct_field_picture_macroblock(
                    context.layout,
                    frame,
                    destination,
                    prediction,
                    u16::try_from(skipped).expect("field row address fits u16"),
                    &zero_residuals,
                    motion_kernel,
                )
                .map_err(|error| map_prediction_error(error, increment_position))?;
                count = count.saturating_add(1);
            }
            dc_predictors = [reset; 3];
        }
        address = u16::try_from(target).expect("field row address fits u16");
    }
}

fn read_field_motion_type(
    reader: &mut BitReader<'_>,
    base_offset: u64,
) -> Result<FieldMotionType, DecodeError> {
    let position = StreamPosition::from_relative_bits(base_offset, reader.position());
    let value = read_u8(reader, 2, base_offset, SyntaxContext::Macroblock)?;
    match value {
        1 => Ok(FieldMotionType::Field),
        2 => Ok(FieldMotionType::SixteenByEight),
        3 => Ok(FieldMotionType::DualPrime),
        _ => Err(MalformedError {
            position,
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::MotionType,
                value: 0,
            },
        }
        .into()),
    }
}

fn forbidden_motion_type(position: StreamPosition, value: u32) -> DecodeError {
    MalformedError {
        position,
        context: SyntaxContext::Macroblock,
        kind: MalformedKind::ForbiddenValue {
            field: SyntaxField::MotionType,
            value,
        },
    }
    .into()
}

fn resolve_p_motion(
    syntax: FieldPictureMotionSyntax,
    destination: FieldParity,
    references: PFieldReferences<'_>,
) -> Result<FieldPictureDirection<'_>, PredictedSliceDecodeError> {
    match syntax.vectors {
        FieldPictureMotionVectors::Field(motion) => {
            Ok(FieldPictureDirection::Field(resolve_p_vector(
                motion,
                syntax.selector_positions[0],
                destination,
                references,
            )?))
        }
        FieldPictureMotionVectors::SixteenByEight(motions) => {
            Ok(FieldPictureDirection::SixteenByEight([
                resolve_p_vector(
                    motions[0],
                    syntax.selector_positions[0],
                    destination,
                    references,
                )?,
                resolve_p_vector(
                    motions[1],
                    syntax.selector_positions[1],
                    destination,
                    references,
                )?,
            ]))
        }
    }
}

fn resolve_p_vector(
    motion: SelectedFieldMotion,
    position: StreamPosition,
    destination: FieldParity,
    references: PFieldReferences<'_>,
) -> Result<FieldPictureMotion<'_>, PredictedSliceDecodeError> {
    let reference = if references.current_first == Some(motion.field) {
        FieldPictureReference::CurrentFirstField
    } else if let Some(previous) = references.previous {
        FieldPictureReference::External(previous)
    } else {
        return Err(PredictedSliceDecodeError::ForwardReferenceUnavailable { position });
    };
    if references.intra_first_pair && motion.field == destination {
        return Err(PredictedSliceDecodeError::Syntax(
            MalformedError {
                position,
                context: SyntaxContext::MotionVector,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::FieldSelect,
                    expected: parity_value(opposite(destination)),
                    actual: parity_value(destination),
                },
            }
            .into(),
        ));
    }
    Ok(FieldPictureMotion {
        reference,
        source: motion.field,
        vector: motion.vector,
    })
}

fn resolve_external_motion(
    syntax: FieldPictureMotionSyntax,
    reference: &[u8],
) -> FieldPictureDirection<'_> {
    let convert = |motion: SelectedFieldMotion| FieldPictureMotion {
        reference: FieldPictureReference::External(reference),
        source: motion.field,
        vector: motion.vector,
    };
    match syntax.vectors {
        FieldPictureMotionVectors::Field(motion) => FieldPictureDirection::Field(convert(motion)),
        FieldPictureMotionVectors::SixteenByEight(motions) => {
            FieldPictureDirection::SixteenByEight([convert(motions[0]), convert(motions[1])])
        }
    }
}

fn make_b_prediction<'a>(
    mode: FramePredictionMode,
    forward: Option<FieldPictureDirection<'a>>,
    backward: Option<FieldPictureDirection<'a>>,
) -> FieldPicturePrediction<'a> {
    match mode {
        FramePredictionMode::Forward => {
            FieldPicturePrediction::Forward(forward.expect("forward mode parsed a vector"))
        }
        FramePredictionMode::Backward => {
            FieldPicturePrediction::Backward(backward.expect("backward mode parsed a vector"))
        }
        FramePredictionMode::Bidirectional => FieldPicturePrediction::Bidirectional {
            forward: forward.expect("bidirectional mode parsed forward vectors"),
            backward: backward.expect("bidirectional mode parsed backward vectors"),
        },
    }
}

fn decode_residuals<'a, Quantizer: InverseQuantizationKernel, Idct: InverseDctKernel>(
    unit: StartCodeUnit<'a>,
    reader: &mut BitReader<'a>,
    pattern_present: bool,
    quantizer_scale_code: u8,
    context: &FieldPredictedSliceContext<'_>,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
) -> Result<[SpatialBlock; 6], PredictedSliceDecodeError> {
    let pattern = if pattern_present {
        read_vlc_lookup(
            reader,
            unit.start_code.payload_offset,
            SyntaxField::CodedBlockPattern,
            &CODED_BLOCK_PATTERN_LOOKUP,
        )?
    } else {
        0
    };
    #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
    let default_matrix = *context.non_intra_matrix == NonIntraQuantizerMatrix::DEFAULT;
    #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
    let _ = quantizer;
    let mut residuals = [SpatialBlock { samples: [0; 64] }; 6];
    for (index, residual) in residuals.iter_mut().enumerate() {
        if pattern & (1 << (5 - index)) != 0 {
            // Use the frame-slice fused path on P4. Keep the scalar path as
            // the reference and preserve the existing six-block scratch.
            #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
            let coefficients = {
                let mut block = NonIntraBlock::empty();
                let scale = context.scale_type.resolve(quantizer_scale_code)?;
                if default_matrix && context.scale_type == QuantizerScaleType::Linear {
                    decode_quantized_non_intra_block_into_from_reader::<true>(
                        reader,
                        context.options.scan,
                        unit.start_code.payload_offset,
                        &mut block,
                        scale,
                        quantizer_scale_code,
                        context.non_intra_matrix.raster_order(),
                    )?;
                } else if default_matrix {
                    decode_quantized_default_matrix_non_intra_block_into_from_reader(
                        reader,
                        context.options.scan,
                        unit.start_code.payload_offset,
                        &mut block,
                        scale,
                    )?;
                } else {
                    decode_quantized_non_intra_block_into_from_reader::<false>(
                        reader,
                        context.options.scan,
                        unit.start_code.payload_offset,
                        &mut block,
                        scale,
                        quantizer_scale_code,
                        context.non_intra_matrix.raster_order(),
                    )?;
                }
                InverseQuantizedNonIntraBlock {
                    coefficients: block.coefficients,
                }
            };
            #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
            let coefficients = {
                let block = decode_non_intra_block(unit, reader.position(), context.options.scan)?;
                *reader = reader_at(unit, block.next_bit_offset)?;
                quantizer.inverse_quantize_non_intra(
                    &block,
                    quantizer_scale_code,
                    context.non_intra_matrix,
                    context.scale_type,
                )?
            };
            *residual = idct.transform_non_intra(&coefficients);
        }
    }
    Ok(residuals)
}

fn read_quantizer_scale(reader: &mut BitReader<'_>, base_offset: u64) -> Result<u8, DecodeError> {
    let position = reader.position();
    let value = read_u8(reader, 5, base_offset, SyntaxContext::Macroblock)?;
    if value == 0 {
        return Err(MalformedError {
            position: StreamPosition::from_relative_bits(base_offset, position),
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::ZeroValue {
                field: SyntaxField::QuantizerScaleCode,
            },
        }
        .into());
    }
    Ok(value)
}

fn validate_intra_slice_mode(
    slice: SliceHeader,
    intra: bool,
    position: StreamPosition,
) -> Result<(), DecodeError> {
    if slice.intra_slice && !intra {
        return Err(expected_macroblock_mode(
            position,
            SyntaxField::MacroblockType,
        ));
    }
    Ok(())
}

fn expected_macroblock_mode(position: StreamPosition, field: SyntaxField) -> DecodeError {
    MalformedError {
        position,
        context: SyntaxContext::Macroblock,
        kind: MalformedKind::ExpectedValue {
            field,
            expected: 1,
            actual: 0,
        },
    }
    .into()
}

fn expected_increment(position: StreamPosition, increment: u16) -> DecodeError {
    MalformedError {
        position,
        context: SyntaxContext::Macroblock,
        kind: MalformedKind::ExpectedValue {
            field: SyntaxField::MacroblockAddressIncrement,
            expected: 1,
            actual: u32::from(increment),
        },
    }
    .into()
}

fn map_prediction_error(
    error: FramePredictionReconstructionError,
    position: StreamPosition,
) -> PredictedSliceDecodeError {
    PredictedSliceDecodeError::InterReconstruction {
        position,
        error: error.error,
    }
}

const fn field_parity(structure: PictureStructure) -> FieldParity {
    match structure {
        PictureStructure::TopField => FieldParity::Top,
        PictureStructure::BottomField => FieldParity::Bottom,
        PictureStructure::Frame => unreachable!(),
    }
}

const fn opposite(parity: FieldParity) -> FieldParity {
    match parity {
        FieldParity::Top => FieldParity::Bottom,
        FieldParity::Bottom => FieldParity::Top,
    }
}

const fn parity_value(parity: FieldParity) -> u32 {
    match parity {
        FieldParity::Top => 0,
        FieldParity::Bottom => 1,
    }
}
