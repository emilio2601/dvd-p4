//! Scalar 8-by-8 inverse DCT from ITU-T H.262 (02/2000), clause 7.5
//! and normative Annex A.

use core::mem::MaybeUninit;

use crate::{InverseQuantizedIntraBlock, InverseQuantizedNonIntraBlock};

const BLOCK_WIDTH: usize = 8;
const BASIS_BITS: u32 = 22;
const OUTPUT_SCALE: i64 = 1_i64 << (2 * BASIS_BITS + 2);
const OUTPUT_HALF: i64 = OUTPUT_SCALE / 2;
const Q15_HORIZONTAL_SHIFT: u32 = 14;
const Q15_OUTPUT_SHIFT: u32 = 18;

// Each entry is round(2^22 * C(u) * cos((2x + 1)u*pi/16)), derived from
// the N=8 normalized basis in H.262 (02/2000), normative Annex A.
#[doc(hidden)]
pub const IDCT_BASIS_Q22: [[i64; BLOCK_WIDTH]; BLOCK_WIDTH] = [
    [
        2_965_821, 4_113_712, 3_875_032, 3_487_436, 2_965_821, 2_330_230, 1_605_091, 818_268,
    ],
    [
        2_965_821, 3_487_436, 1_605_091, -818_268, -2_965_821, -4_113_712, -3_875_032, -2_330_230,
    ],
    [
        2_965_821, 2_330_230, -1_605_091, -4_113_712, -2_965_821, 818_268, 3_875_032, 3_487_436,
    ],
    [
        2_965_821, 818_268, -3_875_032, -2_330_230, 2_965_821, 3_487_436, -1_605_091, -4_113_712,
    ],
    [
        2_965_821, -818_268, -3_875_032, 2_330_230, 2_965_821, -3_487_436, -1_605_091, 4_113_712,
    ],
    [
        2_965_821, -2_330_230, -1_605_091, 4_113_712, -2_965_821, -818_268, 3_875_032, -3_487_436,
    ],
    [
        2_965_821, -3_487_436, 1_605_091, 818_268, -2_965_821, 4_113_712, -3_875_032, 2_330_230,
    ],
    [
        2_965_821, -4_113_712, 3_875_032, -3_487_436, 2_965_821, -2_330_230, 1_605_091, -818_268,
    ],
];

// Each entry is round(2^15 * C(u) * cos((2x + 1)u*pi/16)), derived from
// the N=8 normalized basis in H.262 (02/2000), normative Annex A.
#[doc(hidden)]
pub const IDCT_BASIS_Q15: [[i16; BLOCK_WIDTH]; BLOCK_WIDTH] = [
    [
        23_170, 32_138, 30_274, 27_246, 23_170, 18_205, 12_540, 6_393,
    ],
    [
        23_170, 27_246, 12_540, -6_393, -23_170, -32_138, -30_274, -18_205,
    ],
    [
        23_170, 18_205, -12_540, -32_138, -23_170, 6_393, 30_274, 27_246,
    ],
    [
        23_170, 6_393, -30_274, -18_205, 23_170, 27_246, -12_540, -32_138,
    ],
    [
        23_170, -6_393, -30_274, 18_205, 23_170, -27_246, -12_540, 32_138,
    ],
    [
        23_170, -18_205, -12_540, 32_138, -23_170, -6_393, 30_274, -27_246,
    ],
    [
        23_170, -27_246, 12_540, 6_393, -23_170, 32_138, -30_274, 18_205,
    ],
    [
        23_170, -32_138, 30_274, -27_246, 23_170, -18_205, 12_540, -6_393,
    ],
];

/// One spatial-domain 8-by-8 block produced by the inverse DCT.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpatialBlock {
    /// Signed samples in row-major order, each saturated to `[-256, 255]`.
    pub samples: [i16; 64],
}

