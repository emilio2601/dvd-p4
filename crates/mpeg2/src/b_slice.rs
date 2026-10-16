//! Frame-picture B macroblock and slice reconstruction from
//! ITU-T H.262 (02/2000), clauses 6.2.5 through 6.2.6, 7.2, 7.6.3,
//! 7.6.6.4, 7.6.7.1, 7.6.8, and Annex B Tables B.1, B.4, B.9, B.10,
//! and B.14.

use crate::{
    BitReader, DecodeError, DecodeProfileEvent, DecodeProfileStage, DecodeProfiler,
    InverseDctKernel, InverseQuantizationKernel, MalformedError, MalformedKind,
    MotionCompensationKernel, PictureBlockCodingOptions, PictureCodingExtension,
    QuantizerScaleType, SliceHeader, SpatialBlock, StartCodeUnit, StreamPosition, SyntaxContext,
    SyntaxField, VlcEntry, VlcTable,
    block::NonIntraBlock,
    dc::intra_dc_predictor_reset_value,
    intra_macroblock::{
        IntraMacroblockContext, IntraMacroblockDecodeError,
        decode_and_reconstruct_intra_macroblock_from_reader_profiled,
    },
    macroblock::{
        address_range_error, read_address_increment, read_vlc_lookup, skip_to_macroblock,
    },
    motion::{
        FrameMotionFCode, FrameMotionType, FramePictureMotion, MotionDirection, MotionVector,
        PmvState, consume_concealment_motion_vector_from_reader,
        consume_frame_picture_motion_from_reader,
    },
    predicted_slice::{
        DecodedPredictedSlice, PredictedSliceDecodeError, PredictedSliceStart,
        read_frame_motion_type, read_luma_dct_type,
    },
    reconstruction::{
        CodedResiduals, FieldBasedFramePrediction, FieldMotion, FieldPrediction, FramePrediction,
        FramePredictionReconstructionError, LumaDctType, ResidualBlocks,
        reconstruct_field_predicted_frame_macroblock_with_kernel,
        reconstruct_frame_predicted_macroblock_profiled, validate_frame_len,
    },
    sequence::{position_from, read_u8},
    vlc::VlcLookup,
};

#[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
use crate::block::decode_non_intra_block_into_from_reader;
#[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
use crate::block::{
    decode_quantized_default_matrix_non_intra_block_into_from_reader,
    decode_quantized_non_intra_block_into_from_reader,
};

/// Semantic temporal prediction selected by one Table B.4 macroblock type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FramePredictionMode {
    Forward,
    Backward,
    Bidirectional,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BMacroblockKind {
    Intra,
    Inter {
        prediction: FramePredictionMode,
        pattern: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BMacroblockMode {
    pub(crate) quantizer: bool,
    pub(crate) kind: BMacroblockKind,
}

const fn inter(quantizer: bool, prediction: FramePredictionMode, pattern: bool) -> BMacroblockMode {
    BMacroblockMode {
        quantizer,
        kind: BMacroblockKind::Inter {
            prediction,
            pattern,
        },
    }
}

const fn intra(quantizer: bool) -> BMacroblockMode {
    BMacroblockMode {
        quantizer,
        kind: BMacroblockKind::Intra,
    }
}

// H.262 (02/2000), Annex B Table B.4, independently ordered by code length.
#[allow(clippy::unreadable_literal)]
pub(crate) const B_MODES: &[VlcEntry<BMacroblockMode>] = &[
    VlcEntry::new(
        0b10,
        2,
        inter(false, FramePredictionMode::Bidirectional, false),
    ),
    VlcEntry::new(
        0b11,
        2,
        inter(false, FramePredictionMode::Bidirectional, true),
    ),
    VlcEntry::new(0b010, 3, inter(false, FramePredictionMode::Backward, false)),
    VlcEntry::new(0b011, 3, inter(false, FramePredictionMode::Backward, true)),
    VlcEntry::new(0b0010, 4, inter(false, FramePredictionMode::Forward, false)),
    VlcEntry::new(0b0011, 4, inter(false, FramePredictionMode::Forward, true)),
    VlcEntry::new(0b00011, 5, intra(false)),
    VlcEntry::new(
        0b00010,
        5,
        inter(true, FramePredictionMode::Bidirectional, true),
    ),
    VlcEntry::new(0b000011, 6, inter(true, FramePredictionMode::Forward, true)),
    VlcEntry::new(
        0b000010,
        6,
        inter(true, FramePredictionMode::Backward, true),
    ),
    VlcEntry::new(0b000001, 6, intra(true)),
];

const B_MODE_TABLE: VlcTable<'static, BMacroblockMode> = match VlcTable::new(B_MODES) {
    Ok(table) => table,
    Err(_) => panic!("Table B.4 declaration must be prefix-free"),
};

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
pub(crate) static B_MODE_LOOKUP: VlcLookup<'static, BMacroblockMode, 64> =
    match VlcLookup::new::<64>(B_MODE_TABLE, 6) {
        Some(lookup) => lookup,
        None => panic!("Table B.4 must fit its six-bit primary lookup"),
    };

// H.262 (02/2000), Annex B Table B.9, independently ordered by code length.
#[allow(clippy::unreadable_literal)]
const CODED_BLOCK_PATTERNS: &[VlcEntry<u8>] = &[
    VlcEntry::new(0b111, 3, 60),
    VlcEntry::new(0b1101, 4, 4),
    VlcEntry::new(0b1100, 4, 8),
    VlcEntry::new(0b1011, 4, 16),
    VlcEntry::new(0b1010, 4, 32),
    VlcEntry::new(0b10011, 5, 12),
    VlcEntry::new(0b10010, 5, 48),
    VlcEntry::new(0b10001, 5, 20),
    VlcEntry::new(0b10000, 5, 40),
    VlcEntry::new(0b01111, 5, 28),
    VlcEntry::new(0b01110, 5, 44),
    VlcEntry::new(0b01101, 5, 52),
    VlcEntry::new(0b01100, 5, 56),
    VlcEntry::new(0b01011, 5, 1),
    VlcEntry::new(0b01010, 5, 61),
    VlcEntry::new(0b01001, 5, 2),
    VlcEntry::new(0b01000, 5, 62),
    VlcEntry::new(0b001111, 6, 24),
    VlcEntry::new(0b001110, 6, 36),
    VlcEntry::new(0b001101, 6, 3),
    VlcEntry::new(0b001100, 6, 63),
    VlcEntry::new(0b0010111, 7, 5),
    VlcEntry::new(0b0010110, 7, 9),
    VlcEntry::new(0b0010101, 7, 17),
    VlcEntry::new(0b0010100, 7, 33),
    VlcEntry::new(0b0010011, 7, 6),
    VlcEntry::new(0b0010010, 7, 10),
    VlcEntry::new(0b0010001, 7, 18),
    VlcEntry::new(0b0010000, 7, 34),
    VlcEntry::new(0b00011111, 8, 7),
    VlcEntry::new(0b00011110, 8, 11),
    VlcEntry::new(0b00011101, 8, 19),
    VlcEntry::new(0b00011100, 8, 35),
    VlcEntry::new(0b00011011, 8, 13),
    VlcEntry::new(0b00011010, 8, 49),
    VlcEntry::new(0b00011001, 8, 21),
    VlcEntry::new(0b00011000, 8, 41),
    VlcEntry::new(0b00010111, 8, 14),
    VlcEntry::new(0b00010110, 8, 50),
    VlcEntry::new(0b00010101, 8, 22),
    VlcEntry::new(0b00010100, 8, 42),
    VlcEntry::new(0b00010011, 8, 15),
    VlcEntry::new(0b00010010, 8, 51),
    VlcEntry::new(0b00010001, 8, 23),
    VlcEntry::new(0b00010000, 8, 43),
    VlcEntry::new(0b00001111, 8, 25),
    VlcEntry::new(0b00001110, 8, 37),
    VlcEntry::new(0b00001101, 8, 26),
    VlcEntry::new(0b00001100, 8, 38),
    VlcEntry::new(0b00001011, 8, 29),
    VlcEntry::new(0b00001010, 8, 45),
    VlcEntry::new(0b00001001, 8, 53),
    VlcEntry::new(0b00001000, 8, 57),
    VlcEntry::new(0b00000111, 8, 30),
    VlcEntry::new(0b00000110, 8, 46),
    VlcEntry::new(0b00000101, 8, 54),
    VlcEntry::new(0b00000100, 8, 58),
    VlcEntry::new(0b000000111, 9, 31),
    VlcEntry::new(0b000000110, 9, 47),
    VlcEntry::new(0b000000101, 9, 55),
    VlcEntry::new(0b000000100, 9, 59),
    VlcEntry::new(0b000000011, 9, 27),
    VlcEntry::new(0b000000010, 9, 39),
];

const CODED_BLOCK_PATTERN_TABLE: VlcTable<'static, u8> = match VlcTable::new(CODED_BLOCK_PATTERNS) {
    Ok(table) => table,
    Err(_) => panic!("Table B.9 declaration must be prefix-free"),
};

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static CODED_BLOCK_PATTERN_LOOKUP: VlcLookup<'static, u8, 512> =
    match VlcLookup::new::<512>(CODED_BLOCK_PATTERN_TABLE, 9) {
        Some(lookup) => lookup,
        None => panic!("Table B.9 must fit its nine-bit primary lookup"),
    };

