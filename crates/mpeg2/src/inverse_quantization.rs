//! Intra-block inverse quantisation from ITU-T H.262 (02/2000),
//! clauses 4.1, 6.3.11, and 7.4.1 through 7.4.5, including Tables 7-4
//! and 7-6.

use crate::{
    IntraBlock, IntraDcPrecision, IntraQuantizerMatrix, NonIntraBlock, NonIntraQuantizerMatrix,
};

const MIN_RECONSTRUCTED_COEFFICIENT: i32 = -2048;
const MAX_RECONSTRUCTED_COEFFICIENT: i32 = 2047;
#[cfg_attr(target_os = "espidf", allow(unsafe_code))]
#[cfg_attr(target_os = "espidf", unsafe(link_section = ".dram1"))]
static NON_LINEAR_QUANTIZER_SCALE: [i32; 32] = [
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

impl QuantizerScaleType {
    /// Resolves a coded five-bit quantizer scale through the selected mapping.
    ///
    /// # Errors
    ///
    /// Returns [`InverseQuantizationError`] when `code` is zero or greater
    /// than 31.
    pub fn resolve(self, code: u8) -> Result<i32, InverseQuantizationError> {
        if !(1..=31).contains(&code) {
            return Err(InverseQuantizationError {
                quantizer_scale_code: code,
            });
        }
        Ok(match self {
            Self::Linear => i32::from(code) * 2,
            Self::NonLinear => NON_LINEAR_QUANTIZER_SCALE[usize::from(code)],
        })
    }
}

/// One reconstructed intra block after inverse quantisation and mismatch control.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InverseQuantizedIntraBlock {
    /// Reconstructed coefficients in row-major 8-by-8 raster order.
    pub coefficients: [i16; 64],
}

/// One reconstructed non-intra block after inverse quantisation and mismatch control.
#[repr(C, align(16))]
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

/// Complete picture-level controls for intra-block inverse quantization.
#[derive(Clone, Copy, Debug)]
pub struct IntraQuantizationSettings<'a> {
    /// Validated sequence or picture intra quantizer matrix.
    pub matrix: &'a IntraQuantizerMatrix,
    /// Mapping from the coded quantizer scale to its arithmetic value.
    pub scale_type: QuantizerScaleType,
    /// Picture-signalled intra DC precision.
    pub dc_precision: IntraDcPrecision,
}

impl Default for IntraQuantizationSettings<'_> {
    fn default() -> Self {
        Self {
            matrix: &IntraQuantizerMatrix::DEFAULT,
            scale_type: QuantizerScaleType::Linear,
            dc_precision: IntraDcPrecision::EightBit,
        }
    }
}

/// Pluggable inverse-quantization kernel.
///
/// Platform implementations must match [`inverse_quantize_intra_block`]
/// and [`inverse_quantize_non_intra_block`] exactly. The portable scalar
/// implementation remains the correctness oracle.
pub trait InverseQuantizationKernel {
    /// Announces the matrices that subsequent block calls will use.
    ///
    /// The decoder invokes this once at each slice boundary. The default is a
    /// no-op; platform kernels may use it to move exact matrix-change checks
    /// out of per-block hot paths. Block entry points must remain correct when
    /// called without this hint.
    fn prepare_matrices(
        &mut self,
        _intra: &IntraQuantizerMatrix,
        _non_intra: &NonIntraQuantizerMatrix,
    ) {
    }

    /// Reconstructs one intra block, including saturation and mismatch control.
    ///
    /// # Errors
    ///
    /// Returns [`InverseQuantizationError`] for an invalid quantizer scale code.
    fn inverse_quantize_intra(
        &mut self,
        block: &IntraBlock,
        quantizer_scale_code: u8,
        settings: IntraQuantizationSettings<'_>,
    ) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError>;

