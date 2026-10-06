//! Scalar f32 synthesis from ISO/IEC 11172-3:1993, 2.4.3.3.5, Figure A.2.
#[cfg(feature = "profile")]
use crate::decoder::{DecodeProfile, record_phase};
use crate::numeric::{MATRIX, WINDOW};

// Keep the scalar matrix as the reference for the reduced-work kernel.
#[cfg(any(not(feature = "fast-synthesis"), test))]
fn matrix_scalar(input: &[f32; 32], output: &mut [f32]) {
    for (sample, row) in output.iter_mut().zip(MATRIX.iter()) {
        *sample = input
            .iter()
            .zip(row)
            .map(|(x, coefficient)| x * coefficient)
            .sum();
    }
}

// ISO/IEC 11172-3:1993, 2.4.3.3.5, Figure A.2 defines the 64-by-32
// synthesis matrix. For odd (2k+1), cos((64-a)(2k+1)π/64) = -cos(a(2k+1)π/64)
// and cos((128-a)(2k+1)π/64) = cos(a(2k+1)π/64). Thus 32 dot products
// produce all 64 rows; row 16 is zero.
#[cfg(feature = "fast-synthesis")]
fn matrix_fast(input: &[f32; 32], output: &mut [f32]) {
    for row in 0..16 {
        let value = input
            .iter()
            .zip(MATRIX[row].iter())
            .map(|(x, coefficient)| x * coefficient)
            .sum();
        output[row] = value;
        output[32 - row] = -value;
    }
    output[16] = 0.0;
    for row in 33..48 {
        let value = input
            .iter()
            .zip(MATRIX[row].iter())
            .map(|(x, coefficient)| x * coefficient)
            .sum();
        output[row] = value;
        output[96 - row] = value;
    }
    output[48] = input
        .iter()
        .zip(MATRIX[48].iter())
        .map(|(x, coefficient)| x * coefficient)
        .sum();
}

#[cfg(any(not(feature = "ring-history"), test))]
fn window_shift(history: &[f32; 1024], output: &mut [f32; 32]) {
    for (sample, destination) in output.iter_mut().enumerate() {
        let mut sum = 0.0;
        for phase in 0..8 {
            sum += history[128 * phase + sample] * WINDOW[64 * phase + sample];
            sum += history[128 * phase + 96 + sample] * WINDOW[64 * phase + 32 + sample];
        }
        *destination = sum.clamp(-1.0, 1.0);
    }
}

// Each 64-value matrix result is one ring slot. Logical history index zero
// starts at `head`; older slots follow it in ascending ring order.
#[cfg(feature = "ring-history")]
fn window_ring(history: &[f32; 1024], head: usize, output: &mut [f32; 32]) {
    for (sample, destination) in output.iter_mut().enumerate() {
        let mut sum = 0.0;
        for phase in 0..8 {
            let first = ((head + 2 * phase) & 15) * 64 + sample;
            let second = ((head + 2 * phase + 1) & 15) * 64 + 32 + sample;
            sum += history[first] * WINDOW[64 * phase + sample];
            sum += history[second] * WINDOW[64 * phase + 32 + sample];
        }
        *destination = sum.clamp(-1.0, 1.0);
    }
}

pub(crate) fn synthesize(
    input: &[f32; 32],
    history: &mut [f32; 1024],
    output: &mut [f32; 32],
    #[cfg(feature = "ring-history")] head: &mut usize,
    #[cfg(feature = "profile")] clock: Option<fn() -> u32>,
    #[cfg(feature = "profile")] profile: &mut DecodeProfile,
) {
    #[cfg(feature = "profile")]
    let started = clock.map(|clock| clock());
    #[cfg(feature = "ring-history")]
    {
        *head = (*head + 15) & 15;
    }
    #[cfg(not(feature = "ring-history"))]
    history.copy_within(..960, 64);
    #[cfg(feature = "profile")]
    record_phase(clock, started, &mut profile.history);
    #[cfg(feature = "profile")]
    let started = clock.map(|clock| clock());
    #[cfg(feature = "ring-history")]
    let matrix_output = &mut history[*head * 64..*head * 64 + 64];
    #[cfg(not(feature = "ring-history"))]
    let matrix_output = &mut history[..64];
    #[cfg(feature = "fast-synthesis")]
    matrix_fast(input, matrix_output);
    #[cfg(not(feature = "fast-synthesis"))]
    matrix_scalar(input, matrix_output);
    #[cfg(feature = "profile")]
    record_phase(clock, started, &mut profile.matrix);
    // Fuse construction of U, multiplication by D, and the 16-term sum.
    #[cfg(feature = "profile")]
    let started = clock.map(|clock| clock());
    #[cfg(feature = "ring-history")]
    window_ring(history, *head, output);
    #[cfg(not(feature = "ring-history"))]
    window_shift(history, output);
    #[cfg(feature = "profile")]
    record_phase(clock, started, &mut profile.window);
}

#[cfg(all(test, feature = "fast-synthesis"))]
mod tests {
    use super::{matrix_fast, matrix_scalar};

    #[test]
    fn reduced_matrix_matches_scalar_for_finite_subbands() {
        let mut seed = 0x8e21_771d_u32;
        for _ in 0..4096 {
            let input = core::array::from_fn(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                f32::from(u16::try_from(seed >> 16).unwrap()) / f32::from(u16::MAX) * 2.0 - 1.0
            });
            let mut scalar = [0.0; 64];
            let mut fast = [0.0; 64];
            matrix_scalar(&input, &mut scalar);
            matrix_fast(&input, &mut fast);
            for (expected, actual) in scalar.iter().zip(fast.iter()) {
                assert!(
                    (expected - actual).abs() <= 2e-6,
                    "matrix difference: expected {expected}, actual {actual}"
                );
            }
        }
    }
}

#[cfg(all(test, feature = "ring-history"))]
mod ring_tests {
    #[cfg(feature = "fast-synthesis")]
    use super::matrix_fast as matrix_test;
    #[cfg(not(feature = "fast-synthesis"))]
    use super::matrix_scalar as matrix_test;
    use super::{window_ring, window_shift};

    #[test]
    fn ring_history_matches_shifted_history_across_wraps() {
        let mut shifted = [0.0; 1024];
        let mut ring = [0.0; 1024];
        let mut head = 0_usize;
        let mut seed = 0x6e4d_2f91_u32;
        for _ in 0..256 {
            let input = core::array::from_fn(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                f32::from(u16::try_from(seed >> 16).unwrap()) / f32::from(u16::MAX) * 2.0 - 1.0
            });
            shifted.copy_within(..960, 64);
            matrix_test(&input, &mut shifted[..64]);
            head = (head + 15) & 15;
            matrix_test(&input, &mut ring[head * 64..head * 64 + 64]);
            let mut expected = [0.0; 32];
            let mut actual = [0.0; 32];
            window_shift(&shifted, &mut expected);
            window_ring(&ring, head, &mut actual);
            for (expected, actual) in expected.iter().zip(actual) {
                assert_eq!(expected.to_bits(), actual.to_bits());
            }
            for (index, &value) in shifted.iter().enumerate() {
                assert_eq!(value.to_bits(), ring[(head * 64 + index) & 1023].to_bits());
            }
        }
    }
}
