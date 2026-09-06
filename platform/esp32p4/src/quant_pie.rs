#![allow(unsafe_code)]

use core::mem::MaybeUninit;

#[cfg(feature = "usb-test")]
use dvd_p4_mpeg2::ScalarInverseQuantization;
use dvd_p4_mpeg2::{
    IntraBlock, IntraQuantizationSettings, IntraQuantizerMatrix, InverseQuantizationError,
    InverseQuantizationKernel, InverseQuantizedIntraBlock, InverseQuantizedNonIntraBlock,
    NonIntraBlock, NonIntraQuantizerMatrix, QuantizerScaleType, inverse_quantize_intra_dc_only,
};

#[repr(C, align(16))]
struct AlignedI16x64([i16; 64]);

#[repr(C, align(16))]
struct AlignedI16x8([i16; 8]);

#[unsafe(link_section = ".dram1")]
static ONES: AlignedI16x8 = AlignedI16x8([1; 8]);

unsafe extern "C" {
    fn dvd_p4_pie_inverse_quantize_intra(
        coefficients: *const i16,
        scaled_weights: *const i16,
        output: *mut i16,
        reconstructed_dc: i32,
        ones: *const i16,
    );
    fn dvd_p4_pie_inverse_quantize_non_intra(
        coefficients: *const i16,
        scaled_weights: *const i16,
        output: *mut i16,
        ones: *const i16,
    );
}

/// Exact ESP32-P4 PIE implementation of intra and non-intra inverse quantization.
pub struct PieInverseQuantization {
    cached_intra_matrix: Option<IntraQuantizerMatrix>,
    prepared_intra_address: usize,
    cached_intra_scale: i16,
    intra_scaled_weights: AlignedI16x64,
    cached_non_intra_matrix: Option<NonIntraQuantizerMatrix>,
    cached_non_intra_scale: i16,
    non_intra_scaled_weights: AlignedI16x64,
}

impl Default for PieInverseQuantization {
    fn default() -> Self {
        Self {
            cached_intra_matrix: None,
            prepared_intra_address: 0,
            cached_intra_scale: 0,
            intra_scaled_weights: AlignedI16x64([0; 64]),
            cached_non_intra_matrix: None,
            cached_non_intra_scale: 0,
            non_intra_scaled_weights: AlignedI16x64([0; 64]),
        }
    }
}

impl InverseQuantizationKernel for PieInverseQuantization {
    fn prepare_matrices(
        &mut self,
        intra: &IntraQuantizerMatrix,
        _non_intra: &NonIntraQuantizerMatrix,
    ) {
        if self.cached_intra_matrix.as_ref() != Some(intra) {
            self.cached_intra_matrix = Some(*intra);
            self.cached_intra_scale = 0;
        }
        self.prepared_intra_address = intra as *const IntraQuantizerMatrix as usize;
    }

    fn inverse_quantize_intra(
        &mut self,
        block: &IntraBlock,
        quantizer_scale_code: u8,
        settings: IntraQuantizationSettings<'_>,
    ) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
        let scale = i16::try_from(settings.scale_type.resolve(quantizer_scale_code)?)
            .expect("an H.262 quantizer scale fits i16");
        self.prepare_intra_weights(settings.matrix, scale);

        let mut reconstructed = MaybeUninit::<InverseQuantizedIntraBlock>::uninit();
        let dc_multiplier = 8_i32 >> settings.dc_precision.syntax_value();
        let reconstructed_dc =
            (i32::from(block.coefficients[0]) * dc_multiplier).clamp(-2048, 2047);