    /// Reconstructs an intra block known by the decoder to contain no coded AC.
    ///
    /// The default preserves compatibility for platform kernels. Implementations
    /// may override this hook to avoid processing the 63 known-zero AC inputs.
    ///
    /// # Errors
    ///
    /// Returns [`InverseQuantizationError`] for an invalid quantizer scale code.
    #[inline]
    fn inverse_quantize_intra_dc_only(
        &mut self,
        block: &IntraBlock,
        quantizer_scale_code: u8,
        settings: IntraQuantizationSettings<'_>,
    ) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
        self.inverse_quantize_intra(block, quantizer_scale_code, settings)
    }

    /// Reconstructs one non-intra block, including its signed odd term,
    /// saturation, and mismatch control.
    ///
    /// The default preserves compatibility for platform kernels that only
    /// accelerate intra pictures.
    ///
    /// # Errors
    ///
    /// Returns [`InverseQuantizationError`] for an invalid quantizer scale code.
    #[inline]
    fn inverse_quantize_non_intra(
        &mut self,
        block: &NonIntraBlock,
        quantizer_scale_code: u8,
        matrix: &NonIntraQuantizerMatrix,
        scale_type: QuantizerScaleType,
    ) -> Result<InverseQuantizedNonIntraBlock, InverseQuantizationError> {
        inverse_quantize_non_intra_block(block, quantizer_scale_code, matrix, scale_type)
    }

    /// Reconstructs a non-intra block in its existing coefficient storage.
    ///
    /// The default delegates to the by-value reference API. Platform kernels
    /// can override this hook to avoid an additional 128-byte result buffer.
    ///
    /// # Errors
    ///
    /// Returns [`InverseQuantizationError`] for an invalid quantizer scale code.
    #[inline]
    fn inverse_quantize_non_intra_in_place(
        &mut self,
        block: &mut NonIntraBlock,
        quantizer_scale_code: u8,
        matrix: &NonIntraQuantizerMatrix,
        scale_type: QuantizerScaleType,
    ) -> Result<(), InverseQuantizationError> {
        let reconstructed =
            self.inverse_quantize_non_intra(block, quantizer_scale_code, matrix, scale_type)?;
        block.coefficients = reconstructed.coefficients;
        Ok(())
    }
}

/// Portable scalar inverse-quantization kernel.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScalarInverseQuantization;

impl InverseQuantizationKernel for ScalarInverseQuantization {
    #[inline]
    fn inverse_quantize_intra(
        &mut self,
        block: &IntraBlock,
        quantizer_scale_code: u8,
        settings: IntraQuantizationSettings<'_>,
    ) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
        inverse_quantize_intra_block(block, quantizer_scale_code, settings)
    }

    #[inline]
    fn inverse_quantize_intra_dc_only(
        &mut self,
        block: &IntraBlock,
        quantizer_scale_code: u8,
        settings: IntraQuantizationSettings<'_>,
    ) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
        inverse_quantize_intra_dc_only(block, quantizer_scale_code, settings)
    }

    #[inline]
    fn inverse_quantize_non_intra(
        &mut self,
        block: &NonIntraBlock,
        quantizer_scale_code: u8,
        matrix: &NonIntraQuantizerMatrix,
        scale_type: QuantizerScaleType,
    ) -> Result<InverseQuantizedNonIntraBlock, InverseQuantizationError> {
        inverse_quantize_non_intra_block(block, quantizer_scale_code, matrix, scale_type)
    }
}

/// Inverse-quantizes an intra block whose AC syntax ended immediately.
///
/// Quantizer-scale validation is retained even though H.262 applies the scale
/// and matrix only to AC coefficients. Mismatch control can introduce a one at
/// coefficient 63 when the saturated reconstructed DC value is even.
///
/// # Errors
///
/// Returns [`InverseQuantizationError`] when `quantizer_scale_code` is zero or
/// greater than 31.
pub fn inverse_quantize_intra_dc_only(
    block: &IntraBlock,
    quantizer_scale_code: u8,
    settings: IntraQuantizationSettings<'_>,
) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
    settings.scale_type.resolve(quantizer_scale_code)?;
    debug_assert!(block.coefficients[1..].iter().all(|&value| value == 0));

    let intra_dc_multiplier = 8_i32 >> settings.dc_precision.syntax_value();
    let reconstructed_dc = i32::from(block.coefficients[0]) * intra_dc_multiplier;
    let reconstructed_dc =
        reconstructed_dc.clamp(MIN_RECONSTRUCTED_COEFFICIENT, MAX_RECONSTRUCTED_COEFFICIENT);
    let mut coefficients = [0_i16; 64];
    coefficients[0] = i16::try_from(reconstructed_dc).unwrap_or_default();
    coefficients[63] = i16::from(reconstructed_dc & 1 == 0);
    Ok(InverseQuantizedIntraBlock { coefficients })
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
pub fn inverse_quantize_intra_block(
    block: &IntraBlock,
    quantizer_scale_code: u8,
    settings: IntraQuantizationSettings<'_>,
) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
    let quantizer_scale = settings.scale_type.resolve(quantizer_scale_code)?;
    let weights = settings.matrix.raster_order();
    let intra_dc_multiplier = 8_i32 >> settings.dc_precision.syntax_value();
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

    apply_mismatch_control(&mut coefficients);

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
    let quantizer_scale = scale_type.resolve(quantizer_scale_code)?;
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
    apply_mismatch_control(&mut coefficients);
    Ok(InverseQuantizedNonIntraBlock { coefficients })
}

/// Applies H.262 mismatch control to a saturated reconstructed block.
#[doc(hidden)]
pub fn apply_mismatch_control(coefficients: &mut [i16; 64]) {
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
}
