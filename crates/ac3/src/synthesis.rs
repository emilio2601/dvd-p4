//! Scalar transform from ETSI TS 102 366 V1.4.1, 6.9.4.1 and 6.9.4.2.
#[cfg(test)]
use crate::numeric::{LONG_COS, LONG_SIN, ROOT_COS, ROOT_SIN, SHORT_COS, SHORT_SIN};

// Direct complex inverse transform retained as the scalar reference.
#[cfg(test)]
fn inverse_reference(
    coeff: &[f64; 256],
    stride: usize,
    offset: usize,
    re: &mut [f64; 128],
    im: &mut [f64; 128],
) {
    let count = 128 / stride;
    let (cos, sin): (&[f64], &[f64]) = if stride == 1 {
        (&LONG_COS, &LONG_SIN)
    } else {
        (&SHORT_COS, &SHORT_SIN)
    };
    let mut zr = [0.0; 128];
    let mut zi = [0.0; 128];
    for k in 0..count {
        let a = coeff[(2 * count - 2 * k - 1) * stride + offset];
        let b = coeff[2 * k * stride + offset];
        zr[k] = a * cos[k] - b * sin[k];
        zi[k] = b * cos[k] + a * sin[k];
    }
    for n in 0..count {
        let mut r = 0.0;
        let mut i = 0.0;
        for k in 0..count {
            let phase = n * k * stride % 128;
            r += zr[k] * ROOT_COS[phase] - zi[k] * ROOT_SIN[phase];
            i += zi[k] * ROOT_COS[phase] + zr[k] * ROOT_SIN[phase];
        }
        re[n] = r * cos[n] - i * sin[n];
        im[n] = i * cos[n] + r * sin[n];
    }
}

