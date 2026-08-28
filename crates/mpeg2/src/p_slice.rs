//! Frame-picture P macroblock and slice reconstruction from
//! ITU-T H.262 (02/2000), clauses 6.2.5 through 6.2.6, 7.2, 7.6.3,
//! 7.6.6, and Annex B Tables B.1, B.3, B.9, B.10, and B.14.

use crate::{
    BitReader, DecodeError, FrameLayout, FrameStorageError, InterMacroblockReconstructionError,
    IntraMacroblockReconstructionError, IntraQuantizerMatrix, InverseQuantizationError,
    MalformedError, MalformedKind, NonIntraQuantizerMatrix, PictureBlockCodingOptions,
    PictureCodingExtension, QuantizerScaleType, SliceHeader, SpatialBlock, StartCodeUnit,
    StreamPosition, SyntaxContext, SyntaxField, VlcEntry,
    dc::intra_dc_predictor_reset_value,
    decode_non_intra_block,
    intra_macroblock::{
        IntraMacroblockContext, IntraMacroblockDecodeError,
        decode_and_reconstruct_intra_macroblock_with_dct_type,
    },
    inverse_dct_non_intra, inverse_quantize_non_intra_block,
    macroblock::{address_range_error, read_address_increment, read_vlc, skip_to_macroblock},
    motion::{
        FrameDualPrimeMotion, FrameMotionFCode, FrameMotionType, FramePictureMotion,
        MotionDirection, MotionVector, PmvState, consume_concealment_motion_vector,
        consume_frame_dual_prime_motion, consume_frame_picture_motion,
    },
    reconstruction::{
        FieldBasedFramePrediction, FieldMotion, FieldPrediction, FramePrediction, LumaDctType,
        reconstruct_field_predicted_frame_macroblock,
        reconstruct_frame_predicted_macroblock_with_dct_type, validate_frame_len,
    },
    sequence::{read_bool, read_u8},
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

/// Summary of one reconstructed predicted slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DecodedPredictedSlice {
    /// First explicitly coded macroblock address.
    pub first_macroblock_address: u16,
    /// Last reconstructed coded macroblock address.
    pub last_macroblock_address: u16,
    /// Coded and skipped macroblocks reconstructed by the slice.
    pub macroblock_count: u16,
    /// Effective quantizer scale after the final coded macroblock.
    pub quantizer_scale_code: u8,
    /// Payload-relative bit position after the final macroblock.
    pub next_bit_offset: usize,
    /// Dual-prime macroblocks reconstructed by this slice.
    pub dual_prime_macroblock_count: u16,
}

