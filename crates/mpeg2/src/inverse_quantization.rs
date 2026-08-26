//! Intra-block inverse quantisation from ITU-T H.262 (02/2000),
//! clauses 4.1, 6.3.11, and 7.4.1 through 7.4.5, including Tables 7-4
//! and 7-6.

use crate::{
    IntraBlock, IntraDcPrecision, IntraQuantizerMatrix, NonIntraBlock, NonIntraQuantizerMatrix,
};

const MIN_RECONSTRUCTED_COEFFICIENT: i32 = -2048;
const MAX_RECONSTRUCTED_COEFFICIENT: i32 = 2047;
const NON_LINEAR_QUANTIZER_SCALE: [i32; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 18, 20, 22, 24, 28, 32, 36, 40, 44, 48, 52, 56, 64,
    72, 80, 88, 96, 104, 112,
];

/// Mapping from a five-bit quantizer scale code to its arithmetic scale.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuantizerScaleType {
    /// Linear mapping: twice the non-zero scale code.
    Linear,
    /// Non-linear mapping from H.262 Table 7-6.
    NonLinear,
}

/// One reconstructed intra block after inverse quantisation and mismatch control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InverseQuantizedIntraBlock {
    /// Reconstructed coefficients in row-major 8-by-8 raster order.
    pub coefficients: [i16; 64],
}

/// One reconstructed non-intra block after inverse quantisation and mismatch control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InverseQuantizedNonIntraBlock {
    /// Reconstructed coefficients in row-major 8-by-8 raster order.
    pub coefficients: [i16; 64],
}

/// A quantizer scale code outside the five-bit non-zero MPEG-2 interval.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InverseQuantizationError {
    /// Supplied quantizer scale code; legal values are 1 through 31 inclusive.
    pub quantizer_scale_code: u8,
}

/// Inverse-quantizes one supported-subset intra block.
///
/// This compatibility entry point uses the default intra matrix. See
/// [`inverse_quantize_intra_block_with_matrix`] for sequence-signalled weights.
///
/// The input is borrowed and remains unchanged on both success and failure.
///
/// # Errors
///
/// Returns [`InverseQuantizationError`] when `quantizer_scale_code` is zero or
/// greater than 31.
pub fn inverse_quantize_intra_block(
    block: &IntraBlock,
    quantizer_scale_code: u8,
) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
    inverse_quantize_intra_block_with_matrix(
        block,
        quantizer_scale_code,
        &IntraQuantizerMatrix::DEFAULT,
    )
}

/// Inverse-quantizes one supported-subset intra block with validated weights.
///
/// This compatibility entry point fixes `intra_dc_precision` and `q_scale_type`
/// to zero. Consequently DC is multiplied by eight independently of the matrix,
/// while every AC coefficient uses a linear quantizer scale equal to twice
/// `quantizer_scale_code`. Rust signed integer division has the truncation-
/// toward-zero behavior required by H.262 clause 4.1.
///
/// The scalar loop is the portable correctness reference for future optimized
/// kernels. The input block and matrix remain unchanged on success or failure.
///
/// # Errors
///
/// Returns [`InverseQuantizationError`] when `quantizer_scale_code` is zero or
/// greater than 31.
pub fn inverse_quantize_intra_block_with_matrix(
    block: &IntraBlock,
    quantizer_scale_code: u8,
    matrix: &IntraQuantizerMatrix,
) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
    inverse_quantize_intra_block_with_quantization(
        block,
        quantizer_scale_code,
        matrix,
        QuantizerScaleType::Linear,
    )
}

/// Inverse-quantizes an intra block with validated matrix and scale controls.
///
/// This compatibility entry point uses eight-bit intra DC precision. See
/// [`inverse_quantize_intra_block_with_precision_and_quantization`] for
/// picture-signalled precision.
///
/// # Errors
///
/// Returns [`InverseQuantizationError`] when `quantizer_scale_code` is zero or
/// greater than 31.
pub fn inverse_quantize_intra_block_with_quantization(
    block: &IntraBlock,
    quantizer_scale_code: u8,
    matrix: &IntraQuantizerMatrix,
    scale_type: QuantizerScaleType,
) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
    inverse_quantize_intra_block_with_precision_and_quantization(
        block,
        quantizer_scale_code,
        matrix,
        scale_type,
        IntraDcPrecision::EightBit,
    )
}