// Both precisions use the same transform order. The scalar f64 path remains
// the default and the independent direct-sum oracle remains below cfg(test).
macro_rules! synthesis_kernel {
    ($scalar:ty) => {
        // Unnormalized radix-2 inverse DFT with positive-angle roots.
        // Long blocks use 128 points; each short-block half uses 64 points.
        pub(super) fn inverse(
            coeff: &[$scalar; 256],
            stride: usize,
            offset: usize,
            re: &mut [$scalar; 128],
            im: &mut [$scalar; 128],
        ) {
            if stride == 1 {
                inverse_size::<128, 1, 0>(coeff, re, im, &LONG_COS, &LONG_SIN);
            } else if offset == 0 {
                inverse_size::<64, 2, 0>(coeff, re, im, &SHORT_COS, &SHORT_SIN);
            } else {
                inverse_size::<64, 2, 1>(coeff, re, im, &SHORT_COS, &SHORT_SIN);
            }
        }

        fn inverse_size<const N: usize, const STRIDE: usize, const OFFSET: usize>(
            coeff: &[$scalar; 256],
            re: &mut [$scalar; 128],
            im: &mut [$scalar; 128],
            cos: &[$scalar; N],
            sin: &[$scalar; N],
        ) {
            // Scatter the initial rotation directly into bit-reversed order.
            // Increment the reversed index from its most significant bit; this
            // replaces a full machine-word reversal and a separate swap pass.
            let mut reversed = 0;
            for k in 0..N {
                let a = coeff[(2 * N - 2 * k - 1) * STRIDE + OFFSET];
                let b = coeff[2 * k * STRIDE + OFFSET];
                let index = reversed & (N - 1);
                re[index] = a * cos[k] - b * sin[k];
                im[index] = b * cos[k] + a * sin[k];
                let mut bit = N / 2;
                while reversed & bit != 0 {
                    reversed ^= bit;
                    bit >>= 1;
                }
                reversed ^= bit;
            }
            fft::<N>(re, im);
            for n in 0..N {
                let real = re[n] * cos[n] - im[n] * sin[n];
                im[n] = im[n] * cos[n] + re[n] * sin[n];
                re[n] = real;
            }
        }

        fn fft<const N: usize>(re: &mut [$scalar; 128], im: &mut [$scalar; 128]) {
            // The first stage has only the root 1 + 0i.
            for base in (0..N).step_by(2) {
                let real = re[base + 1];
                let imaginary = im[base + 1];
                re[base + 1] = re[base] - real;
                im[base + 1] = im[base] - imaginary;
                re[base] += real;
                im[base] += imaginary;
            }
            stage::<4, N>(re, im);
            stage::<8, N>(re, im);
            stage::<16, N>(re, im);
            stage::<32, N>(re, im);
            stage::<64, N>(re, im);
            if N == 128 {
                stage::<128, N>(re, im);
            }
        }

        #[inline(always)]
        fn stage<const WIDTH: usize, const N: usize>(
            re: &mut [$scalar; 128],
            im: &mut [$scalar; 128],
        ) {
            for (real, imaginary) in re[..N]
                .chunks_exact_mut(WIDTH)
                .zip(im[..N].chunks_exact_mut(WIDTH))
            {
                let (even_re, odd_re) = real.split_at_mut(WIDTH / 2);
                let (even_im, odd_im) = imaginary.split_at_mut(WIDTH / 2);
                for j in 0..WIDTH / 2 {
                    let phase = j * (128 / WIDTH);
                    let real = odd_re[j] * ROOT_COS[phase] - odd_im[j] * ROOT_SIN[phase];
                    let imaginary = odd_im[j] * ROOT_COS[phase] + odd_re[j] * ROOT_SIN[phase];
                    odd_re[j] = even_re[j] - real;
                    odd_im[j] = even_im[j] - imaginary;
                    even_re[j] += real;
                    even_im[j] += imaginary;
                }
            }
        }

        type Inverse = fn(&[$scalar; 256], usize, usize, &mut [$scalar; 128], &mut [$scalar; 128]);

        #[inline(always)]
        #[allow(clippy::cast_possible_truncation)]
        fn write_sample(
            index: usize,
            current: $scalar,
            next: $scalar,
            delay: &mut [$scalar; 256],
            output: &mut [f32; 256],
        ) {
            output[index] = (2.0 * (current + delay[index])).clamp(-1.0, 1.0) as f32;
            delay[index] = next;
        }

        pub(super) fn transform_with(
            coeff: &[$scalar; 256],
            short: bool,
            delay: &mut [$scalar; 256],
            output: &mut [f32; 256],
            inverse: Inverse,
        ) {
            let mut re = [0.0; 128];
            let mut im = [0.0; 128];
            if short {
                let mut re2 = [0.0; 128];
                let mut im2 = [0.0; 128];
                inverse(coeff, 2, 0, &mut re, &mut im);
                inverse(coeff, 2, 1, &mut re2, &mut im2);
                for n in 0..64 {
                    write_sample(
                        2 * n,
                        -im[n] * WINDOW[2 * n],
                        -re2[n] * WINDOW[255 - 2 * n],
                        delay,
                        output,
                    );
                    write_sample(
                        2 * n + 1,
                        re[63 - n] * WINDOW[2 * n + 1],
                        im2[63 - n] * WINDOW[254 - 2 * n],
                        delay,
                        output,
                    );
                    write_sample(
                        128 + 2 * n,
                        -re[n] * WINDOW[128 + 2 * n],
                        im2[n] * WINDOW[127 - 2 * n],
                        delay,
                        output,
                    );
                    write_sample(
                        129 + 2 * n,
                        im[63 - n] * WINDOW[129 + 2 * n],
                        -re2[63 - n] * WINDOW[126 - 2 * n],
                        delay,
                        output,
                    );
                }
            } else {
                inverse(coeff, 1, 0, &mut re, &mut im);
                for n in 0..64 {
                    write_sample(
                        2 * n,
                        -im[64 + n] * WINDOW[2 * n],
                        -re[64 + n] * WINDOW[255 - 2 * n],
                        delay,
                        output,
                    );
                    write_sample(
                        2 * n + 1,
                        re[63 - n] * WINDOW[2 * n + 1],
                        im[63 - n] * WINDOW[254 - 2 * n],
                        delay,
                        output,
                    );
                    write_sample(
                        128 + 2 * n,
                        -re[n] * WINDOW[128 + 2 * n],
                        im[n] * WINDOW[127 - 2 * n],
                        delay,
                        output,
                    );
                    write_sample(
                        129 + 2 * n,
                        im[127 - n] * WINDOW[129 + 2 * n],
                        -re[127 - n] * WINDOW[126 - 2 * n],
                        delay,
                        output,
                    );
                }
            }
        }
    };
}

#[cfg(any(not(feature = "f32-synthesis"), test))]
mod scalar {
    use crate::numeric::{LONG_COS, LONG_SIN, ROOT_COS, ROOT_SIN, SHORT_COS, SHORT_SIN, WINDOW};
    synthesis_kernel!(f64);
}

#[cfg(any(feature = "f32-synthesis", test))]
mod single {
    #[allow(clippy::cast_possible_truncation)]
    const fn narrow<const N: usize>(source: &[f64; N]) -> [f32; N] {
        let mut result = [0.0; N];
        let mut i = 0;
        while i < N {
            result[i] = source[i] as f32;
            i += 1;
        }
        result
    }
    const LONG_COS: [f32; 128] = narrow(&crate::numeric::LONG_COS);
    const LONG_SIN: [f32; 128] = narrow(&crate::numeric::LONG_SIN);
    const ROOT_COS: [f32; 128] = narrow(&crate::numeric::ROOT_COS);
    const ROOT_SIN: [f32; 128] = narrow(&crate::numeric::ROOT_SIN);
    const SHORT_COS: [f32; 64] = narrow(&crate::numeric::SHORT_COS);
    const SHORT_SIN: [f32; 64] = narrow(&crate::numeric::SHORT_SIN);
    const WINDOW: [f32; 256] = narrow(&crate::numeric::WINDOW);
    synthesis_kernel!(f32);
}