/// Pluggable inverse-DCT kernel used by the streaming decode path.
///
/// Production platform implementations must return exactly the same samples
/// as [`inverse_dct`] and [`inverse_dct_non_intra`]. Experimental
/// implementations with a separately tested numerical contract may use this
/// boundary for opt-in measurement, but must not silently replace the default
/// scalar correctness oracle.
pub trait InverseDctKernel {
    /// Transforms one inverse-quantized intra block.
    fn transform_intra(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock;

    /// Transforms one inverse-quantized non-intra residual block.
    ///
    /// The default preserves the exact portable scalar path so existing
    /// platform kernels remain source-compatible until they opt in.
    #[inline]
    fn transform_non_intra(&mut self, block: &InverseQuantizedNonIntraBlock) -> SpatialBlock {
        inverse_dct_non_intra(block)
    }

    /// Transforms inverse-quantized non-intra coefficients in caller storage.
    #[inline]
    fn transform_non_intra_coefficients(&mut self, coefficients: &[i16; 64]) -> SpatialBlock {
        self.transform_non_intra(&InverseQuantizedNonIntraBlock {
            coefficients: *coefficients,
        })
    }

    /// Writes transformed non-intra coefficients directly into caller-owned
    /// uninitialized storage.
    #[inline]
    fn transform_non_intra_coefficients_into(
        &mut self,
        coefficients: &[i16; 64],
        output: &mut MaybeUninit<SpatialBlock>,
    ) {
        output.write(self.transform_non_intra_coefficients(coefficients));
    }

    /// Transforms a non-intra block known to have contained only coefficient
    /// zero before mismatch control.
    ///
    /// Coefficient 63 can be one after mismatch control, so the default keeps
    /// the exact general non-intra transform.
    #[inline]
    fn transform_non_intra_dc_only(
        &mut self,
        block: &InverseQuantizedNonIntraBlock,
    ) -> SpatialBlock {
        self.transform_non_intra(block)
    }

    /// DC-only counterpart to [`Self::transform_non_intra_coefficients`].
    #[inline]
    fn transform_non_intra_dc_only_coefficients(
        &mut self,
        coefficients: &[i16; 64],
    ) -> SpatialBlock {
        self.transform_non_intra_dc_only(&InverseQuantizedNonIntraBlock {
            coefficients: *coefficients,
        })
    }

    /// DC-only counterpart to [`Self::transform_non_intra_coefficients_into`].
    #[inline]
    fn transform_non_intra_dc_only_coefficients_into(
        &mut self,
        coefficients: &[i16; 64],
        output: &mut MaybeUninit<SpatialBlock>,
    ) {
        output.write(self.transform_non_intra_dc_only_coefficients(coefficients));
    }

    /// Transforms a block known to have contained only DC before mismatch control.
    ///
    /// Coefficient 63 can be one after mismatch control, so this is not always a
    /// constant-fill transform. The default retains the general kernel.
    #[inline]
    fn transform_intra_dc_only(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        self.transform_intra(block)
    }

    /// Saturates and stores one transformed intra block in frame storage.
    ///
    /// The caller has validated all eight destination rows. The portable
    /// default is the scalar correctness reference; platform kernels may pack
    /// the eight signed samples in each row with SIMD instructions.
    fn write_intra_block(
        &mut self,
        destination: &mut [u8],
        origin: usize,
        stride: usize,
        block: &SpatialBlock,
    ) {
        for (row, samples) in block.samples.as_chunks::<8>().0.iter().enumerate() {
            let destination_start = origin + row * stride;
            let destination_row = &mut destination[destination_start..destination_start + 8];
            for (destination, &sample) in destination_row.iter_mut().zip(samples) {
                *destination = u8::try_from(sample.clamp(0, 255)).unwrap_or_default();
            }
        }
    }

    /// Saturates and stores all six checked blocks of one intra macroblock.
    fn write_intra_macroblock(
        &mut self,
        destination: &mut [u8],
        placements: &[(usize, usize, &SpatialBlock); 6],
    ) {
        for &(origin, stride, block) in placements {
            self.write_intra_block(destination, origin, stride, block);
        }
    }
}

/// Portable scalar inverse-DCT kernel.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScalarInverseDct;

impl InverseDctKernel for ScalarInverseDct {
    #[inline]
    fn transform_intra(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        inverse_dct(block)
    }

    #[inline]
    fn transform_intra_dc_only(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        inverse_dct_dc_only(block)
    }

    #[inline]
    fn transform_non_intra(&mut self, block: &InverseQuantizedNonIntraBlock) -> SpatialBlock {
        inverse_dct_non_intra(block)
    }
}

/// Portable reference for the experimental two-round Q15 inverse DCT.
///
/// This contract is designed for signed 16-bit SIMD MAC lanes. It rounds once
/// between the separable passes and therefore is not bit-identical to
/// [`ScalarInverseDct`] for every input.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScalarQ15InverseDct;

impl InverseDctKernel for ScalarQ15InverseDct {
    #[inline]
    fn transform_intra(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        inverse_dct_q15(block)
    }

