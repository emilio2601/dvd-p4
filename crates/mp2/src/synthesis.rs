//! Scalar f32 synthesis from ISO/IEC 11172-3:1993, 2.4.3.3.5, Figure A.2.
use crate::numeric::{MATRIX, WINDOW};

// Keep the matrix and window stages separate for later DSP kernels.
fn matrix(input: &[f32; 32], output: &mut [f32]) {
    for (sample, row) in output.iter_mut().zip(MATRIX.iter()) {
        *sample = input
            .iter()
            .zip(row)
            .map(|(x, coefficient)| x * coefficient)
            .sum();
    }
}

pub(crate) fn synthesize(input: &[f32; 32], history: &mut [f32; 1024], output: &mut [f32; 32]) {
    history.copy_within(..960, 64);
    matrix(input, &mut history[..64]);
    // Fuse construction of U, multiplication by D, and the 16-term sum.
    for (sample, destination) in output.iter_mut().enumerate() {
        let mut sum = 0.0;
        for phase in 0..8 {
            sum += history[128 * phase + sample] * WINDOW[64 * phase + sample];
            sum += history[128 * phase + 96 + sample] * WINDOW[64 * phase + 32 + sample];
        }
        *destination = sum.clamp(-1.0, 1.0);
    }
}