        // SAFETY: every pointer addresses an array of exactly 64 i16 elements.
        // The weights and output are 16-byte aligned; the assembly explicitly
        // enables hardware unaligned loads for the decoded input. It reads both
        // inputs, writes all 64 output coefficients before Rust observes them,
        // applies mismatch control, and restores PIE CFG/SAR before returning.
        let reconstructed = unsafe {
            dvd_p4_pie_inverse_quantize_intra(
                block.coefficients.as_ptr(),
                self.intra_scaled_weights.0.as_ptr(),
                reconstructed.as_mut_ptr().cast::<i16>(),
                reconstructed_dc,
                ONES.0.as_ptr(),
            );
            reconstructed.assume_init()
        };
        Ok(reconstructed)
    }

    fn inverse_quantize_intra_dc_only(
        &mut self,
        block: &IntraBlock,
        quantizer_scale_code: u8,
        settings: IntraQuantizationSettings<'_>,
    ) -> Result<InverseQuantizedIntraBlock, InverseQuantizationError> {
        inverse_quantize_intra_dc_only(block, quantizer_scale_code, settings)
    }

    fn inverse_quantize_non_intra(
        &mut self,
        block: &NonIntraBlock,
        quantizer_scale_code: u8,
        matrix: &NonIntraQuantizerMatrix,
        scale_type: QuantizerScaleType,
    ) -> Result<InverseQuantizedNonIntraBlock, InverseQuantizationError> {
        let scale = i16::try_from(scale_type.resolve(quantizer_scale_code)?)
            .expect("an H.262 quantizer scale fits i16");
        self.prepare_non_intra_weights(matrix, scale);

        let mut reconstructed = MaybeUninit::<InverseQuantizedNonIntraBlock>::uninit();
        // SAFETY: every pointer addresses an array of exactly 64 i16 elements.
        // The weights and output are 16-byte aligned; the assembly explicitly
        // enables hardware unaligned loads for the decoded input. It produces
        // the signed odd reconstruction term, saturates, applies mismatch
        // control, and restores PIE CFG/SAR before returning. Every output lane
        // is written before Rust assumes the result initialized.
        let reconstructed = unsafe {
            dvd_p4_pie_inverse_quantize_non_intra(
                block.coefficients.as_ptr(),
                self.non_intra_scaled_weights.0.as_ptr(),
                reconstructed.as_mut_ptr().cast::<i16>(),
                ONES.0.as_ptr(),
            );
            reconstructed.assume_init()
        };
        Ok(reconstructed)
    }

    fn inverse_quantize_non_intra_in_place(
        &mut self,
        block: &mut NonIntraBlock,
        quantizer_scale_code: u8,
        matrix: &NonIntraQuantizerMatrix,
        scale_type: QuantizerScaleType,
    ) -> Result<(), InverseQuantizationError> {
        let scale = scale_type.resolve(quantizer_scale_code)?;
        let mut sum = 0_i32;
        let weights = matrix.raster_order();
        let mut non_zero_mask = block.non_zero_mask;
        while non_zero_mask != 0 {
            let index = non_zero_mask.trailing_zeros() as usize;
            non_zero_mask &= non_zero_mask - 1;
            let coefficient = &mut block.coefficients[index];
            let quantized = i32::from(*coefficient);
            let reconstructed =
                (2 * quantized + quantized.signum()) * i32::from(weights[index]) * scale / 32;
            let reconstructed = reconstructed.clamp(-2048, 2047);
            *coefficient = i16::try_from(reconstructed).expect("clamped coefficient fits i16");
            sum += reconstructed;
        }
        if sum & 1 == 0 {
            let coefficient = &mut block.coefficients[63];
            *coefficient = if *coefficient & 1 == 0 {
                *coefficient + 1
            } else {
                *coefficient - 1
            };
        }
        Ok(())
    }
}

impl PieInverseQuantization {
    fn prepare_intra_weights(&mut self, matrix: &IntraQuantizerMatrix, scale: i16) {
        let matrix_address = matrix as *const IntraQuantizerMatrix as usize;
        if self.cached_intra_scale == scale
            && (self.prepared_intra_address == matrix_address
                || self.cached_intra_matrix.as_ref() == Some(matrix))
        {
            return;
        }
        for (output, &weight) in self
            .intra_scaled_weights
            .0
            .iter_mut()
            .zip(matrix.raster_order())
        {
            *output = i16::try_from(i32::from(weight) * i32::from(scale))
                .expect("validated H.262 weight times scale fits i16");
        }
        self.cached_intra_matrix = Some(*matrix);
        self.cached_intra_scale = scale;
    }