#[cfg(feature = "f32-synthesis")]
type DelaySample = f32;
#[cfg(not(feature = "f32-synthesis"))]
type DelaySample = f64;

#[allow(clippy::cast_possible_truncation)]
pub(crate) fn transform(
    coeff: &[crate::Coefficient; 256],
    short: bool,
    delay: &mut [DelaySample; 256],
    output: &mut [f32; 256],
) {
    #[cfg(feature = "f32-synthesis")]
    single::transform_with(coeff, short, delay, output, single::inverse);
    #[cfg(not(feature = "f32-synthesis"))]
    scalar::transform_with(coeff, short, delay, output, scalar::inverse);
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation)]
fn transform_single(
    coeff: &[f64; 256],
    short: bool,
    delay: &mut [f64; 256],
    output: &mut [f32; 256],
) {
    let coefficients = coeff.map(|value| value as f32);
    let mut overlap = delay.map(|value| value as f32);
    single::transform_with(&coefficients, short, &mut overlap, output, single::inverse);
    for (target, value) in delay.iter_mut().zip(overlap) {
        *target = f64::from(value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scalar::{inverse, transform_with};
    #[test]
    fn fft_matches_reference_for_every_coefficient_and_block_mode() {
        for short in [false, true] {
            for index in 0..256 {
                let mut coefficients = [0.0; 256];
                coefficients[index] = 0.125;
                compare(&coefficients, short, &mut [0.0; 256], &mut [0.0; 256]);
            }
        }
    }
    fn compare(
        coefficients: &[f64; 256],
        short: bool,
        fast_delay: &mut [f64; 256],
        reference_delay: &mut [f64; 256],
    ) {
        let mut fast = [0.0; 256];
        let mut reference = [0.0; 256];
        transform_with(coefficients, short, fast_delay, &mut fast, inverse);
        transform_with(
            coefficients,
            short,
            reference_delay,
            &mut reference,
            inverse_reference,
        );
        for (actual, expected) in fast.iter().zip(reference) {
            assert!(
                (actual - expected).abs() <= 1e-7,
                "PCM {actual} != {expected}"
            );
        }
        for (actual, expected) in fast_delay.iter().zip(reference_delay.iter()) {
            assert!(
                (actual - expected).abs() <= 1e-12,
                "overlap {actual} != {expected}"
            );
        }
    }
    #[test]
    fn fft_preserves_overlap_across_long_short_transitions() {
        let mut seed = 0x1659_29abu32;
        let mut fast_delay = [0.0; 256];
        let mut reference_delay = [0.0; 256];
        for block in 0..64 {
            let mut coefficients = [0.0; 256];
            for coefficient in &mut coefficients {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *coefficient = (f64::from(seed) / f64::from(u32::MAX) - 0.5) / 64.0;
            }
            compare(
                &coefficients,
                block % 3 == 0,
                &mut fast_delay,
                &mut reference_delay,
            );
        }
    }
    #[test]
    fn single_precision_matches_scalar_through_overlap_and_block_switches() {
        let mut seed = 0x8519_729bu32;
        let mut single_delay = [0.0; 256];
        let mut scalar_delay = [0.0; 256];
        let mut peak_pcm = 0.0_f32;
        let mut peak_overlap = 0.0_f64;
        for block in 0..2048 {
            let mut coefficients = [0.0; 256];
            for coefficient in &mut coefficients {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *coefficient = (f64::from(seed) / f64::from(u32::MAX) - 0.5) / 16.0;
            }
            // Include single-coefficient impulses and clipping-scale input.
            if block < 512 {
                coefficients.fill(0.0);
                coefficients[block / 2] = 1.0;
            }
            if block >= 1792 {
                for value in &mut coefficients {
                    *value *= 16.0;
                }
            }
            let mut actual = [0.0; 256];
            let mut expected = [0.0; 256];
            let short = block % 2 == 0;
            transform_single(&coefficients, short, &mut single_delay, &mut actual);
            transform_with(
                &coefficients,
                short,
                &mut scalar_delay,
                &mut expected,
                inverse_reference,
            );
            for (a, b) in actual.iter().zip(expected) {
                peak_pcm = peak_pcm.max((a - b).abs());
            }
            for (a, b) in single_delay.iter().zip(scalar_delay) {
                peak_overlap = peak_overlap.max((a - b).abs());
            }
        }
        // Less than one quarter of an s16 output step, including clipped input.
        assert!(peak_pcm <= 1.0 / 131_072.0, "PCM error {peak_pcm}");
        assert!(peak_overlap <= 4e-6, "overlap error {peak_overlap}");
    }
}
