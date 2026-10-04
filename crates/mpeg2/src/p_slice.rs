//! Frame-picture P macroblock and slice reconstruction from
//! ITU-T H.262 (02/2000), clauses 6.2.5 through 6.2.6, 7.2, 7.6.3,
//! 7.6.6, and Annex B Tables B.1, B.3, B.9, B.10, and B.14.

use crate::{
    DecodeError, DecodeProfileEvent, DecodeProfileStage, DecodeProfiler, FrameLayout,
    IntraQuantizerMatrix, InverseDctKernel, InverseQuantizationKernel, MalformedError,
    MalformedKind, MotionCompensationKernel, NonIntraQuantizerMatrix, PictureBlockCodingOptions,
    PictureCodingExtension, QuantizerScaleType, SliceHeader, SpatialBlock, StartCodeUnit,
    StreamPosition, SyntaxContext, SyntaxField, VlcEntry, VlcTable,
    block::NonIntraBlock,
    dc::intra_dc_predictor_reset_value,
    intra_macroblock::{
        IntraMacroblockContext, decode_and_reconstruct_intra_macroblock_from_reader_profiled,
    },
    macroblock::{address_range_error, read_address_increment, read_vlc_lookup},
    motion::{
        FrameDualPrimeMotion, FrameMotionType, FramePictureMotion, MotionDirection, MotionVector,
        PmvState, consume_concealment_motion_vector_from_reader,
        consume_frame_dual_prime_motion_from_reader, consume_frame_picture_motion_from_reader,
    },
    predicted_slice::{
        DecodedPredictedSlice, PredictedSliceDecodeError, PredictedSliceStart,
        read_frame_motion_type, read_luma_dct_type, reader_at, required_forward_f_code,
    },
    reconstruction::{
        CodedResiduals, FieldBasedFramePrediction, FieldMotion, FieldPrediction, FramePrediction,
        LumaDctType, ResidualBlocks, reconstruct_field_predicted_frame_macroblock,
        reconstruct_field_predicted_frame_macroblock_coded,
        reconstruct_frame_predicted_macroblock_profiled, validate_frame_len,
    },
    sequence::read_u8,
    vlc::VlcLookup,
};

#[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
use crate::block::decode_non_intra_block_into_from_reader;
#[cfg(any(target_os = "espidf", feature = "fused-coefficients"))]
use crate::block::{
    decode_quantized_default_matrix_non_intra_block_into_from_reader,
    decode_quantized_non_intra_block_into_from_reader,
};

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PredictedMode {
    pub(crate) quantizer: bool,
    pub(crate) forward: bool,
    pub(crate) pattern: bool,
    pub(crate) intra: bool,
}

#[allow(clippy::unreadable_literal)]
pub(crate) const PREDICTED_MODES: &[VlcEntry<PredictedMode>] = &[
    VlcEntry::new(
        0b1,
        1,
        PredictedMode {
            quantizer: false,
            forward: true,
            pattern: true,
            intra: false,
        },
    ),
    VlcEntry::new(
        0b01,
        2,
        PredictedMode {
            quantizer: false,
            forward: false,
            pattern: true,
            intra: false,
        },
    ),
    VlcEntry::new(
        0b001,
        3,
        PredictedMode {
            quantizer: false,
            forward: true,
            pattern: false,
            intra: false,
        },
    ),
    VlcEntry::new(
        0b00011,
        5,
        PredictedMode {
            quantizer: false,
            forward: false,
            pattern: false,
            intra: true,
        },
    ),
    VlcEntry::new(
        0b00010,
        5,
        PredictedMode {
            quantizer: true,
            forward: true,
            pattern: true,
            intra: false,
        },
    ),
    VlcEntry::new(
        0b00001,
        5,
        PredictedMode {
            quantizer: true,
            forward: false,
            pattern: true,
            intra: false,
        },
    ),
    VlcEntry::new(
        0b000001,
        6,
        PredictedMode {
            quantizer: true,
            forward: false,
            pattern: false,
            intra: true,
        },
    ),
];