    #[inline]
    fn transform_intra_dc_only(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        inverse_dct_q15_dc_only(block)
    }

    #[inline]
    fn transform_non_intra(&mut self, block: &InverseQuantizedNonIntraBlock) -> SpatialBlock {
        inverse_dct_q15_non_intra(block)
    }
}

/// Applies the supported scalar 8-by-8 inverse DCT.
///
/// This is a separable, fixed-point evaluation of the normalized Annex A
/// transform. It retains both Q22 basis factors through the horizontal and
/// vertical passes, rounds only once to the nearest integer with half values
/// away from zero, and then saturates to the normative output interval.
///
/// The input is borrowed and is never modified. The calculation is pure,
/// deterministic, allocation-free, and uses only integer arithmetic.
#[must_use]
pub fn inverse_dct(block: &InverseQuantizedIntraBlock) -> SpatialBlock {
    inverse_dct_coefficients(&block.coefficients)
}

/// Applies the experimental two-round Q15 inverse DCT.
///
/// The Q15 basis and rounded Q1 intermediate fit signed 16-bit SIMD lanes.
/// DC-only blocks retain the established scalar result.
///
/// # Panics
///
/// Panics if a future table or coefficient-range change violates the proven
/// signed-16-bit horizontal-intermediate bound.
#[must_use]
pub fn inverse_dct_q15(block: &InverseQuantizedIntraBlock) -> SpatialBlock {
    inverse_dct_q15_coefficients(&block.coefficients)
}

/// Applies the experimental two-round Q15 inverse DCT to a non-intra block.
#[must_use]
pub fn inverse_dct_q15_non_intra(block: &InverseQuantizedNonIntraBlock) -> SpatialBlock {
    inverse_dct_q15_coefficients(&block.coefficients)
}

fn inverse_dct_q15_coefficients(coefficients: &[i16; 64]) -> SpatialBlock {
    if coefficients[1..]
        .iter()
        .all(|&coefficient| coefficient == 0)
    {
        return inverse_dct_coefficients(coefficients);
    }

    let mut horizontal = [0_i16; 64];
    for (source_row, horizontal_row) in coefficients
        .as_chunks::<BLOCK_WIDTH>()
        .0
        .iter()
        .zip(horizontal.as_chunks_mut::<BLOCK_WIDTH>().0.iter_mut())
    {
        for (x, output) in horizontal_row.iter_mut().enumerate() {
            let accumulated = source_row
                .iter()
                .zip(IDCT_BASIS_Q15[x].iter())
                .map(|(&coefficient, &basis)| i64::from(coefficient) * i64::from(basis))
                .sum();
            *output = i16::try_from(round_shift(accumulated, Q15_HORIZONTAL_SHIFT))
                .expect("Q15 horizontal IDCT bound fits i16");
        }
    }

    let horizontal_rows = horizontal.as_chunks::<BLOCK_WIDTH>().0;
    let mut samples = [0_i16; 64];
    for (y, output_row) in samples
        .as_chunks_mut::<BLOCK_WIDTH>()
        .0
        .iter_mut()
        .enumerate()
    {
        for (x, output) in output_row.iter_mut().enumerate() {
            let accumulated = horizontal_rows
                .iter()
                .zip(IDCT_BASIS_Q15[y].iter())
                .map(|(horizontal_row, &basis)| i64::from(horizontal_row[x]) * i64::from(basis))
                .sum();
            *output = saturate(round_shift(accumulated, Q15_OUTPUT_SHIFT));
        }
    }
    SpatialBlock { samples }
}

/// Applies the exact single-round Q22 transform to a pre-mismatch DC-only block.
///
/// Mismatch control may have introduced coefficient 63. This evaluates those
/// two possible terms directly while preserving the general kernel's operation
/// grouping and final rounding.
#[must_use]
pub fn inverse_dct_dc_only(block: &InverseQuantizedIntraBlock) -> SpatialBlock {
    debug_assert!(block.coefficients[1..63].iter().all(|&value| value == 0));
    debug_assert!(matches!(block.coefficients[63], 0 | 1));

    let dc = i64::from(block.coefficients[0]);
    let mismatch = i64::from(block.coefficients[63]);
    let samples = core::array::from_fn(|index| {
        let y = index / BLOCK_WIDTH;
        let x = index % BLOCK_WIDTH;
        let dc_horizontal = dc * IDCT_BASIS_Q22[x][0];
        let mismatch_horizontal = mismatch * IDCT_BASIS_Q22[x][7];
        let scaled =
            dc_horizontal * IDCT_BASIS_Q22[y][0] + mismatch_horizontal * IDCT_BASIS_Q22[y][7];
        saturate(round_scaled(scaled))
    });
    SpatialBlock { samples }
}

/// Applies the two-round Q15 transform to a pre-mismatch DC-only block.
///
/// A block with no mismatch coefficient retains the established exact Q22
/// constant-fill behavior. Otherwise only the DC and coefficient-63 terms are
/// evaluated, with the same two rounding points as [`inverse_dct_q15`].
#[must_use]
pub fn inverse_dct_q15_dc_only(block: &InverseQuantizedIntraBlock) -> SpatialBlock {
    debug_assert!(block.coefficients[1..63].iter().all(|&value| value == 0));
    debug_assert!(matches!(block.coefficients[63], 0 | 1));

    if block.coefficients[63] == 0 {
        return inverse_dct_dc_only(block);
    }

    let dc = i64::from(block.coefficients[0]);
    let horizontal_dc = round_shift(dc * i64::from(IDCT_BASIS_Q15[0][0]), Q15_HORIZONTAL_SHIFT);
    let horizontal_mismatch = core::array::from_fn::<_, BLOCK_WIDTH, _>(|x| {
        round_shift(i64::from(IDCT_BASIS_Q15[x][7]), Q15_HORIZONTAL_SHIFT)
    });
    let samples = core::array::from_fn(|index| {
        let y = index / BLOCK_WIDTH;
        let x = index % BLOCK_WIDTH;
        let accumulated = horizontal_dc * i64::from(IDCT_BASIS_Q15[y][0])
            + horizontal_mismatch[x] * i64::from(IDCT_BASIS_Q15[y][7]);
        saturate(round_shift(accumulated, Q15_OUTPUT_SHIFT))
    });
    SpatialBlock { samples }
}

/// Applies the scalar inverse DCT to a reconstructed non-intra block.
#[must_use]
pub fn inverse_dct_non_intra(block: &InverseQuantizedNonIntraBlock) -> SpatialBlock {
    inverse_dct_coefficients(&block.coefficients)
}

fn inverse_dct_coefficients(coefficients: &[i16; 64]) -> SpatialBlock {
    if coefficients[1..]
        .iter()
        .all(|&coefficient| coefficient == 0)
    {
        let dc = i64::from(coefficients[0]);
        let scaled = dc * IDCT_BASIS_Q22[0][0] * IDCT_BASIS_Q22[0][0];
        return SpatialBlock {
            samples: [saturate(round_scaled(scaled)); 64],
        };
    }

    let mut horizontal = [0_i64; 64];
    let source_rows = coefficients.as_chunks::<BLOCK_WIDTH>().0;
    let horizontal_rows = horizontal.as_chunks_mut::<BLOCK_WIDTH>().0;
    let mut active_rows = 0_u8;
    for (row_index, (source_row, horizontal_row)) in source_rows
        .iter()
        .zip(horizontal_rows.iter_mut())
        .enumerate()
    {
        let mut even = [0_i64; BLOCK_WIDTH / 2];
        let mut odd = [0_i64; BLOCK_WIDTH / 2];
        for (frequency, &coefficient) in source_row.iter().enumerate() {
            if coefficient == 0 {
                continue;
            }
            active_rows |= 1 << row_index;
            let half = if frequency & 1 == 0 {
                &mut even
            } else {
                &mut odd
            };
            for (x, output) in half.iter_mut().enumerate() {
                *output += i64::from(coefficient) * IDCT_BASIS_Q22[x][frequency];
            }
        }
        for x in 0..BLOCK_WIDTH / 2 {
            horizontal_row[x] = even[x] + odd[x];
            horizontal_row[BLOCK_WIDTH - 1 - x] = even[x] - odd[x];
        }
    }

    let mut scaled = [0_i64; 64];
    let output_rows = scaled.as_chunks_mut::<BLOCK_WIDTH>().0;
    let horizontal_rows = horizontal.as_chunks::<BLOCK_WIDTH>().0;
    for x in 0..BLOCK_WIDTH {
        let mut even = [0_i64; BLOCK_WIDTH / 2];
        let mut odd = [0_i64; BLOCK_WIDTH / 2];
        for (frequency, horizontal_row) in horizontal_rows.iter().enumerate() {
            if active_rows & (1 << frequency) == 0 {
                continue;
            }
            let half = if frequency & 1 == 0 {
                &mut even
            } else {
                &mut odd
            };
            for (y, output) in half.iter_mut().enumerate() {
                *output += horizontal_row[x] * IDCT_BASIS_Q22[y][frequency];
            }
        }
        for y in 0..BLOCK_WIDTH / 2 {
            output_rows[y][x] = even[y] + odd[y];
            output_rows[BLOCK_WIDTH - 1 - y][x] = even[y] - odd[y];
        }
    }

    let samples = scaled.map(|value| saturate(round_scaled(value)));
    SpatialBlock { samples }
}

#[cfg(test)]
fn inverse_dct_coefficients_reference(coefficients: &[i16; 64]) -> SpatialBlock {
    let mut horizontal = [0_i64; 64];
    let source_rows = coefficients.as_chunks::<BLOCK_WIDTH>().0;
    let horizontal_rows = horizontal.as_chunks_mut::<BLOCK_WIDTH>().0;
    for (source_row, horizontal_row) in source_rows.iter().zip(horizontal_rows.iter_mut()) {
        for (x, output) in horizontal_row.iter_mut().enumerate() {
            *output = source_row
                .iter()
                .zip(IDCT_BASIS_Q22[x].iter())
                .map(|(&coefficient, &basis)| i64::from(coefficient) * basis)
                .sum();
        }
    }

    let mut samples = [0_i16; 64];
    let output_rows = samples.as_chunks_mut::<BLOCK_WIDTH>().0;
    let horizontal_rows = horizontal.as_chunks::<BLOCK_WIDTH>().0;
    for (y, output_row) in output_rows.iter_mut().enumerate() {
        for (x, output) in output_row.iter_mut().enumerate() {
            let scaled = horizontal_rows
                .iter()
                .zip(IDCT_BASIS_Q22[y].iter())
                .map(|(horizontal_row, &basis)| horizontal_row[x] * basis)
                .sum();
            *output = saturate(round_scaled(scaled));
        }
    }

    SpatialBlock { samples }
}

fn round_scaled(value: i64) -> i64 {
    if value < 0 {
        (value - OUTPUT_HALF) / OUTPUT_SCALE
    } else {
        (value + OUTPUT_HALF) / OUTPUT_SCALE
    }
}

fn round_shift(value: i64, shift: u32) -> i64 {
    let scale = 1_i64 << shift;
    let half = scale / 2;
    if value < 0 {
        (value - half) / scale
    } else {
        (value + half) / scale
    }
}

fn saturate(value: i64) -> i16 {
    if value < -256 {
        -256
    } else if value > 255 {
        255
    } else {
        i16::try_from(value).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::{inverse_dct_coefficients, inverse_dct_coefficients_reference};

    #[test]
    fn sparse_idct_matches_dense_scalar_reference_bit_for_bit() {
        for index in 0..64 {
            for value in [-2048_i16, -257, -1, 1, 255, 2047] {
                let mut coefficients = [0_i16; 64];
                coefficients[index] = value;
                assert_eq!(
                    inverse_dct_coefficients(&coefficients),
                    inverse_dct_coefficients_reference(&coefficients)
                );
            }
        }

        let mut state = 0x4d59_5df4_d0f3_3173_u64;
        for density_mask in [0_u64, 1, 3, 7, 15, 31, 63, u64::MAX] {
            for _ in 0..128 {
                let mut coefficients = [0_i16; 64];
                for coefficient in &mut coefficients {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1);
                    if state & density_mask == 0 {
                        *coefficient =
                            i16::try_from((state >> 32) & 0xff).expect("eight bits fit i16") - 128;
                    }
                }
                assert_eq!(
                    inverse_dct_coefficients(&coefficients),
                    inverse_dct_coefficients_reference(&coefficients)
                );
            }
        }
    }
}