    fn prepare_non_intra_weights(&mut self, matrix: &NonIntraQuantizerMatrix, scale: i16) {
        if self.cached_non_intra_matrix.as_ref() == Some(matrix)
            && self.cached_non_intra_scale == scale
        {
            return;
        }
        for (output, &weight) in self
            .non_intra_scaled_weights
            .0
            .iter_mut()
            .zip(matrix.raster_order())
        {
            *output = i16::try_from(i32::from(weight) * i32::from(scale))
                .expect("validated H.262 weight times scale fits i16");
        }
        self.cached_non_intra_matrix = Some(*matrix);
        self.cached_non_intra_scale = scale;
    }
}

/// Validates both non-intra PIE entry points against the scalar reference.
#[cfg(feature = "usb-test")]
pub fn validate_against_scalar() -> Result<u32, String> {
    const CASES: usize = 32;

    let mut custom_weights = [0_u8; 64];
    for (index, weight) in custom_weights.iter_mut().enumerate() {
        *weight = u8::try_from(1 + (index * 37) % 255).expect("generated weight fits u8");
    }
    let custom_matrix = NonIntraQuantizerMatrix::from_raster_order(custom_weights)
        .map_err(|_| "generated non-intra quantizer matrix is invalid".to_string())?;
    let matrices = [NonIntraQuantizerMatrix::DEFAULT, custom_matrix];

    let mut state = 0xa61c_39d2_7e04_b58f_u64;
    let mut blocks = Vec::with_capacity(CASES);
    for case in 0..CASES {
        let mut coefficients = [0_i16; 64];
        for (index, coefficient) in coefficients.iter_mut().enumerate() {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            let value = i32::try_from((state >> 32) & 0x0fff).expect("twelve bits fit i32") - 2048;
            *coefficient = if (index + case) % 5 == 0 {
                0
            } else {
                i16::try_from(value).expect("generated coefficient fits i16")
            };
        }
        let non_zero_count = coefficients.iter().filter(|&&value| value != 0).count();
        blocks.push(NonIntraBlock {
            coefficients,
            non_zero_count: u8::try_from(non_zero_count)
                .expect("an 8x8 block has at most 64 values"),
            non_zero_mask: coefficients
                .iter()
                .enumerate()
                .fold(0_u64, |mask, (index, value)| {
                    mask | (u64::from(*value != 0) << index)
                }),
            next_bit_offset: 0,
        });
    }

    let mut validated_cases = 0_u32;
    let mut scalar = ScalarInverseQuantization;
    let mut pie = PieInverseQuantization::default();
    for matrix in &matrices {
        for scale_type in [QuantizerScaleType::Linear, QuantizerScaleType::NonLinear] {
            for scale_code in 1..=31 {
                for block in &blocks {
                    let expected = scalar
                        .inverse_quantize_non_intra(block, scale_code, matrix, scale_type)
                        .map_err(|error| format!("scalar non-intra quantization: {error:?}"))?;
                    let actual = pie
                        .inverse_quantize_non_intra(block, scale_code, matrix, scale_type)
                        .map_err(|error| format!("PIE non-intra quantization: {error:?}"))?;
                    if actual != expected {
                        return Err(format!(
                            "PIE non-intra inverse quantization mismatch: scale={scale_code} type={scale_type:?} case={validated_cases}"
                        ));
                    }

                    let mut in_place = *block;
                    pie.inverse_quantize_non_intra_in_place(
                        &mut in_place,
                        scale_code,
                        matrix,
                        scale_type,
                    )
                    .map_err(|error| format!("in-place non-intra quantization: {error:?}"))?;
                    if in_place.coefficients != expected.coefficients {
                        return Err(format!(
                            "in-place non-intra inverse quantization mismatch: scale={scale_code} type={scale_type:?} case={validated_cases}"
                        ));
                    }
                    validated_cases += 1;
                }
            }
        }
    }
    Ok(validated_cases)
}