const PREDICTED_MODE_TABLE: VlcTable<'static, PredictedMode> = match VlcTable::new(PREDICTED_MODES)
{
    Ok(table) => table,
    Err(_) => panic!("Table B.3 declaration must be prefix-free"),
};

#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
pub(crate) static PREDICTED_MODE_LOOKUP: VlcLookup<'static, PredictedMode, 64> =
    match VlcLookup::new::<64>(PREDICTED_MODE_TABLE, 6) {
        Some(lookup) => lookup,
        None => panic!("Table B.3 must fit its six-bit primary lookup"),
    };

// H.262 (02/2000), Annex B Table B.9, independently ordered by code length.
#[allow(clippy::unreadable_literal)]
pub(crate) const CODED_BLOCK_PATTERNS: &[VlcEntry<u8>] = &[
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
pub(crate) static CODED_BLOCK_PATTERN_LOOKUP: VlcLookup<'static, u8, 512> =
    match VlcLookup::new::<512>(CODED_BLOCK_PATTERN_TABLE, 9) {
        Some(lookup) => lookup,
        None => panic!("Table B.9 must fit its nine-bit primary lookup"),
    };

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[cfg(test)]
pub(crate) fn decode_progressive_p_slice(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    layout: FrameLayout,
    intra_matrix: &IntraQuantizerMatrix,
    non_intra_matrix: &NonIntraQuantizerMatrix,
    scale_type: QuantizerScaleType,
    options: PictureBlockCodingOptions,
    coding: PictureCodingExtension,
    frame: &mut [u8],
    reference: &[u8],
) -> Result<DecodedPredictedSlice, PredictedSliceDecodeError> {
    validate_frame_len(layout, frame.len())?;
    let start = crate::predicted_slice::parse_predicted_slice_start(unit, slice, layout)?;
    decode_prepared_progressive_p_slice(
        unit,
        slice,
        start,
        PredictedSliceContext {
            layout,
            intra_matrix,
            non_intra_matrix,
            scale_type,
            options,
            coding,
        },
        frame,
        reference,
    )
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PredictedSliceContext<'a> {
    pub layout: FrameLayout,
    pub intra_matrix: &'a IntraQuantizerMatrix,
    pub non_intra_matrix: &'a NonIntraQuantizerMatrix,
    pub scale_type: QuantizerScaleType,
    pub options: PictureBlockCodingOptions,
    pub coding: PictureCodingExtension,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PFramePictureMotion {
    Ordinary(FramePictureMotion),
    DualPrime(FrameDualPrimeMotion),
}

#[allow(clippy::too_many_lines)]
#[cfg(test)]
pub(crate) fn decode_prepared_progressive_p_slice(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    start: PredictedSliceStart,
    context: PredictedSliceContext<'_>,
    frame: &mut [u8],
    reference: &[u8],
) -> Result<DecodedPredictedSlice, PredictedSliceDecodeError> {
    decode_prepared_progressive_p_slice_profiled(
        unit,
        slice,
        start,
        context,
        frame,
        reference,
        &mut crate::NoopDecodeProfiler,
        &mut crate::ScalarInverseQuantization,
        &mut crate::ScalarInverseDct,
        &mut crate::ScalarMotionCompensation,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
pub(crate) fn decode_prepared_progressive_p_slice_profiled<
    Profiler: DecodeProfiler,
    Quantizer: InverseQuantizationKernel,
    Idct: InverseDctKernel,
    MotionKernel: MotionCompensationKernel,
>(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    start: PredictedSliceStart,
    context: PredictedSliceContext<'_>,
    frame: &mut [u8],
    reference: &[u8],
    profiler: &mut Profiler,
    quantizer: &mut Quantizer,
    idct: &mut Idct,
    motion_kernel: &mut MotionKernel,
) -> Result<DecodedPredictedSlice, PredictedSliceDecodeError> {
    let PredictedSliceContext {
        layout,
        intra_matrix,
        non_intra_matrix,
        scale_type,
        options,
        coding,
    } = context;
    let default_non_intra = *non_intra_matrix == NonIntraQuantizerMatrix::DEFAULT;
    let linear_default_non_intra = scale_type == QuantizerScaleType::Linear && default_non_intra;
    #[cfg(not(any(target_os = "espidf", feature = "fused-coefficients")))]
    let _ = (linear_default_non_intra, default_non_intra);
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
    let mut dual_prime_count = 0_u16;
    let zero_residuals = [SpatialBlock { samples: [0; 64] }; 6];

    loop {
        let mode_position = StreamPosition::from_relative_bits(base_offset, reader.position());
        profiler.begin(DecodeProfileStage::PredictedMacroblockModeDecode);
        let mode = read_vlc_lookup(
            &mut reader,
            base_offset,
            SyntaxField::MacroblockType,
            &PREDICTED_MODE_LOOKUP,
        );
        profiler.end(DecodeProfileStage::PredictedMacroblockModeDecode);
        let mode = mode?;
        if slice.intra_slice && !mode.intra {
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
        let motion_type = if mode.forward {
            if coding.flags.frame_pred_frame_dct() {
                FrameMotionType::Frame
            } else {
                read_frame_motion_type(&mut reader, base_offset)?
            }
        } else {
            FrameMotionType::Frame
        };
        let dct_type = read_luma_dct_type(
            &mut reader,
            base_offset,
            !coding.flags.frame_pred_frame_dct() && (mode.intra || mode.pattern),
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
        if mode.intra {
            profiler.event(DecodeProfileEvent::PredictedIntraMacroblock);
            if coding.flags.concealment_motion_vectors() {
                let f_code = required_forward_f_code(
                    coding,
                    StreamPosition::from_relative_bits(base_offset, reader.position()),
                )?;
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
            )?;
        } else {
            profiler.event(DecodeProfileEvent::PredictedInterMacroblock);
            draft_dc_predictors = [reset; 3];
            let motion_position =
                StreamPosition::from_relative_bits(base_offset, reader.position());
            let motion = if mode.forward {
                let f_code = required_forward_f_code(coding, motion_position)?;
                match motion_type {
                    FrameMotionType::Frame | FrameMotionType::Field => {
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
                        PFramePictureMotion::Ordinary(decoded?)
                    }
                    FrameMotionType::DualPrime => {
                        profiler.begin(DecodeProfileStage::MotionVectorDecode);
                        let decoded = consume_frame_dual_prime_motion_from_reader(
                            &mut reader,
                            base_offset,
                            f_code,
                            coding.flags.top_field_first(),
                            &mut draft_pmv,
                        );
                        profiler.end(DecodeProfileStage::MotionVectorDecode);
                        PFramePictureMotion::DualPrime(decoded?)
                    }
                }
            } else {
                draft_pmv.reset();
                PFramePictureMotion::Ordinary(FramePictureMotion::Frame(MotionVector::default()))
            };
            let pattern = if mode.pattern {
                profiler.begin(DecodeProfileStage::CodedBlockPatternDecode);
                let pattern = read_vlc_lookup(
                    &mut reader,
                    base_offset,
                    SyntaxField::CodedBlockPattern,
                    &CODED_BLOCK_PATTERN_LOOKUP,
                );
                profiler.end(DecodeProfileStage::CodedBlockPatternDecode);
                pattern?
            } else {
                0
            };
            profiler.begin(DecodeProfileStage::NonIntraResidualDecode);
            // Store only coded blocks while preserving transactional decode.
            profiler.begin(DecodeProfileStage::NonIntraResidualBufferInitialize);
            let mut residuals = CodedResiduals::new();
            profiler.end(DecodeProfileStage::NonIntraResidualBufferInitialize);
            let decoded = (|| {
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
                                let decoded = if linear_default_non_intra {
                                    decode_quantized_non_intra_block_into_from_reader::<true>(
                                        &mut reader,
                                        options.scan,
                                        base_offset,
                                        &mut block,
                                        scale_type.resolve(draft_quantizer_scale_code)?,
                                        draft_quantizer_scale_code,
                                        non_intra_matrix.raster_order(),
                                    )
                                } else if default_non_intra {
                                    decode_quantized_default_matrix_non_intra_block_into_from_reader(
                                        &mut reader,
                                        options.scan,
                                        base_offset,
                                        &mut block,
                                        scale_type.resolve(draft_quantizer_scale_code)?,
                                    )
                                } else {
                                    decode_quantized_non_intra_block_into_from_reader::<false>(
                                        &mut reader,
                                        options.scan,
                                        base_offset,
                                        &mut block,
                                        scale_type.resolve(draft_quantizer_scale_code)?,
                                        draft_quantizer_scale_code,
                                        non_intra_matrix.raster_order(),
                                    )
                                };
                                #[cfg(not(any(
                                    target_os = "espidf",
                                    feature = "fused-coefficients"
                                )))]
                                let decoded = decode_non_intra_block_into_from_reader(
                                    &mut reader,
                                    options.scan,
                                    base_offset,
                                    &mut block,
                                );
                                profiler.end(DecodeProfileStage::NonIntraCoefficientDecode);
                                decoded?;
                                profiler.non_intra_block_density(block.non_zero_count);
                                profiler.begin(DecodeProfileStage::NonIntraInverseQuantization);
                                #[cfg(not(any(
                                    target_os = "espidf",
                                    feature = "fused-coefficients"
                                )))]
                                let quantization = quantizer.inverse_quantize_non_intra_in_place(
                                    &mut block,
                                    draft_quantizer_scale_code,
                                    non_intra_matrix,
                                    scale_type,
                                );
                                profiler.end(DecodeProfileStage::NonIntraInverseQuantization);
                                #[cfg(not(any(
                                    target_os = "espidf",
                                    feature = "fused-coefficients"
                                )))]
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
                Ok::<_, PredictedSliceDecodeError>(())
            })();
            profiler.end(DecodeProfileStage::NonIntraResidualDecode);
            decoded?;
            profiler.begin(DecodeProfileStage::InterReconstruction);
            let reconstruction = reconstruct_p_macroblock(
                layout,
                frame,
                reference,
                address,
                motion,
                ResidualBlocks::Coded(&residuals),
                dct_type,
                motion_kernel,
                profiler,
            );
            profiler.end(DecodeProfileStage::InterReconstruction);
            reconstruction.map_err(|error| PredictedSliceDecodeError::InterReconstruction {
                position: if mode.forward {
                    motion_position
                } else {
                    mode_position
                },
                error: error.error,
            })?;
            if matches!(motion, PFramePictureMotion::DualPrime(_)) {
                dual_prime_count = dual_prime_count.saturating_add(1);
            }
        }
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
                dual_prime_macroblock_count: dual_prime_count,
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
        for skipped in (u32::from(address) + 1)..target {
            let skipped = u16::try_from(skipped).expect("row address fits u16");
            profiler.event(DecodeProfileEvent::PredictedSkippedMacroblock);
            dc_predictors = [reset; 3];
            pmv.reset();
            profiler.begin(DecodeProfileStage::InterReconstruction);
            let reconstruction = reconstruct_p_macroblock(
                layout,
                frame,
                reference,
                skipped,
                PFramePictureMotion::Ordinary(FramePictureMotion::Frame(MotionVector::default())),
                ResidualBlocks::Dense {
                    blocks: &zero_residuals,
                    coded_block_pattern: Some(0),
                },
                LumaDctType::Frame,
                motion_kernel,
                profiler,
            );
            profiler.end(DecodeProfileStage::InterReconstruction);
            reconstruction.map_err(|error| PredictedSliceDecodeError::InterReconstruction {
                position: increment_position,
                error: error.error,
            })?;
            count = count.saturating_add(1);
        }
        address = u16::try_from(target).expect("row address fits u16");
    }
}