/// Inverse-quantizes an intra block with all supported quantization controls.
///
/// DC uses the multiplier selected by `intra_dc_precision` in ITU-T H.262
/// (02/2000), second edition, Table 7-4: eight, four, two, or one. Matrix and
/// quantizer-scale controls apply only to AC coefficients. The scalar loop is
/// the portable correctness reference for future optimized kernels.
///
/// # Errors
///
/// Returns [`InverseQuantizationError`] when `quantizer_scale_code` is zero or
/// greater than 31.
pub fn inverse_quantize_intra_block_with_precision_and_quantization(
    block: &IntraBlock,
    quantizer_scale_code: u8,
    matrix: &IntraQuantizerMatrix,
    scale_type: QuantizerScaleType,
    precision: IntraDcPrecision,
) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
    if !(1..=31).contains(&quantizer_scale_code) {
        return Err(InverseQuantizationError {
            quantizer_scale_code,
        });
    }

    let quantizer_scale = match scale_type {
        QuantizerScaleType::Linear => i32::from(quantizer_scale_code) * 2,
        QuantizerScaleType::NonLinear => {
            NON_LINEAR_QUANTIZER_SCALE[usize::from(quantizer_scale_code)]
        }
    };
    let weights = matrix.raster_order();
    let intra_dc_multiplier = 8_i32 >> precision.syntax_value();
    let mut coefficients = [0_i16; 64];
    for (index, output) in coefficients.iter_mut().enumerate() {
        let quantized = i32::from(block.coefficients[index]);
        let reconstructed = if index == 0 {
            quantized * intra_dc_multiplier
        } else {
            quantized * i32::from(weights[index]) * quantizer_scale * 2 / 32
        };
        let saturated =
            reconstructed.clamp(MIN_RECONSTRUCTED_COEFFICIENT, MAX_RECONSTRUCTED_COEFFICIENT);
        *output = i16::try_from(saturated).unwrap_or_default();
    }

    let sum = coefficients
        .iter()
        .map(|&value| i32::from(value))
        .sum::<i32>();
    if sum & 1 == 0 {
        let coefficient_63 = coefficients[63];
        coefficients[63] = if coefficient_63 & 1 == 0 {
            coefficient_63 + 1
        } else {
            coefficient_63 - 1
        };
    }

    Ok(InverseQuantizedIntraBlock { coefficients })
}

/// Inverse-quantizes one non-intra block with its validated matrix and scale.
///
/// # Errors
///
/// Returns [`InverseQuantizationError`] for a scale code outside 1 through 31.
pub fn inverse_quantize_non_intra_block(
    block: &NonIntraBlock,
    quantizer_scale_code: u8,
    matrix: &NonIntraQuantizerMatrix,
    scale_type: QuantizerScaleType,
) -> Result<InverseQuantizedNonIntraBlock, InverseQuantizationError> {
    if !(1..=31).contains(&quantizer_scale_code) {
        return Err(InverseQuantizationError {
            quantizer_scale_code,
        });
    }
    let quantizer_scale = match scale_type {
        QuantizerScaleType::Linear => i32::from(quantizer_scale_code) * 2,
        QuantizerScaleType::NonLinear => {
            NON_LINEAR_QUANTIZER_SCALE[usize::from(quantizer_scale_code)]
        }
    };
    let weights = matrix.raster_order();
    let mut coefficients = [0_i16; 64];
    for (index, output) in coefficients.iter_mut().enumerate() {
        let quantized = i32::from(block.coefficients[index]);
        let sign = quantized.signum();
        let reconstructed =
            (2 * quantized + sign) * i32::from(weights[index]) * quantizer_scale / 32;
        let saturated =
            reconstructed.clamp(MIN_RECONSTRUCTED_COEFFICIENT, MAX_RECONSTRUCTED_COEFFICIENT);
        *output = i16::try_from(saturated).unwrap_or_default();
    }
    let sum = coefficients
        .iter()
        .map(|&value| i32::from(value))
        .sum::<i32>();
    if sum & 1 == 0 {
        let coefficient_63 = coefficients[63];
        coefficients[63] = if coefficient_63 & 1 == 0 {
            coefficient_63 + 1
        } else {
            coefficient_63 - 1
        };
    }
    Ok(InverseQuantizedNonIntraBlock { coefficients })
}