/// Failure while decoding or reconstructing one predicted slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PredictedSliceDecodeError {
    /// Invalid or incomplete syntax.
    Syntax(DecodeError),
    /// A B macroblock demanded forward prediction without a past anchor.
    ForwardReferenceUnavailable {
        /// Position of the macroblock mode that selected forward prediction.
        position: StreamPosition,
    },
    /// Invalid quantizer scale during inverse quantization.
    InverseQuantization(InverseQuantizationError),
    /// Current-frame storage cannot hold the validated frame layout.
    FrameStorage(FrameStorageError),
    /// Intra macroblock reconstruction failed.
    IntraReconstruction(IntraMacroblockReconstructionError),
    /// Inter reconstruction failed at the macroblock's motion source.
    InterReconstruction {
        /// Syntax position selecting the prediction.
        position: StreamPosition,
        /// Checked reconstruction failure.
        error: InterMacroblockReconstructionError,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PredictedSliceStart {
    pub position: StreamPosition,
    pub address: u16,
    pub next_bit_offset: usize,
}

pub(crate) fn parse_predicted_slice_start(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    layout: FrameLayout,
) -> Result<PredictedSliceStart, DecodeError> {
    let width = layout.coded_width / 16;
    let height = layout.coded_height / 16;
    if slice.macroblock_row >= height {
        return Err(address_range_error(
            slice.position,
            0,
            u32::from(height - 1),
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
        address: u16::try_from(address).expect("validated macroblock address fits u16"),
        next_bit_offset: reader.position(),
    })
}

impl From<DecodeError> for PredictedSliceDecodeError {
    fn from(value: DecodeError) -> Self {
        Self::Syntax(value)
    }
}
impl From<InverseQuantizationError> for PredictedSliceDecodeError {
    fn from(value: InverseQuantizationError) -> Self {
        Self::InverseQuantization(value)
    }
}
impl From<IntraMacroblockReconstructionError> for PredictedSliceDecodeError {
    fn from(value: IntraMacroblockReconstructionError) -> Self {
        Self::IntraReconstruction(value)
    }
}
impl From<FrameStorageError> for PredictedSliceDecodeError {
    fn from(error: FrameStorageError) -> Self {
        Self::FrameStorage(error)
    }
}

impl From<IntraMacroblockDecodeError> for PredictedSliceDecodeError {
    fn from(error: IntraMacroblockDecodeError) -> Self {
        match error {
            IntraMacroblockDecodeError::Syntax(error) => Self::Syntax(error),
            IntraMacroblockDecodeError::InverseQuantization(error) => {
                Self::InverseQuantization(error)
            }
            IntraMacroblockDecodeError::Reconstruction(error) => Self::IntraReconstruction(error),
        }
    }
}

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
    let start = parse_predicted_slice_start(unit, slice, layout)?;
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

pub(crate) fn read_frame_motion_type(
    reader: &mut BitReader<'_>,
    base_offset: u64,
) -> Result<FrameMotionType, DecodeError> {
    let position = StreamPosition::from_relative_bits(base_offset, reader.position());
    let value = read_u8(reader, 2, base_offset, SyntaxContext::Macroblock)?;
    match value {
        1 => Ok(FrameMotionType::Field),
        2 => Ok(FrameMotionType::Frame),
        3 => Ok(FrameMotionType::DualPrime),
        _ => Err(MalformedError {
            position,
            context: SyntaxContext::Macroblock,
            kind: MalformedKind::ReservedValue {
                field: SyntaxField::MotionType,
                value: u32::from(value),
            },
        }
        .into()),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PFramePictureMotion {
    Ordinary(FramePictureMotion),
    DualPrime(FrameDualPrimeMotion),
}

pub(crate) fn read_luma_dct_type(
    reader: &mut BitReader<'_>,
    base_offset: u64,
    present: bool,
) -> Result<LumaDctType, DecodeError> {
    if present && read_bool(reader, base_offset, SyntaxContext::Macroblock)? {
        Ok(LumaDctType::Field)
    } else {
        Ok(LumaDctType::Frame)
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn decode_prepared_progressive_p_slice(
    unit: StartCodeUnit<'_>,
    slice: SliceHeader,
    start: PredictedSliceStart,
    context: PredictedSliceContext<'_>,
    frame: &mut [u8],
    reference: &[u8],
) -> Result<DecodedPredictedSlice, PredictedSliceDecodeError> {
    let PredictedSliceContext {
        layout,
        intra_matrix,
        non_intra_matrix,
        scale_type,
        options,
        coding,
    } = context;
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
        let mode = read_vlc(
            &mut reader,
            base_offset,
            SyntaxField::MacroblockType,
            PREDICTED_MODES,
        )?;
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
            if coding.flags.concealment_motion_vectors() {
                let f_code = required_forward_f_code(
                    coding,
                    StreamPosition::from_relative_bits(base_offset, reader.position()),
                )?;
                let next = consume_concealment_motion_vector(
                    unit,
                    reader.position(),
                    f_code,
                    &mut draft_pmv,
                )?;
                reader = reader_at(unit, next)?;
            } else {
                draft_pmv.reset();
            }
            let next_bit_offset = decode_and_reconstruct_intra_macroblock_with_dct_type(
                IntraMacroblockContext {
                    layout,
                    matrix: intra_matrix,
                    quantizer_scale_code: draft_quantizer_scale_code,
                    scale_type,
                    options,
                    picture_structure: crate::PictureStructure::Frame,
                },
                unit,
                reader.position(),
                address,
                &mut draft_dc_predictors,
                frame,
                dct_type,
            )?;
            reader = reader_at(unit, next_bit_offset)?;
        } else {
            draft_dc_predictors = [reset; 3];
            let motion_position =
                StreamPosition::from_relative_bits(base_offset, reader.position());
            let motion = if mode.forward {
                let f_code = required_forward_f_code(coding, motion_position)?;
                let (motion, next) = match motion_type {
                    FrameMotionType::Frame | FrameMotionType::Field => {
                        let (motion, next) = consume_frame_picture_motion(
                            unit,
                            reader.position(),
                            MotionDirection::Forward,
                            f_code,
                            motion_type,
                            &mut draft_pmv,
                        )?;
                        (PFramePictureMotion::Ordinary(motion), next)
                    }
                    FrameMotionType::DualPrime => {
                        let (motion, next) = consume_frame_dual_prime_motion(
                            unit,
                            reader.position(),
                            f_code,
                            coding.flags.top_field_first(),
                            &mut draft_pmv,
                        )?;
                        (PFramePictureMotion::DualPrime(motion), next)
                    }
                };
                reader = reader_at(unit, next)?;
                motion
            } else {
                draft_pmv.reset();
                PFramePictureMotion::Ordinary(FramePictureMotion::Frame(MotionVector::default()))
            };
            let pattern = if mode.pattern {
                read_vlc(
                    &mut reader,
                    base_offset,
                    SyntaxField::CodedBlockPattern,
                    CODED_BLOCK_PATTERNS,
                )?
            } else {
                0
            };
            let mut residuals = zero_residuals;
            for (index, residual) in residuals.iter_mut().enumerate() {
                if pattern & (1 << (5 - index)) != 0 {
                    let block = decode_non_intra_block(unit, reader.position(), options.scan)?;
                    reader = reader_at(unit, block.next_bit_offset)?;
                    let coefficients = inverse_quantize_non_intra_block(
                        &block,
                        draft_quantizer_scale_code,
                        non_intra_matrix,
                        scale_type,
                    )?;
                    *residual = inverse_dct_non_intra(&coefficients);
                }
            }
            reconstruct_p_macroblock(
                layout, frame, reference, address, motion, &residuals, dct_type,
            )
            .map_err(|error| PredictedSliceDecodeError::InterReconstruction {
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
        for skipped in (u32::from(address) + 1)..target {
            let skipped = u16::try_from(skipped).expect("row address fits u16");
            dc_predictors = [reset; 3];
            pmv.reset();
            reconstruct_p_macroblock(
                layout,
                frame,
                reference,
                skipped,
                PFramePictureMotion::Ordinary(FramePictureMotion::Frame(MotionVector::default())),
                &zero_residuals,
                LumaDctType::Frame,
            )
            .map_err(|error| PredictedSliceDecodeError::InterReconstruction {
                position: increment_position,
                error: error.error,
            })?;
            count = count.saturating_add(1);
        }
        address = u16::try_from(target).expect("row address fits u16");
    }
}

fn reconstruct_p_macroblock(
    layout: FrameLayout,
    frame: &mut [u8],
    reference: &[u8],
    address: u16,
    motion: PFramePictureMotion,
    residuals: &[SpatialBlock; 6],
    dct_type: LumaDctType,
) -> Result<(), crate::reconstruction::FramePredictionReconstructionError> {
    match motion {
        PFramePictureMotion::Ordinary(FramePictureMotion::Frame(vector)) => {
            reconstruct_frame_predicted_macroblock_with_dct_type(
                layout,
                frame,
                FramePrediction::Forward { reference, vector },
                address,
                residuals,
                dct_type,
            )
        }
        PFramePictureMotion::Ordinary(FramePictureMotion::Field(fields)) => {
            reconstruct_field_predicted_frame_macroblock(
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
        PFramePictureMotion::DualPrime(motion) => reconstruct_field_predicted_frame_macroblock(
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

pub(crate) fn required_forward_f_code(
    coding: PictureCodingExtension,
    position: StreamPosition,
) -> Result<FrameMotionFCode, DecodeError> {
    FrameMotionFCode::new(coding.f_code[0][0], coding.f_code[0][1]).ok_or_else(|| {
        MalformedError {
            position,
            context: SyntaxContext::MotionVector,
            kind: MalformedKind::ValueOutOfRange {
                field: SyntaxField::FCode,
                minimum: 1,
                maximum: 9,
                actual: u32::from(if coding.f_code[0][0] == 15 {
                    coding.f_code[0][0]
                } else {
                    coding.f_code[0][1]
                }),
            },
        }
        .into()
    })
}

pub(crate) fn reader_at(
    unit: StartCodeUnit<'_>,
    bit_offset: usize,
) -> Result<BitReader<'_>, DecodeError> {
    let mut reader = BitReader::new(unit.payload);
    skip_to_macroblock(&mut reader, bit_offset, unit.start_code.payload_offset)?;
    Ok(reader)
}

#[cfg(test)]
mod tests {
    use alloc::{vec, vec::Vec};

    use super::{
        CODED_BLOCK_PATTERNS, PREDICTED_MODES, decode_progressive_p_slice, read_frame_motion_type,
    };
    use crate::{
        AspectRatio, BitReader, DecodeError, DecodeLimits, FrameLayout, FrameRate,
        IntraDcPrecision, IntraQuantizerMatrix, MalformedKind, NonIntraQuantizerMatrix,
        PictureBlockCodingOptions, PictureCodingExtension, PictureCodingFlags, PictureStructure,
        QuantizerScaleType, SequenceParameters, StartCode, StartCodeUnit, StreamPosition,
        SyntaxContext, SyntaxField, macroblock::read_vlc, motion::FrameMotionType,
        parse_slice_header,
    };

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