#[allow(clippy::too_many_arguments)]
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".iram1"))]
fn reconstruct_p_macroblock<Kernel: MotionCompensationKernel, Profiler: DecodeProfiler>(
    layout: FrameLayout,
    frame: &mut [u8],
    reference: &[u8],
    address: u16,
    motion: PFramePictureMotion,
    residuals: ResidualBlocks<'_>,
    dct_type: LumaDctType,
    motion_kernel: &mut Kernel,
    profiler: &mut Profiler,
) -> Result<(), crate::reconstruction::FramePredictionReconstructionError> {
    match motion {
        PFramePictureMotion::Ordinary(FramePictureMotion::Frame(vector)) => {
            reconstruct_frame_predicted_macroblock_profiled(
                layout,
                frame,
                FramePrediction::Forward { reference, vector },
                address,
                residuals,
                dct_type,
                motion_kernel,
                profiler,
            )
        }
        PFramePictureMotion::Ordinary(FramePictureMotion::Field(fields)) => {
            reconstruct_p_field_macroblock(
                layout,
                frame,
                FieldBasedFramePrediction::Forward(FieldPrediction {
                    reference,
                    top: FieldMotion {
                        source: fields[0].field,
                        vector: fields[0].vector,
                    },
                    bottom: FieldMotion {
                        source: fields[1].field,
                        vector: fields[1].vector,
                    },
                }),
                address,
                residuals,
                dct_type,
            )
        }
        PFramePictureMotion::DualPrime(motion) => reconstruct_p_field_macroblock(
            layout,
            frame,
            FieldBasedFramePrediction::DualPrime {
                same: FieldPrediction {
                    reference,
                    top: FieldMotion {
                        source: crate::FieldParity::Top,
                        vector: motion.same,
                    },
                    bottom: FieldMotion {
                        source: crate::FieldParity::Bottom,
                        vector: motion.same,
                    },
                },
                opposite: FieldPrediction {
                    reference,
                    top: FieldMotion {
                        source: crate::FieldParity::Bottom,
                        vector: motion.opposite_top,
                    },
                    bottom: FieldMotion {
                        source: crate::FieldParity::Top,
                        vector: motion.opposite_bottom,
                    },
                },
            },
            address,
            residuals,
            dct_type,
        ),
    }
}

