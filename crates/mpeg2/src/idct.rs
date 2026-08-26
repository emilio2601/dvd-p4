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