#[derive(Clone, Copy, Debug)]
pub(crate) struct BidirectionalSliceContext<'a> {
    pub layout: crate::FrameLayout,
    pub intra_matrix: &'a crate::IntraQuantizerMatrix,
    pub non_intra_matrix: &'a crate::NonIntraQuantizerMatrix,
    pub scale_type: QuantizerScaleType,
    pub options: PictureBlockCodingOptions,
    pub coding: PictureCodingExtension,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BidirectionalReferences<'a> {
    pub forward: Option<&'a [u8]>,
    pub backward: &'a [u8],
}

#[derive(Clone, Copy)]
struct DirectionPositions {
    forward: StreamPosition,
    backward: StreamPosition,
}

/// Decodes and reconstructs one prepared frame-picture B slice.
///
/// The slice owns independent forward/backward PMVs and the last explicit
/// inter direction needed by skipped macroblocks. The first and last
/// macroblocks remain explicit because only address gaps after a decoded
/// macroblock are expanded.
#[allow(clippy::too_many_lines)]
#[cfg(test)]
pub(crate) fn decode_prepared_progressive_b_slice(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    start: PredictedSliceStart,
    context: BidirectionalSliceContext<'_>,
    frame: &mut [u8],
    references: BidirectionalReferences<'_>,
) -> Result<DecodedPredictedSlice, PredictedSliceDecodeError> {
    decode_prepared_progressive_b_slice_profiled(
        unit,
        slice,
        start,
        context,
        frame,
        references,
        &mut crate::NoopDecodeProfiler,
        &mut crate::ScalarInverseQuantization,
        &mut crate::ScalarInverseDct,
        &mut crate::ScalarMotionCompensation,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
pub(crate) fn decode_prepared_progressive_b_slice_profiled<
    Profiler: DecodeProfiler,
    Quantizer: InverseQuantizationKernel,
    Idct: InverseDctKernel,
    MotionKernel: MotionCompensationKernel,
>(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    start: PredictedSliceStart,
    context: BidirectionalSliceContext<'_>,
    frame: &mut [u8],
    references: BidirectionalReferences<'_>,
    profiler: &mut Profiler,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
    motion_kernel: &mut MotionKernel,
) -> Result<DecodedPredictedSlice, PredictedSliceDecodeError> {
    let BidirectionalSliceContext {
        layout,
        intra_matrix,
        non_intra_matrix,
        scale_type,
        options,
        coding,
    } = context;
    let default_non_intra = *non_intra_matrix == crate::NonIntraQuantizerMatrix::DEFAULT;
    let linear_default_non_intra = scale_type == QuantizerScaleType::Linear && default_non_intra;
    validate_frame_len(layout, frame.len())?;
    let base_offset = unit.start_code.payload_offset;
    let width = layout.coded_width / 16;
    let row_start = u32::from(slice.macroblock_row) * u32::from(width);
    let row_end = row_start + u32::from(width) - 1;
    let mut reader = reader_at(unit, start.next_bit_offset)?;
    let first_address = start.address;
    let mut address = first_address;
    let mut quantizer_scale_code = slice.quantizer_scale_code;
    let reset = intra_dc_predictor_reset_value(options.dc_precision);
    let mut dc_predictors = [reset; 3];
    let mut pmv = PmvState::default();
    let mut count = 0_u16;
    let zero_residuals = [SpatialBlock { samples: [0; 64] }; 6];

    loop {
        let mode_position = StreamPosition::from_relative_bits(base_offset, reader.position());
        profiler.begin(DecodeProfileStage::PredictedMacroblockModeDecode);
        let mode = read_vlc_lookup(
            &mut reader,
            base_offset,
            SyntaxField::MacroblockType,
            &B_MODE_LOOKUP,
        );
        profiler.end(DecodeProfileStage::PredictedMacroblockModeDecode);
        let mode = mode?;
        if slice.intra_slice && !matches!(mode.kind, BMacroblockKind::Intra) {
            return Err(DecodeError::from(MalformedError {
                position: mode_position,
                context: SyntaxContext::Macroblock,
                kind: MalformedKind::ExpectedValue {
                    field: SyntaxField::MacroblockType,
                    expected: 1,
                    actual: 0,
                },
            })
            .into());
        }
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
        let motion_type = match mode.kind {
            BMacroblockKind::Inter { .. } if coding.flags.frame_pred_frame_dct() => {
                FrameMotionType::Frame
            }
            BMacroblockKind::Inter { .. } => read_frame_motion_type(&mut reader, base_offset)?,
            BMacroblockKind::Intra => FrameMotionType::Frame,
        };
        if motion_type == FrameMotionType::DualPrime {
            return Err(DecodeError::from(MalformedError {
                position: motion_type_position,
                context: SyntaxContext::Macroblock,
                kind: MalformedKind::ForbiddenValue {
                    field: SyntaxField::MotionType,
                    value: 3,
                },
            })
            .into());
        }
        let dct_type = read_luma_dct_type(
            &mut reader,
            base_offset,
            !coding.flags.frame_pred_frame_dct()
                && match mode.kind {
                    BMacroblockKind::Intra => true,
                    BMacroblockKind::Inter { pattern, .. } => pattern,
                },
        )?;

        let mut draft_quantizer_scale_code = quantizer_scale_code;
        if mode.quantizer {
            let position = reader.position();
            draft_quantizer_scale_code =
                read_u8(&mut reader, 5, base_offset, SyntaxContext::Macroblock)?;
            if draft_quantizer_scale_code == 0 {
                return Err(DecodeError::from(MalformedError {
                    position: StreamPosition::from_relative_bits(base_offset, position),
                    context: SyntaxContext::Macroblock,
                    kind: MalformedKind::ZeroValue {
                        field: SyntaxField::QuantizerScaleCode,
                    },
                })
                .into());
            }
        }

        let mut draft_pmv = pmv;
        let mut draft_dc_predictors = dc_predictors;
        let next_prediction = match mode.kind {
            BMacroblockKind::Intra => {
                profiler.event(DecodeProfileEvent::PredictedIntraMacroblock);
                if coding.flags.concealment_motion_vectors() {
                    let f_code = required_f_code(coding, MotionDirection::Forward)?;
                    profiler.begin(DecodeProfileStage::MotionVectorDecode);
                    let decoded = consume_concealment_motion_vector_from_reader(
                        &mut reader,
                        base_offset,
                        f_code,
                        &mut draft_pmv,
                    );
                    profiler.end(DecodeProfileStage::MotionVectorDecode);
                    decoded?;
                } else {
                    draft_pmv.reset();
                }
                decode_and_reconstruct_intra_macroblock_from_reader_profiled(
                    IntraMacroblockContext {
                        layout,
                        matrix: intra_matrix,
                        quantizer_scale_code: draft_quantizer_scale_code,
                        scale_type,
                        options,
                        picture_structure: crate::PictureStructure::Frame,
                    },
                    &mut reader,
                    base_offset,
                    address,
                    &mut draft_dc_predictors,
                    frame,
                    dct_type,
                    profiler,
                    quantizer,
                    idct,
                )
                .map_err(map_intra_error)?;
                None
            }
            BMacroblockKind::Inter {
                prediction,
                pattern,
            } => {
                profiler.event(DecodeProfileEvent::PredictedInterMacroblock);
                draft_dc_predictors = [reset; 3];
                let mut motions = DirectionMotions::default();
                let mut positions = DirectionPositions {
                    forward: mode_position,
                    backward: mode_position,
                };
                if uses_direction(prediction, MotionDirection::Forward) {
                    positions.forward =
                        StreamPosition::from_relative_bits(base_offset, reader.position());
                    let f_code = required_f_code(coding, MotionDirection::Forward)?;
                    profiler.begin(DecodeProfileStage::MotionVectorDecode);
                    let decoded = consume_frame_picture_motion_from_reader(
                        &mut reader,
                        base_offset,
                        MotionDirection::Forward,
                        f_code,
                        motion_type,
                        &mut draft_pmv,
                    );
                    profiler.end(DecodeProfileStage::MotionVectorDecode);
                    motions.forward = Some(decoded?);
                }
                if uses_direction(prediction, MotionDirection::Backward) {
                    positions.backward =
                        StreamPosition::from_relative_bits(base_offset, reader.position());
                    let f_code = required_f_code(coding, MotionDirection::Backward)?;
                    profiler.begin(DecodeProfileStage::MotionVectorDecode);
                    let decoded = consume_frame_picture_motion_from_reader(
                        &mut reader,
                        base_offset,
                        MotionDirection::Backward,
                        f_code,
                        motion_type,
                        &mut draft_pmv,
                    );
                    profiler.end(DecodeProfileStage::MotionVectorDecode);
                    motions.backward = Some(decoded?);
                }
                let coded_pattern = if pattern {
                    profiler.begin(DecodeProfileStage::CodedBlockPatternDecode);
                    let coded_pattern = read_vlc_lookup(
                        &mut reader,
                        base_offset,
                        SyntaxField::CodedBlockPattern,
                        &CODED_BLOCK_PATTERN_LOOKUP,
                    );
                    profiler.end(DecodeProfileStage::CodedBlockPatternDecode);
                    coded_pattern?
                } else {
                    0
                };
                profiler.begin(DecodeProfileStage::NonIntraResidualDecode);
                // Store only coded blocks while preserving transactional decode.
                profiler.begin(DecodeProfileStage::NonIntraResidualBufferInitialize);
                let mut residuals = CodedResiduals::new();
                profiler.end(DecodeProfileStage::NonIntraResidualBufferInitialize);
                let decoded = decode_residuals_into(
                    unit,
                    &mut reader,
                    coded_pattern,
                    draft_quantizer_scale_code,
                    non_intra_matrix,
                    scale_type,
                    linear_default_non_intra,
                    default_non_intra,
                    options,
                    profiler,
                    quantizer,
                    idct,
                    &mut residuals,
                );
                profiler.end(DecodeProfileStage::NonIntraResidualDecode);
                decoded?;
                profiler.begin(DecodeProfileStage::InterReconstruction);
                let reconstruction = reconstruct_b_macroblock(
                    layout,
                    frame,
                    prediction,
                    motions,
                    references,
                    address,
                    &residuals,
                    dct_type,
                    motion_kernel,
                    profiler,
                );
                profiler.end(DecodeProfileStage::InterReconstruction);
                reconstruction.map_err(|error| map_prediction_error(error, positions))?;
                Some(prediction)
            }
        };

        quantizer_scale_code = draft_quantizer_scale_code;
        pmv = draft_pmv;
        dc_predictors = draft_dc_predictors;
        count = count.saturating_add(1);

        profiler.begin(DecodeProfileStage::PredictedSliceTerminationCheck);
        let slice_ends = crate::slice_data::slice_ends_after_reader(&reader, base_offset);
        profiler.end(DecodeProfileStage::PredictedSliceTerminationCheck);
        if slice_ends? {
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
        profiler.begin(DecodeProfileStage::MacroblockAddressIncrementDecode);
        let increment = read_address_increment(&mut reader, base_offset, width);
        profiler.end(DecodeProfileStage::MacroblockAddressIncrementDecode);
        let increment = increment?;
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
                return Err(DecodeError::from(MalformedError {
                    position: increment_position,
                    context: SyntaxContext::Macroblock,
                    kind: MalformedKind::ExpectedValue {
                        field: SyntaxField::MacroblockAddressIncrement,
                        expected: 1,
                        actual: u32::from(increment),
                    },
                })
                .into());
            };
            let positions = DirectionPositions {
                forward: increment_position,
                backward: increment_position,
            };
            let vectors = DirectionVectors {
                forward: pmv.current_frame_vector(MotionDirection::Forward),
                backward: pmv.current_frame_vector(MotionDirection::Backward),
            };
            for skipped in (u32::from(address) + 1)..target {
                let skipped = u16::try_from(skipped).expect("row address fits u16");
                profiler.event(DecodeProfileEvent::PredictedSkippedMacroblock);
                profiler.begin(DecodeProfileStage::InterReconstruction);
                let reconstruction = reconstruct_frame_predicted_macroblock_profiled(
                    layout,
                    frame,
                    make_prediction(prediction, vectors, references),
                    skipped,
                    ResidualBlocks::Dense {
                        blocks: &zero_residuals,
                        coded_block_pattern: Some(0),
                    },
                    LumaDctType::Frame,
                    motion_kernel,
                    profiler,
                );
                profiler.end(DecodeProfileStage::InterReconstruction);
                reconstruction.map_err(|error| map_prediction_error(error, positions))?;
                dc_predictors = [reset; 3];
                count = count.saturating_add(1);
            }
        }
        address = u16::try_from(target).expect("row address fits u16");
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct DirectionVectors {
    forward: MotionVector,
    backward: MotionVector,
}

#[derive(Clone, Copy, Debug, Default)]
struct DirectionMotions {
    forward: Option<FramePictureMotion>,
    backward: Option<FramePictureMotion>,
}

pub(crate) const fn uses_direction(
    prediction: FramePredictionMode,
    direction: MotionDirection,
) -> bool {
    matches!(
        (prediction, direction),
        (FramePredictionMode::Forward, MotionDirection::Forward)
            | (FramePredictionMode::Backward, MotionDirection::Backward)
            | (FramePredictionMode::Bidirectional, _)
    )
}

fn make_prediction(
    prediction: FramePredictionMode,
    vectors: DirectionVectors,
    references: BidirectionalReferences<'_>,
) -> FramePrediction<'_> {
    match prediction {
        FramePredictionMode::Forward => FramePrediction::Forward {
            reference: references
                .forward
                .expect("forward prediction was checked at the macroblock mode"),
            vector: vectors.forward,
        },
        FramePredictionMode::Backward => FramePrediction::Backward {
            reference: references.backward,
            vector: vectors.backward,
        },
        FramePredictionMode::Bidirectional => FramePrediction::Bidirectional {
            forward_reference: references
                .forward
                .expect("bidirectional prediction was checked at the macroblock mode"),
            forward_vector: vectors.forward,
            backward_reference: references.backward,
            backward_vector: vectors.backward,
        },
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
fn reconstruct_b_macroblock<Kernel: MotionCompensationKernel, Profiler: DecodeProfiler>(
    layout: crate::FrameLayout,
    frame: &mut [u8],
    prediction: FramePredictionMode,
    motions: DirectionMotions,
    references: BidirectionalReferences<'_>,
    address: u16,
    residuals: &CodedResiduals,
    dct_type: LumaDctType,
    motion_kernel: &mut Kernel,
    profiler: &mut Profiler,
) -> Result<(), FramePredictionReconstructionError> {
    match prediction {
        FramePredictionMode::Forward => match motions
            .forward
            .expect("forward macroblock decoded forward motion")
        {
            FramePictureMotion::Frame(vector) => reconstruct_frame_predicted_macroblock_profiled(
                layout,
                frame,
                FramePrediction::Forward {
                    reference: references
                        .forward
                        .expect("forward availability checked at macroblock mode"),
                    vector,
                },
                address,
                ResidualBlocks::Coded(residuals),
                dct_type,
                motion_kernel,
                profiler,
            ),
            FramePictureMotion::Field(fields) => {
                reconstruct_field_predicted_frame_macroblock_with_kernel(
                    layout,
                    frame,
                    FieldBasedFramePrediction::Forward(make_field_prediction(
                        references
                            .forward
                            .expect("forward availability checked at macroblock mode"),
                        fields,
                    )),
                    address,
                    ResidualBlocks::Coded(residuals),
                    dct_type,
                    motion_kernel,
                )
            }
        },
        FramePredictionMode::Backward => match motions
            .backward
            .expect("backward macroblock decoded backward motion")
        {
            FramePictureMotion::Frame(vector) => reconstruct_frame_predicted_macroblock_profiled(
                layout,
                frame,
                FramePrediction::Backward {
                    reference: references.backward,
                    vector,
                },
                address,
                ResidualBlocks::Coded(residuals),
                dct_type,
                motion_kernel,
                profiler,
            ),
            FramePictureMotion::Field(fields) => {
                reconstruct_field_predicted_frame_macroblock_with_kernel(
                    layout,
                    frame,
                    FieldBasedFramePrediction::Backward(make_field_prediction(
                        references.backward,
                        fields,
                    )),
                    address,
                    ResidualBlocks::Coded(residuals),
                    dct_type,
                    motion_kernel,
                )
            }
        },
        FramePredictionMode::Bidirectional => {
            let forward = motions
                .forward
                .expect("bidirectional macroblock decoded forward motion");
            let backward = motions
                .backward
                .expect("bidirectional macroblock decoded backward motion");
            match (forward, backward) {
                (
                    FramePictureMotion::Frame(forward_vector),
                    FramePictureMotion::Frame(backward_vector),
                ) => reconstruct_frame_predicted_macroblock_profiled(
                    layout,
                    frame,
                    FramePrediction::Bidirectional {
                        forward_reference: references
                            .forward
                            .expect("forward availability checked at macroblock mode"),
                        forward_vector,
                        backward_reference: references.backward,
                        backward_vector,
                    },
                    address,
                    ResidualBlocks::Coded(residuals),
                    dct_type,
                    motion_kernel,
                    profiler,
                ),
                (FramePictureMotion::Field(forward), FramePictureMotion::Field(backward)) => {
                    reconstruct_field_predicted_frame_macroblock_with_kernel(
                        layout,
                        frame,
                        FieldBasedFramePrediction::Bidirectional {
                            forward: make_field_prediction(
                                references
                                    .forward
                                    .expect("forward availability checked at macroblock mode"),
                                forward,
                            ),
                            backward: make_field_prediction(references.backward, backward),
                        },
                        address,
                        ResidualBlocks::Coded(residuals),
                        dct_type,
                        motion_kernel,
                    )
                }
                _ => unreachable!("one macroblock has one common frame_motion_type"),
            }
        }
    }
}

fn make_field_prediction(
    reference: &[u8],
    fields: [crate::motion::SelectedFieldMotion; 2],
) -> FieldPrediction<'_> {
    FieldPrediction {
        reference,
        top: FieldMotion {
            source: fields[0].field,
            vector: fields[0].vector,
        },
        bottom: FieldMotion {
            source: fields[1].field,
            vector: fields[1].vector,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_residuals_into<
    'a,
    Profiler: DecodeProfiler,
    Quantizer: InverseQuantizationKernel,
    Idct: InverseDctKernel,
>(
    unit: StartCodeUnit<'a>,
    reader: &mut BitReader<'a>,
    pattern: u8,
    quantizer_scale_code: u8,
    matrix: &crate::NonIntraQuantizerMatrix,
    scale_type: QuantizerScaleType,
    linear_default: bool,
    default_matrix: bool,
    options: PictureBlockCodingOptions,
    profiler: &mut Profiler,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
    residuals: &mut CodedResiduals,
) -> Result<(), PredictedSliceDecodeError> {
    #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
    let _ = quantizer;
    #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
    let _ = (linear_default, default_matrix);
    profiler.begin(DecodeProfileStage::NonIntraResidualBlockLoop);
    let decoded = (|| {
        for index in 0..6 {
            if pattern & (1 << (5 - index)) != 0 {
                profiler.begin(DecodeProfileStage::NonIntraCodedBlockDispatch);
                let decoded = (|| {
                    profiler.event(DecodeProfileEvent::NonIntraCodedBlock);
                    profiler.begin(DecodeProfileStage::NonIntraCoefficientDecode);
                    let mut block = NonIntraBlock::empty();
                    #[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
                    let decoded = if linear_default {
                        decode_quantized_non_intra_block_into_from_reader::<true>(
                            reader,
                            options.scan,
                            unit.start_code.payload_offset,
                            &mut block,
                            scale_type.resolve(quantizer_scale_code)?,
                            quantizer_scale_code,
                            matrix.raster_order(),
                        )
                    } else if default_matrix {
                        decode_quantized_default_matrix_non_intra_block_into_from_reader(
                            reader,
                            options.scan,
                            unit.start_code.payload_offset,
                            &mut block,
                            scale_type.resolve(quantizer_scale_code)?,
                        )
                    } else {
                        decode_quantized_non_intra_block_into_from_reader::<false>(
                            reader,
                            options.scan,
                            unit.start_code.payload_offset,
                            &mut block,
                            scale_type.resolve(quantizer_scale_code)?,
                            quantizer_scale_code,
                            matrix.raster_order(),
                        )
                    };
                    #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
                    let decoded = decode_non_intra_block_into_from_reader(
                        reader,
                        options.scan,
                        unit.start_code.payload_offset,
                        &mut block,
                    );
                    profiler.end(DecodeProfileStage::NonIntraCoefficientDecode);
                    decoded?;
                    profiler.non_intra_block_density(block.non_zero_count);
                    profiler.begin(DecodeProfileStage::NonIntraInverseQuantization);
                    #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
                    let quantization = quantizer.inverse_quantize_non_intra_in_place(
                        &mut block,
                        quantizer_scale_code,
                        matrix,
                        scale_type,
                    );
                    profiler.end(DecodeProfileStage::NonIntraInverseQuantization);
                    #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
                    quantization?;
                    profiler.begin(DecodeProfileStage::NonIntraInverseDct);
                    residuals.push_transformed(
                        index,
                        &block.coefficients,
                        block.non_zero_count == 1 && block.coefficients[0] != 0,
                        idct,
                    );
                    profiler.end(DecodeProfileStage::NonIntraInverseDct);
                    Ok::<_, PredictedSliceDecodeError>(())
                })();
                profiler.end(DecodeProfileStage::NonIntraCodedBlockDispatch);
                decoded?;
            } else {
                profiler.begin(DecodeProfileStage::NonIntraUncodedBlockDispatch);
                profiler.end(DecodeProfileStage::NonIntraUncodedBlockDispatch);
            }
        }
        Ok::<_, PredictedSliceDecodeError>(())
    })();
    profiler.end(DecodeProfileStage::NonIntraResidualBlockLoop);
    decoded?;
    Ok(())
}

pub(crate) fn required_f_code(
    coding: PictureCodingExtension,
    direction: MotionDirection,
) -> Result<FrameMotionFCode, DecodeError> {
    let index = match direction {
        MotionDirection::Forward => 0,
        MotionDirection::Backward => 1,
    };
    let values = coding.f_code[index];
    FrameMotionFCode::new(values[0], values[1]).ok_or_else(|| {
        let axis = usize::from((1..=8).contains(&values[0]));
        MalformedError {
            position: position_from(coding.position, 4 + index * 8 + axis * 4),
            context: SyntaxContext::MotionVector,
            kind: MalformedKind::ValueOutOfRange {
                field: SyntaxField::FCode,
                minimum: 1,
                maximum: if axis == 0 { 8 } else { 5 },
                actual: u32::from(values[axis]),
            },
        }
        .into()
    })
}

fn map_intra_error(error: IntraMacroblockDecodeError) -> PredictedSliceDecodeError {
    match error {
        IntraMacroblockDecodeError::Syntax(error) => PredictedSliceDecodeError::Syntax(error),
        IntraMacroblockDecodeError::InverseQuantization(error) => {
            PredictedSliceDecodeError::InverseQuantization(error)
        }
        IntraMacroblockDecodeError::Reconstruction(error) => {
            PredictedSliceDecodeError::IntraReconstruction(error)
        }
    }
}

fn map_prediction_error(
    error: FramePredictionReconstructionError,
    positions: DirectionPositions,
) -> PredictedSliceDecodeError {
    let position = match error.direction {
        Some(MotionDirection::Forward) | None => positions.forward,
        Some(MotionDirection::Backward) => positions.backward,
    };
    PredictedSliceDecodeError::InterReconstruction {
        position,
        error: error.error,
    }
}

fn reader_at(unit: StartCodeUnit<'_>, bit_offset: usize) -> Result<BitReader<'_>, DecodeError> {
    let mut reader = BitReader::new(unit.payload);
    skip_to_macroblock(&mut reader, bit_offset, unit.start_code.payload_offset)?;
    Ok(reader)
}

#[cfg(test)]
mod tests {
    use alloc::{vec, vec::Vec};

    use super::{
        B_MODE_LOOKUP, B_MODE_TABLE, B_MODES, BMacroblockKind, BidirectionalReferences,
        BidirectionalSliceContext, CODED_BLOCK_PATTERN_LOOKUP, CODED_BLOCK_PATTERN_TABLE,
        FramePredictionMode, decode_prepared_progressive_b_slice,
    };
    use crate::{
        AspectRatio, BitReader, DecodeError, DecodeLimits, FrameLayout, FrameRate, IncompleteError,
        IntraDcPrecision, IntraQuantizerMatrix, MalformedError, MalformedKind,
        NonIntraQuantizerMatrix, PictureBlockCodingOptions, PictureCodingExtension,
        PictureCodingFlags, PictureStructure, QuantizerScaleType, SequenceParameters, StartCode,
        StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField,
        macroblock::read_vlc,
        parse_slice_header,
        predicted_slice::{PredictedSliceDecodeError, parse_predicted_slice_start},
        vlc::assert_lookup_matches_scalar,
    };

    #[test]
    fn b_macroblock_lookups_match_scalar_tables_for_every_primary_prefix() {
        assert_lookup_matches_scalar(&B_MODE_LOOKUP, B_MODE_TABLE);
        assert_lookup_matches_scalar(&CODED_BLOCK_PATTERN_LOOKUP, CODED_BLOCK_PATTERN_TABLE);
    }

    #[derive(Default)]
    struct FixtureBits {
        bytes: Vec<u8>,
        bit_len: usize,
    }

    impl FixtureBits {
        fn push(&mut self, value: u32, width: u8) {
            for shift in (0..width).rev() {
                if self.bit_len.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                if value & (1 << shift) != 0 {
                    self.bytes[self.bit_len / 8] |= 1 << (7 - self.bit_len % 8);
                }
                self.bit_len += 1;
            }
        }

        fn finish(mut self) -> Vec<u8> {
            while !self.bit_len.is_multiple_of(8) {
                self.push(0, 1);
            }
            self.bytes
        }
    }

    fn layout() -> FrameLayout {
        FrameLayout::for_sequence(
            SequenceParameters {
                position: StreamPosition::byte(0),
                width: 48,
                height: 16,
                bit_rate_value: 1,
                vbv_buffer_size_value: 1,
                intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
                non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
                aspect_ratio: AspectRatio::Ratio4By3,
                progressive_sequence: true,
                frame_rate: FrameRate::Fps25,
                frame_rate_extension_n: 0,
                frame_rate_extension_d: 0,
                low_delay: false,
            },
            DecodeLimits::default(),
        )
        .expect("fixture layout")
    }

    fn coding() -> PictureCodingExtension {
        PictureCodingExtension {
            position: StreamPosition::byte(100),
            f_code: [[1, 1], [1, 1]],
            intra_dc_precision: IntraDcPrecision::EightBit,
            picture_structure: PictureStructure::Frame,
            flags: PictureCodingFlags::from_test_bits(0b1_1000_0010),
            composite_display: None,
        }
    }

    fn push_gray_intra_macroblock(bits: &mut FixtureBits) {
        bits.push(0b00011, 5); // Table B.4 intra, no quantizer update
        for _ in 0..4 {
            bits.push(0b100, 3); // Table B.12 luma dct_dc_size zero
            bits.push(0b10, 2); // Table B.14 end_of_block
        }
        for _ in 0..2 {
            bits.push(0b00, 2); // Table B.13 chroma dct_dc_size zero
            bits.push(0b10, 2); // Table B.14 end_of_block
        }
    }

    #[allow(clippy::unreadable_literal)]
    #[test]
    fn matches_all_eleven_literal_b_macroblock_modes() {
        let literals = [
            (
                0b10,
                2,
                false,
                Some((FramePredictionMode::Bidirectional, false)),
            ),
            (
                0b11,
                2,
                false,
                Some((FramePredictionMode::Bidirectional, true)),
            ),
            (
                0b010,
                3,
                false,
                Some((FramePredictionMode::Backward, false)),
            ),
            (0b011, 3, false, Some((FramePredictionMode::Backward, true))),
            (
                0b0010,
                4,
                false,
                Some((FramePredictionMode::Forward, false)),
            ),
            (0b0011, 4, false, Some((FramePredictionMode::Forward, true))),
            (0b00011, 5, false, None),
            (
                0b00010,
                5,
                true,
                Some((FramePredictionMode::Bidirectional, true)),
            ),
            (
                0b000011,
                6,
                true,
                Some((FramePredictionMode::Forward, true)),
            ),
            (
                0b000010,
                6,
                true,
                Some((FramePredictionMode::Backward, true)),
            ),
            (0b000001, 6, true, None),
        ];
        for (code, width, quantizer, expected) in literals {
            let mut bits = FixtureBits::default();
            bits.push(code, width);
            let bytes = bits.finish();
            let mut reader = BitReader::new(&bytes);
            let mode = read_vlc(&mut reader, 0, SyntaxField::MacroblockType, B_MODES)
                .expect("literal Table B.4 code");
            assert_eq!(reader.position(), usize::from(width));
            assert_eq!(mode.quantizer, quantizer);
            match (mode.kind, expected) {
                (BMacroblockKind::Intra, None) => {}
                (
                    BMacroblockKind::Inter {
                        prediction,
                        pattern,
                    },
                    Some((expected_prediction, expected_pattern)),
                ) => assert_eq!(
                    (prediction, pattern),
                    (expected_prediction, expected_pattern)
                ),
                other => panic!("unexpected semantic mode: {other:?}"),
            }
        }
    }

    #[test]
    fn reconstructs_an_interior_skip_with_inherited_forward_prediction() {
        let layout = layout();
        let mut bits = FixtureBits::default();
        bits.push(8, 5); // slice quantizer
        bits.push(0, 1); // extra_bit_slice
        bits.push(1, 1); // first address increment
        bits.push(0b0010, 4); // forward, no pattern
        bits.push(0b001, 3); // horizontal motion_code magnitude two
        bits.push(0, 1); // positive: vector +2 half-luma samples
        bits.push(1, 1); // vertical motion_code zero
        bits.push(0b011, 3); // address increment two: one skipped MB
        bits.push(0b0010, 4); // forward, no pattern
        bits.push(0b001, 3); // horizontal differential magnitude two
        bits.push(1, 1); // negative: inherited +2 predictor reconstructs zero
        bits.push(1, 1); // vertical motion_code zero
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 0,
                payload_offset: 4,
                code: 0x01,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 16).expect("fixture slice header");
        let start = parse_predicted_slice_start(unit, slice, layout).expect("first macroblock");
        let mut forward = vec![0_u8; layout.allocation_len()];
        for row in 0..usize::from(layout.coded_height) {
            for column in 0..usize::from(layout.coded_width) {
                forward[row * layout.y_stride + column] =
                    u8::try_from(column).expect("fixture width fits u8");
            }
        }
        let backward = vec![99_u8; layout.allocation_len()];
        let mut frame = vec![0; layout.allocation_len()];

        let decoded = decode_prepared_progressive_b_slice(
            unit,
            slice,
            start,
            BidirectionalSliceContext {
                layout,
                intra_matrix: &IntraQuantizerMatrix::DEFAULT,
                non_intra_matrix: &NonIntraQuantizerMatrix::DEFAULT,
                scale_type: QuantizerScaleType::Linear,
                options: PictureBlockCodingOptions::DEFAULT,
                coding: coding(),
            },
            &mut frame,
            BidirectionalReferences {
                forward: Some(&forward),
                backward: &backward,
            },
        )
        .expect("one skipped B macroblock inherits forward prediction");

        assert_eq!(decoded.first_macroblock_address, 0);
        assert_eq!(decoded.last_macroblock_address, 2);
        assert_eq!(decoded.macroblock_count, 3);
        assert_eq!(frame[0], 1, "explicit address zero uses vector +2");
        assert_eq!(frame[16], 17, "the skip inherits vector +2");
        assert_eq!(frame[32], 32, "the next differential inherits the same PMV");
    }

    #[test]
    fn reports_the_first_forward_mode_when_the_past_anchor_is_unavailable() {
        let layout = layout();
        let mut bits = FixtureBits::default();
        bits.push(8, 5); // slice quantizer
        bits.push(0, 1); // extra_bit_slice
        bits.push(1, 1); // first address increment
        bits.push(0b0010, 4); // forward, no pattern
        bits.push(1, 1); // horizontal motion_code zero
        bits.push(1, 1); // vertical motion_code zero
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 0,
                payload_offset: 4,
                code: 0x01,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 16).expect("fixture slice header");
        let start = parse_predicted_slice_start(unit, slice, layout).expect("first macroblock");
        let backward = vec![99_u8; layout.allocation_len()];
        let mut frame = vec![0x5a; layout.allocation_len()];
        let original = frame.clone();

        assert_eq!(
            decode_prepared_progressive_b_slice(
                unit,
                slice,
                start,
                BidirectionalSliceContext {
                    layout,
                    intra_matrix: &IntraQuantizerMatrix::DEFAULT,
                    non_intra_matrix: &NonIntraQuantizerMatrix::DEFAULT,
                    scale_type: QuantizerScaleType::Linear,
                    options: PictureBlockCodingOptions::DEFAULT,
                    coding: coding(),
                },
                &mut frame,
                BidirectionalReferences {
                    forward: None,
                    backward: &backward,
                },
            ),
            Err(PredictedSliceDecodeError::ForwardReferenceUnavailable {
                position: StreamPosition {
                    byte_offset: 4,
                    bit_offset: 7,
                },
            })
        );
        assert_eq!(frame, original);
    }

    #[test]
    fn backward_only_mode_does_not_require_a_past_anchor() {
        let layout = layout();
        let mut bits = FixtureBits::default();
        bits.push(8, 5); // slice quantizer
        bits.push(0, 1); // extra_bit_slice
        bits.push(1, 1); // first address increment
        bits.push(0b010, 3); // backward, no pattern
        bits.push(1, 1); // horizontal motion_code zero
        bits.push(1, 1); // vertical motion_code zero
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 0,
                payload_offset: 4,
                code: 0x01,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 16).expect("fixture slice header");
        let start = parse_predicted_slice_start(unit, slice, layout).expect("first macroblock");
        let backward = vec![99_u8; layout.allocation_len()];
        let mut frame = vec![0; layout.allocation_len()];

        let decoded = decode_prepared_progressive_b_slice(
            unit,
            slice,
            start,
            BidirectionalSliceContext {
                layout,
                intra_matrix: &IntraQuantizerMatrix::DEFAULT,
                non_intra_matrix: &NonIntraQuantizerMatrix::DEFAULT,
                scale_type: QuantizerScaleType::Linear,
                options: PictureBlockCodingOptions::DEFAULT,
                coding: coding(),
            },
            &mut frame,
            BidirectionalReferences {
                forward: None,
                backward: &backward,
            },
        )
        .expect("backward-only leading B macroblock needs only the future anchor");

        assert_eq!(decoded.first_macroblock_address, 0);
        assert_eq!(decoded.last_macroblock_address, 0);
        assert_eq!(decoded.macroblock_count, 1);
        assert_eq!(frame[0], 99);
        assert_eq!(frame[16], 0, "slice end does not imply trailing skips");
    }

    #[test]
    fn rejects_frame_dual_prime_in_b_picture_at_motion_type_bits() {
        let layout = layout();
        let mut bits = FixtureBits::default();
        bits.push(8, 5); // slice quantizer
        bits.push(0, 1); // extra_bit_slice
        bits.push(1, 1); // first address increment
        bits.push(0b0010, 4); // forward, no pattern, Table B.4
        bits.push(0b11, 2); // forbidden B-picture frame_motion_type
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 0,
                payload_offset: 4,
                code: 0x01,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 16).expect("fixture slice header");
        let start = parse_predicted_slice_start(unit, slice, layout).expect("first macroblock");
        let forward = vec![23_u8; layout.allocation_len()];
        let backward = vec![99_u8; layout.allocation_len()];
        let mut frame = vec![0x5a; layout.allocation_len()];
        let original = frame.clone();
        let mut coding = coding();
        coding.flags = PictureCodingFlags::from_test_bits(0b1_1000_0000);

        assert_eq!(
            decode_prepared_progressive_b_slice(
                unit,
                slice,
                start,
                BidirectionalSliceContext {
                    layout,
                    intra_matrix: &IntraQuantizerMatrix::DEFAULT,
                    non_intra_matrix: &NonIntraQuantizerMatrix::DEFAULT,
                    scale_type: QuantizerScaleType::Linear,
                    options: PictureBlockCodingOptions::DEFAULT,
                    coding,
                },
                &mut frame,
                BidirectionalReferences {
                    forward: Some(&forward),
                    backward: &backward,
                },
            ),
            Err(PredictedSliceDecodeError::Syntax(DecodeError::Malformed(
                MalformedError {
                    position: StreamPosition {
                        byte_offset: 5,
                        bit_offset: 3,
                    },
                    context: SyntaxContext::Macroblock,
                    kind: MalformedKind::ForbiddenValue {
                        field: SyntaxField::MotionType,
                        value: 3,
                    },
                },
            )))
        );
        assert_eq!(frame, original);
    }

    #[test]
    fn does_not_infer_macroblocks_before_the_first_explicit_address() {
        let layout = layout();
        let mut bits = FixtureBits::default();
        bits.push(8, 5); // slice quantizer
        bits.push(0, 1); // extra_bit_slice
        bits.push(0b011, 3); // first increment two: explicit address one
        bits.push(0b010, 3); // backward, no pattern
        bits.push(1, 1); // horizontal motion_code zero
        bits.push(1, 1); // vertical motion_code zero
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 0,
                payload_offset: 4,
                code: 0x01,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 16).expect("fixture slice header");
        let start = parse_predicted_slice_start(unit, slice, layout).expect("first macroblock");
        let backward = vec![99_u8; layout.allocation_len()];
        let mut frame = vec![0; layout.allocation_len()];

        let decoded = decode_prepared_progressive_b_slice(
            unit,
            slice,
            start,
            BidirectionalSliceContext {
                layout,
                intra_matrix: &IntraQuantizerMatrix::DEFAULT,
                non_intra_matrix: &NonIntraQuantizerMatrix::DEFAULT,
                scale_type: QuantizerScaleType::Linear,
                options: PictureBlockCodingOptions::DEFAULT,
                coding: coding(),
            },
            &mut frame,
            BidirectionalReferences {
                forward: None,
                backward: &backward,
            },
        )
        .expect("the first explicit macroblock may start after the row origin");

        assert_eq!(decoded.first_macroblock_address, 1);
        assert_eq!(decoded.last_macroblock_address, 1);
        assert_eq!(decoded.macroblock_count, 1);
        assert_eq!(frame[0], 0, "address zero is outside this slice");
        assert_eq!(frame[16], 99);
    }

    #[test]
    fn rejects_an_address_gap_immediately_after_intra() {
        let layout = layout();
        let mut bits = FixtureBits::default();
        bits.push(8, 5); // slice quantizer
        bits.push(0, 1); // extra_bit_slice
        bits.push(1, 1); // first address increment
        push_gray_intra_macroblock(&mut bits);
        assert_eq!(bits.bit_len, 40);
        bits.push(0b011, 3); // increment two would skip address one
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 0,
                payload_offset: 4,
                code: 0x01,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 16).expect("fixture slice header");
        let start = parse_predicted_slice_start(unit, slice, layout).expect("first macroblock");
        let backward = vec![99_u8; layout.allocation_len()];
        let mut frame = vec![0; layout.allocation_len()];

        assert_eq!(
            decode_prepared_progressive_b_slice(
                unit,
                slice,
                start,
                BidirectionalSliceContext {
                    layout,
                    intra_matrix: &IntraQuantizerMatrix::DEFAULT,
                    non_intra_matrix: &NonIntraQuantizerMatrix::DEFAULT,
                    scale_type: QuantizerScaleType::Linear,
                    options: PictureBlockCodingOptions::DEFAULT,
                    coding: coding(),
                },
                &mut frame,
                BidirectionalReferences {
                    forward: None,
                    backward: &backward,
                },
            ),
            Err(PredictedSliceDecodeError::Syntax(DecodeError::Malformed(
                MalformedError {
                    position: StreamPosition::byte(9),
                    context: SyntaxContext::Macroblock,
                    kind: MalformedKind::ExpectedValue {
                        field: SyntaxField::MacroblockAddressIncrement,
                        expected: 1,
                        actual: 2,
                    },
                },
            )))
        );
    }

    #[test]
    fn truncated_backward_vertical_vector_reports_its_first_missing_bit() {
        let layout = layout();
        let mut bits = FixtureBits::default();
        bits.push(8, 5); // slice quantizer
        bits.push(0, 1); // extra_bit_slice
        bits.push(1, 1); // first address increment
        bits.push(0b10, 2); // bidirectional, no pattern
        bits.push(1, 1); // forward horizontal zero
        bits.push(1, 1); // forward vertical zero
        bits.push(0b0001, 4); // backward horizontal magnitude four
        bits.push(0, 1); // positive sign; vertical starts at end of payload
        assert_eq!(bits.bit_len, 16);
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 0,
                payload_offset: 4,
                code: 0x01,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 16).expect("fixture slice header");
        let start = parse_predicted_slice_start(unit, slice, layout).expect("first macroblock");
        let forward = vec![23_u8; layout.allocation_len()];
        let backward = vec![99_u8; layout.allocation_len()];
        let mut frame = vec![0x5a; layout.allocation_len()];
        let original = frame.clone();

        assert_eq!(
            decode_prepared_progressive_b_slice(
                unit,
                slice,
                start,
                BidirectionalSliceContext {
                    layout,
                    intra_matrix: &IntraQuantizerMatrix::DEFAULT,
                    non_intra_matrix: &NonIntraQuantizerMatrix::DEFAULT,
                    scale_type: QuantizerScaleType::Linear,
                    options: PictureBlockCodingOptions::DEFAULT,
                    coding: coding(),
                },
                &mut frame,
                BidirectionalReferences {
                    forward: Some(&forward),
                    backward: &backward,
                },
            ),
            Err(PredictedSliceDecodeError::Syntax(DecodeError::Incomplete(
                IncompleteError {
                    position: StreamPosition::byte(6),
                    context: SyntaxContext::MotionVector,
                    needed_bits: 1,
                    remaining_bits: 0,
                },
            )))
        );
        assert_eq!(frame, original);
    }
}