fn reconstruct_p_field_macroblock(
    layout: FrameLayout,
    frame: &mut [u8],
    prediction: FieldBasedFramePrediction<'_>,
    address: u16,
    residuals: ResidualBlocks<'_>,
    dct_type: LumaDctType,
) -> Result<(), crate::reconstruction::FramePredictionReconstructionError> {
    match residuals {
        ResidualBlocks::Dense { blocks, .. } => reconstruct_field_predicted_frame_macroblock(
            layout, frame, prediction, address, blocks, dct_type,
        ),
        ResidualBlocks::Coded(blocks) => reconstruct_field_predicted_frame_macroblock_coded(
            layout, frame, prediction, address, blocks, dct_type,
        ),
    }
}

#[cfg(test)]
mod tests {
    use alloc::{vec, vec::Vec};

    use super::{
        CODED_BLOCK_PATTERN_LOOKUP, CODED_BLOCK_PATTERN_TABLE, CODED_BLOCK_PATTERNS,
        PREDICTED_MODE_LOOKUP, PREDICTED_MODE_TABLE, PREDICTED_MODES, decode_progressive_p_slice,
        read_frame_motion_type,
    };
    use crate::{
        AspectRatio, BitReader, DecodeError, DecodeLimits, FrameLayout, FrameRate,
        IntraDcPrecision, IntraQuantizerMatrix, MalformedKind, NonIntraQuantizerMatrix,
        PictureBlockCodingOptions, PictureCodingExtension, PictureCodingFlags, PictureStructure,
        QuantizerScaleType, SequenceParameters, StartCode, StartCodeUnit, StreamPosition,
        SyntaxContext, SyntaxField, macroblock::read_vlc, motion::FrameMotionType,
        parse_slice_header, vlc::assert_lookup_matches_scalar,
    };

