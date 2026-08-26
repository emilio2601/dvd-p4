//! Intra-block inverse quantisation from ITU-T H.262 (02/2000),
//! clauses 4.1, 6.3.11, and 7.4.1 through 7.4.5, including Tables 7-4
//! and 7-6.

use crate::{IntraBlock, IntraQuantizerMatrix};

const INTRA_DC_MULTIPLIER_8_BIT: i32 = 8;
const MIN_RECONSTRUCTED_COEFFICIENT: i32 = -2048;
const MAX_RECONSTRUCTED_COEFFICIENT: i32 = 2047;

/// One reconstructed intra block after inverse quantisation and mismatch control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InverseQuantizedIntraBlock {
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
/// The supported subset fixes `intra_dc_precision` to zero and `q_scale_type`
/// to zero. Consequently DC is multiplied by eight independently of the
/// matrix, while every AC coefficient uses a linear quantizer scale equal to
/// twice `quantizer_scale_code`. Rust signed integer division has the
/// truncation-toward-zero behavior required by H.262 clause 4.1.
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
    if !(1..=31).contains(&quantizer_scale_code) {
        return Err(InverseQuantizationError {
            quantizer_scale_code,
        });
    }

    let quantizer_scale = i32::from(quantizer_scale_code) * 2;
    let weights = matrix.raster_order();
    let mut coefficients = [0_i16; 64];
    for (index, output) in coefficients.iter_mut().enumerate() {
        let quantized = i32::from(block.coefficients[index]);
        let reconstructed = if index == 0 {
            quantized * INTRA_DC_MULTIPLIER_8_BIT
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
