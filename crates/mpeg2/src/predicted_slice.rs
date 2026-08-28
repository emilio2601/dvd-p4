//! Shared syntax and error infrastructure for P/B frame and field slices.

use crate::{
    BitReader, DecodeError, FrameLayout, FrameStorageError, InterMacroblockReconstructionError,
    IntraMacroblockReconstructionError, InverseQuantizationError, MalformedError, MalformedKind,
    PictureCodingExtension, SliceHeader, StartCodeUnit, StreamPosition, SyntaxContext, SyntaxField,
    intra_macroblock::IntraMacroblockDecodeError,
    macroblock::{address_range_error, read_address_increment, skip_to_macroblock},
    motion::{FrameMotionFCode, FrameMotionType},
    reconstruction::LumaDctType,
    sequence::{read_bool, read_u8},
};

/// Summary of one reconstructed predicted slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DecodedPredictedSlice {
    pub(crate) first_macroblock_address: u16,
    pub(crate) last_macroblock_address: u16,
    pub(crate) macroblock_count: u16,
    pub(crate) quantizer_scale_code: u8,
    pub(crate) next_bit_offset: usize,
    pub(crate) dual_prime_macroblock_count: u16,
}

/// Failure while decoding or reconstructing one predicted frame or field slice.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PredictedSliceDecodeError {
    /// Invalid or incomplete syntax.
    Syntax(DecodeError),
    /// A macroblock demanded forward prediction without a usable past anchor.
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
    pub(crate) position: StreamPosition,
    pub(crate) address: u16,
    pub(crate) next_bit_offset: usize,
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
