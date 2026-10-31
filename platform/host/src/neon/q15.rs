//! Two-round Q15 IDCT: H.262 (02/2000), Annex A.
//! Matches `ScalarQ15InverseDct`, not the single-round Q22 reference.
use core::arch::aarch64::{
    int32x4_t, int64x2_t, vaddl_s32, vaddq_s32, vaddq_s64, vcombine_s16, vcombine_s32, vdupq_n_s16,
    vdupq_n_s32, vdupq_n_s64, vget_high_s16, vget_high_s32, vget_low_s16, vget_low_s32, vld1_s16,
    vld1q_s16, vmaxq_s16, vminq_s16, vmlal_n_s16, vmovn_s32, vrev64_s16, vshrn_n_s32, vshrn_n_s64,
    vshrq_n_s32, vshrq_n_s64, vst1q_s16, vsubl_s32, vsubq_s32,
};
use dvd_p4_mpeg2::{
    IDCT_BASIS_Q15, InverseDctKernel, InverseQuantizedIntraBlock, InverseQuantizedNonIntraBlock,
    ScalarQ15InverseDct, SpatialBlock,
};

pub(crate) struct NeonQ15InverseDct;

impl InverseDctKernel for NeonQ15InverseDct {
    fn transform_intra(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        transform(&block.coefficients)
    }

    fn transform_intra_dc_only(&mut self, block: &InverseQuantizedIntraBlock) -> SpatialBlock {
        ScalarQ15InverseDct.transform_intra_dc_only(block)
    }

    fn transform_non_intra(&mut self, block: &InverseQuantizedNonIntraBlock) -> SpatialBlock {
        transform(&block.coefficients)
    }
}

const BASIS: [[i16; 4]; 8] = {
    let mut result = [[0; 4]; 8];
    let mut frequency = 0;
    while frequency < 8 {
        let mut x = 0;
        while x < 4 {
            result[frequency][x] = IDCT_BASIS_Q15[x][frequency];
            x += 1;
        }
        frequency += 1;
    }
    result
};

fn transform(coefficients: &[i16; 64]) -> SpatialBlock {
    if coefficients[1..].iter().all(|&value| value == 0) {
        return ScalarQ15InverseDct.transform_intra(&InverseQuantizedIntraBlock {
            coefficients: *coefficients,
        });
    }
    let mut horizontal = [[0_i16; 8]; 8];
    let mut active_rows = 0_u8;
    let mut samples = [0_i16; 64];
    // SAFETY: this module requires NEON. Loads/stores use complete fixed-size
    // arrays. H.262 coefficients are [-2048,2047]; horizontal sums are bounded
    // by 354582528, and rounded intermediates by 21642 (docs/MPEG2.md).
    unsafe {
        for (row, source) in coefficients.as_chunks::<8>().0.iter().enumerate() {
            let mut even = vdupq_n_s32(0);
            let mut odd = even;
            for (frequency, &coefficient) in source.iter().enumerate() {
                if coefficient == 0 {
                    continue;
                }
                active_rows |= 1 << row;
                let basis = vld1_s16(BASIS[frequency].as_ptr());
                if frequency & 1 == 0 {
                    even = vmlal_n_s16(even, basis, coefficient);
                } else {
                    odd = vmlal_n_s16(odd, basis, coefficient);
                }
            }
            let low = round_horizontal(vaddq_s32(even, odd));
            let high = vrev64_s16(round_horizontal(vsubq_s32(even, odd)));
            vst1q_s16(horizontal[row].as_mut_ptr(), vcombine_s16(low, high));
        }
        for (y, basis) in IDCT_BASIS_Q15.iter().take(4).enumerate() {
            let mut even = [vdupq_n_s32(0); 2];
            let mut odd = even;
            for (frequency, row) in horizontal.iter().enumerate() {
                if active_rows & (1 << frequency) == 0 {
                    continue;
                }
                let input = vld1q_s16(row.as_ptr());
                let sums = if frequency & 1 == 0 {
                    &mut even
                } else {
                    &mut odd
                };
                let factor = basis[frequency];
                sums[0] = vmlal_n_s16(sums[0], vget_low_s16(input), factor);
                sums[1] = vmlal_n_s16(sums[1], vget_high_s16(input), factor);
            }
            // Each even/odd sum fits i32: the largest subset basis L1 norm
            // is 89154; 89154*21642=1929470868 < i32::MAX. The combined
            // sum can exceed i32, so widen BEFORE adding/subtracting.
            for (output_y, subtract) in [(y, false), (7 - y, true)] {
                let mut halves = [vdupq_n_s32(0); 2];
                for pair in 0..2 {
                    let a = vget_low_s32(even[pair]);
                    let b = vget_low_s32(odd[pair]);
                    let c = vget_high_s32(even[pair]);
                    let d = vget_high_s32(odd[pair]);
                    let low = if subtract {
                        vsubl_s32(a, b)
                    } else {
                        vaddl_s32(a, b)
                    };
                    let high = if subtract {
                        vsubl_s32(c, d)
                    } else {
                        vaddl_s32(c, d)
                    };
                    halves[pair] = vcombine_s32(round_vertical(low), round_vertical(high));
                }
                let output = vcombine_s16(vmovn_s32(halves[0]), vmovn_s32(halves[1]));
                let output = vmaxq_s16(vdupq_n_s16(-256), vminq_s16(vdupq_n_s16(255), output));
                vst1q_s16(samples.as_mut_ptr().add(output_y * 8), output);
            }
        }
    }
    SpatialBlock { samples }
}

// Arithmetic shift after adding half minus one for negative inputs implements
// nearest rounding with ties away from zero, including negative exact ties.
#[inline]
unsafe fn round_horizontal(value: int32x4_t) -> core::arch::aarch64::int16x4_t {
    unsafe {
        vshrn_n_s32::<14>(vaddq_s32(
            vaddq_s32(value, vdupq_n_s32(1 << 13)),
            vshrq_n_s32::<31>(value),
        ))
    }
}

#[inline]
unsafe fn round_vertical(value: int64x2_t) -> core::arch::aarch64::int32x2_t {
    unsafe {
        vshrn_n_s64::<18>(vaddq_s64(
            vaddq_s64(value, vdupq_n_s64(1 << 17)),
            vshrq_n_s64::<63>(value),
        ))
    }
}
