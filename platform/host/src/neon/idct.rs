use core::arch::aarch64::{
    vaddq_s64, vdupq_n_s64, vget_high_s32, vget_low_s32, vld1q_s32, vmlal_n_s32, vst1q_s64,
    vsubq_s64,
};
use dvd_p4_mpeg2::{
    IDCT_BASIS_Q22, InverseDctKernel, InverseQuantizedIntraBlock, InverseQuantizedNonIntraBlock,
    ScalarInverseDct, SpatialBlock,
};

pub(crate) struct NeonInverseDct;

impl InverseDctKernel for NeonInverseDct {
    fn transform_intra(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        transform(&block.coefficients)
    }

    fn transform_intra_dc_only(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        ScalarInverseDct.transform_intra_dc_only(block)
    }

    fn transform_non_intra(&mut self, block: &InverseQuantizedNonIntraBlock) -> SpatialBlock {
        transform(&block.coefficients)
    }
}

// Four output positions per frequency. The other four use even/odd symmetry.
#[allow(clippy::cast_possible_truncation)] // Q22 cosine factors fit i32.
const BASIS: [[i32; 4]; 8] = {
    let mut result = [[0; 4]; 8];
    let mut frequency = 0;
    while frequency < 8 {
        let mut x = 0;
        while x < 4 {
            // Q22 cosine factors fit i32.
            result[frequency][x] = IDCT_BASIS_Q22[x][frequency] as i32;
            x += 1;
        }
        frequency += 1;
    }
    result
};

fn transform(coefficients: &[i16; 64]) -> SpatialBlock {
    if coefficients[1..].iter().all(|&value| value == 0) {
        return ScalarInverseDct.transform_intra(&InverseQuantizedIntraBlock {
            coefficients: *coefficients,
        });
    }
    let mut horizontal = [[0_i64; 8]; 8];
    let mut active_rows = 0_u8;
    for (row, source) in coefficients.as_chunks::<8>().0.iter().enumerate() {
        // SAFETY: this module requires AArch64 NEON. Every vector load/store
        // addresses a complete fixed-size array; no extra padding is read.
        unsafe {
            let mut even = [vdupq_n_s64(0); 2];
            let mut odd = [vdupq_n_s64(0); 2];
            for (frequency, &coefficient) in source.iter().enumerate() {
                if coefficient == 0 {
                    continue;
                }
                active_rows |= 1 << row;
                let basis = vld1q_s32(BASIS[frequency].as_ptr());
                let sums = if frequency & 1 == 0 {
                    &mut even
                } else {
                    &mut odd
                };
                sums[0] = vmlal_n_s32(sums[0], vget_low_s32(basis), i32::from(coefficient));
                sums[1] = vmlal_n_s32(sums[1], vget_high_s32(basis), i32::from(coefficient));
            }
            let mut reverse = [0_i64; 4];
            for pair in 0..2 {
                vst1q_s64(
                    horizontal[row].as_mut_ptr().add(pair * 2),
                    vaddq_s64(even[pair], odd[pair]),
                );
                vst1q_s64(
                    reverse.as_mut_ptr().add(pair * 2),
                    vsubq_s64(even[pair], odd[pair]),
                );
            }
            for x in 0..4 {
                horizontal[row][7 - x] = reverse[x];
            }
        }
    }

    // Keep exact Q22 intermediates. NEON has no 64-bit integer multiply;
    // the vertical pass retains scalar 64-bit products and one final rounding.
    let mut samples = [0_i16; 64];
    for x in 0..8 {
        let mut even = [0_i64; 4];
        let mut odd = [0_i64; 4];
        for (frequency, row) in horizontal.iter().enumerate() {
            if active_rows & (1 << frequency) == 0 {
                continue;
            }
            let sums = if frequency & 1 == 0 {
                &mut even
            } else {
                &mut odd
            };
            for y in 0..4 {
                sums[y] += row[x] * IDCT_BASIS_Q22[y][frequency];
            }
        }
        for y in 0..4 {
            samples[y * 8 + x] = rounded_sample(even[y] + odd[y]);
            samples[(7 - y) * 8 + x] = rounded_sample(even[y] - odd[y]);
        }
    }
    SpatialBlock { samples }
}

fn rounded_sample(value: i64) -> i16 {
    const HALF: i64 = 1 << 45;
    let rounded = if value < 0 {
        -((-value + HALF) >> 46)
    } else {
        (value + HALF) >> 46
    };
    i16::try_from(rounded.clamp(-256, 255)).expect("clamped IDCT sample fits i16")
}
