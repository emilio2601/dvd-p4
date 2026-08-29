//! Scalar 8-by-8 inverse DCT from ITU-T H.262 (02/2000), clause 7.5
//! and normative Annex A.

use crate::{InverseQuantizedIntraBlock, InverseQuantizedNonIntraBlock};

const BLOCK_WIDTH: usize = 8;
const BASIS_BITS: u32 = 22;
const OUTPUT_SCALE: i64 = 1_i64 << (2 * BASIS_BITS + 2);
const OUTPUT_HALF: i64 = OUTPUT_SCALE / 2;

// Each entry is round(2^22 * C(u) * cos((2x + 1)u*pi/16)), derived from
// the N=8 normalized basis in H.262 (02/2000), normative Annex A.
const IDCT_BASIS: [[i64; BLOCK_WIDTH]; BLOCK_WIDTH] = [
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

/// One spatial-domain 8-by-8 block produced by the inverse DCT.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpatialBlock {
    /// Signed samples in row-major order, each saturated to `[-256, 255]`.
    pub samples: [i16; 64],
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
        let scaled = dc * IDCT_BASIS[0][0] * IDCT_BASIS[0][0];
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
        for (frequency, &coefficient) in source_row.iter().enumerate() {
            if coefficient == 0 {
                continue;
            }
            active_rows |= 1 << row_index;
            for (x, output) in horizontal_row.iter_mut().enumerate() {
                *output += i64::from(coefficient) * IDCT_BASIS[x][frequency];
            }
        }
    }

    let mut scaled = [0_i64; 64];
    let output_rows = scaled.as_chunks_mut::<BLOCK_WIDTH>().0;
    let horizontal_rows = horizontal.as_chunks::<BLOCK_WIDTH>().0;
    for (frequency, horizontal_row) in horizontal_rows.iter().enumerate() {
        if active_rows & (1 << frequency) == 0 {
            continue;
        }
        for (y, output_row) in output_rows.iter_mut().enumerate() {
            let basis = IDCT_BASIS[y][frequency];
            for (output, &value) in output_row.iter_mut().zip(horizontal_row.iter()) {
                *output += value * basis;
            }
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
                .zip(IDCT_BASIS[x].iter())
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
                .zip(IDCT_BASIS[y].iter())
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