    #[test]
    fn p_macroblock_lookups_match_scalar_tables_for_every_primary_prefix() {
        assert_lookup_matches_scalar(&PREDICTED_MODE_LOOKUP, PREDICTED_MODE_TABLE);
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

    fn read_literal<T: Copy>(code: u32, width: u8, table: &[crate::VlcEntry<T>]) -> T {
        let mut bits = FixtureBits::default();
        bits.push(code, width);
        let bytes = bits.finish();
        let mut reader = BitReader::new(&bytes);
        let value = read_vlc(&mut reader, 0, SyntaxField::MacroblockType, table)
            .expect("independent literal code is valid");
        assert_eq!(reader.position(), usize::from(width));
        value
    }

    #[allow(clippy::unreadable_literal)]
    #[test]
    fn matches_all_seven_literal_p_macroblock_modes() {
        let literals = [
            (0b1, 1, (false, true, true, false)),
            (0b01, 2, (false, false, true, false)),
            (0b001, 3, (false, true, false, false)),
            (0b00011, 5, (false, false, false, true)),
            (0b00010, 5, (true, true, true, false)),
            (0b00001, 5, (true, false, true, false)),
            (0b000001, 6, (true, false, false, true)),
        ];
        for (code, width, expected) in literals {
            let mode = read_literal(code, width, PREDICTED_MODES);
            assert_eq!(
                (mode.quantizer, mode.forward, mode.pattern, mode.intra),
                expected
            );
        }
    }

    #[test]
    fn classifies_every_frame_motion_type_at_its_controlling_bits() {
        for (value, expected) in [(1, FrameMotionType::Field), (2, FrameMotionType::Frame)] {
            let bytes = [value << 6];
            let mut reader = BitReader::new(&bytes);
            assert_eq!(read_frame_motion_type(&mut reader, 100), Ok(expected));
            assert_eq!(reader.position(), 2);
        }

        let mut reserved = BitReader::new(&[0]);
        assert!(matches!(
            read_frame_motion_type(&mut reserved, 100),
            Err(DecodeError::Malformed(crate::MalformedError {
                position: StreamPosition {
                    byte_offset: 100,
                    bit_offset: 0
                },
                context: SyntaxContext::Macroblock,
                kind: MalformedKind::ReservedValue {
                    field: SyntaxField::MotionType,
                    value: 0
                }
            }))
        ));

        let mut p_dual_prime = BitReader::new(&[0b1100_0000]);
        assert_eq!(
            read_frame_motion_type(&mut p_dual_prime, 100),
            Ok(FrameMotionType::DualPrime)
        );
        assert_eq!(p_dual_prime.position(), 2);
    }

    #[allow(clippy::unreadable_literal)]
    #[test]
    fn matches_every_literal_coded_block_pattern() {
        let literals = [
            (0b111, 3, 60),
            (0b1101, 4, 4),
            (0b1100, 4, 8),
            (0b1011, 4, 16),
            (0b1010, 4, 32),
            (0b10011, 5, 12),
            (0b10010, 5, 48),
            (0b10001, 5, 20),
            (0b10000, 5, 40),
            (0b01111, 5, 28),
            (0b01110, 5, 44),
            (0b01101, 5, 52),
            (0b01100, 5, 56),
            (0b01011, 5, 1),
            (0b01010, 5, 61),
            (0b01001, 5, 2),
            (0b01000, 5, 62),
            (0b001111, 6, 24),
            (0b001110, 6, 36),
            (0b001101, 6, 3),
            (0b001100, 6, 63),
            (0b0010111, 7, 5),
            (0b0010110, 7, 9),
            (0b0010101, 7, 17),
            (0b0010100, 7, 33),
            (0b0010011, 7, 6),
            (0b0010010, 7, 10),
            (0b0010001, 7, 18),
            (0b0010000, 7, 34),
            (0b00011111, 8, 7),
            (0b00011110, 8, 11),
            (0b00011101, 8, 19),
            (0b00011100, 8, 35),
            (0b00011011, 8, 13),
            (0b00011010, 8, 49),
            (0b00011001, 8, 21),
            (0b00011000, 8, 41),
            (0b00010111, 8, 14),
            (0b00010110, 8, 50),
            (0b00010101, 8, 22),
            (0b00010100, 8, 42),
            (0b00010011, 8, 15),
            (0b00010010, 8, 51),
            (0b00010001, 8, 23),
            (0b00010000, 8, 43),
            (0b00001111, 8, 25),
            (0b00001110, 8, 37),
            (0b00001101, 8, 26),
            (0b00001100, 8, 38),
            (0b00001011, 8, 29),
            (0b00001010, 8, 45),
            (0b00001001, 8, 53),
            (0b00001000, 8, 57),
            (0b00000111, 8, 30),
            (0b00000110, 8, 46),
            (0b00000101, 8, 54),
            (0b00000100, 8, 58),
            (0b000000111, 9, 31),
            (0b000000110, 9, 47),
            (0b000000101, 9, 55),
            (0b000000100, 9, 59),
            (0b000000011, 9, 27),
            (0b000000010, 9, 39),
        ];
        assert_eq!(literals.len(), 63);
        for (code, width, expected) in literals {
            assert_eq!(read_literal(code, width, CODED_BLOCK_PATTERNS), expected);
        }
    }

    #[test]
    fn reconstructs_an_interior_skipped_macroblock_with_zero_motion() {
        let parameters = SequenceParameters {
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
        };
        let layout = FrameLayout::for_sequence(parameters, DecodeLimits::default())
            .expect("48 by 16 fixture fits");
        let mut bits = FixtureBits::default();
        bits.push(8, 5);
        bits.push(0, 1);
        bits.push(1, 1);
        bits.push(0b001, 3);
        bits.push(1, 1);
        bits.push(1, 1);
        bits.push(0b011, 3); // increment two synthesizes address one
        bits.push(0b001, 3);
        bits.push(1, 1);
        bits.push(1, 1);
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 1,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 16).expect("fixture slice header");
        let coding = PictureCodingExtension {
            position: StreamPosition::byte(0),
            f_code: [[1, 1], [15, 15]],
            intra_dc_precision: IntraDcPrecision::EightBit,
            picture_structure: PictureStructure::Frame,
            flags: PictureCodingFlags::from_test_bits((1 << 1) | (1 << 7) | (1 << 8)),
            composite_display: None,
        };
        let reference = vec![77; layout.allocation_len()];
        let mut frame = vec![0; layout.allocation_len()];
        let decoded = decode_progressive_p_slice(
            unit,
            slice,
            layout,
            &IntraQuantizerMatrix::DEFAULT,
            &NonIntraQuantizerMatrix::DEFAULT,
            QuantizerScaleType::Linear,
            PictureBlockCodingOptions::DEFAULT,
            coding,
            &mut frame,
            &reference,
        )
        .expect("two coded macroblocks may surround one skipped macroblock");
        assert_eq!(
            (
                decoded.first_macroblock_address,
                decoded.last_macroblock_address
            ),
            (0, 2)
        );
        assert_eq!(decoded.macroblock_count, 3);
        assert_eq!(frame, reference);
    }

    #[test]
    fn reconstructs_literal_frame_dual_prime_and_reports_anchor_usage() {
        let parameters = SequenceParameters {
            position: StreamPosition::byte(0),
            width: 16,
            height: 48,
            bit_rate_value: 1,
            vbv_buffer_size_value: 1,
            intra_quantizer_matrix: IntraQuantizerMatrix::DEFAULT,
            non_intra_quantizer_matrix: NonIntraQuantizerMatrix::DEFAULT,
            aspect_ratio: AspectRatio::Ratio4By3,
            progressive_sequence: false,
            frame_rate: FrameRate::Fps25,
            frame_rate_extension_n: 0,
            frame_rate_extension_d: 0,
            low_delay: false,
        };
        let layout = FrameLayout::for_sequence(parameters, DecodeLimits::default())
            .expect("16 by 48 fixture fits");
        let mut bits = FixtureBits::default();
        bits.push(8, 5); // quantiser_scale_code
        bits.push(0, 1); // extra_bit_slice
        bits.push(1, 1); // macroblock_address_increment = 1, Table B.1
        bits.push(0b001, 3); // forward motion, no pattern, Table B.3
        bits.push(0b11, 2); // dual-prime frame_motion_type, Table 6-17
        bits.push(1, 1); // horizontal motion_code = 0, Table B.10
        bits.push(0, 1); // horizontal dmvector = 0, Table B.11
        bits.push(1, 1); // vertical motion_code = 0, Table B.10
        bits.push(0, 1); // vertical dmvector = 0, Table B.11
        let payload = bits.finish();
        let unit = StartCodeUnit {
            start_code: StartCode {
                prefix_offset: 96,
                code: 2,
                payload_offset: 100,
            },
            payload: &payload,
        };
        let slice = parse_slice_header(unit, 48).expect("literal second-row slice header");
        let coding = PictureCodingExtension {
            position: StreamPosition::byte(0),
            f_code: [[1, 1], [15, 15]],
            intra_dc_precision: IntraDcPrecision::EightBit,
            picture_structure: PictureStructure::Frame,
            flags: PictureCodingFlags::from_test_bits(1), // top_field_first
            composite_display: None,
        };
        let mut reference = vec![0_u8; layout.allocation_len()];
        for y in 0..usize::from(layout.coded_height) {
            let value = if y.is_multiple_of(2) { 10 } else { 30 };
            reference[y * layout.y_stride..y * layout.y_stride + 16].fill(value);
        }
        for plane_offset in [layout.cb_offset, layout.cr_offset] {
            for y in 0..usize::from(layout.coded_height) / 2 {
                let value = if y.is_multiple_of(2) { 10 } else { 30 };
                reference[plane_offset + y * layout.chroma_stride
                    ..plane_offset + y * layout.chroma_stride + 8]
                    .fill(value);
            }
        }
        let mut frame = vec![0; layout.allocation_len()];

        let decoded = decode_progressive_p_slice(
            unit,
            slice,
            layout,
            &IntraQuantizerMatrix::DEFAULT,
            &NonIntraQuantizerMatrix::DEFAULT,
            QuantizerScaleType::Linear,
            PictureBlockCodingOptions::DEFAULT,
            coding,
            &mut frame,
            &reference,
        )
        .expect("literal frame dual-prime macroblock decodes");

        assert_eq!(decoded.first_macroblock_address, 1);
        assert_eq!(decoded.last_macroblock_address, 1);
        assert_eq!(decoded.macroblock_count, 1);
        assert_eq!(decoded.dual_prime_macroblock_count, 1);
        for y in 16..32 {
            assert_eq!(
                &frame[y * layout.y_stride..y * layout.y_stride + 16],
                &[20; 16]
            );
        }
        for plane_offset in [layout.cb_offset, layout.cr_offset] {
            for y in 8..16 {
                assert_eq!(
                    &frame[plane_offset + y * layout.chroma_stride
                        ..plane_offset + y * layout.chroma_stride + 8],
                    &[20; 8]
                );
            }
        }
    }
}
