//! Scalar transform from ETSI TS 102 366 V1.4.1, 6.9.4.1 and 6.9.4.2.
use crate::numeric::{LONG_COS, LONG_SIN, ROOT_COS, ROOT_SIN, SHORT_COS, SHORT_SIN, WINDOW};

// Direct complex inverse transform is the reference kernel. An FFT can replace
// this kernel later without changing window, sample order, or overlap state.
fn inverse(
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

pub(crate) fn transform(
    coeff: &[f64; 256],
    short: bool,
    delay: &mut [f64; 256],
    output: &mut [f32; 256],
) {
    let mut re = [0.0; 128];
    let mut im = [0.0; 128];
    let mut time = [0.0; 512];
    if short {
        let mut re2 = [0.0; 128];
        let mut im2 = [0.0; 128];
        inverse(coeff, 2, 0, &mut re, &mut im);
        inverse(coeff, 2, 1, &mut re2, &mut im2);
        for n in 0..64 {
            time[2 * n] = -im[n] * WINDOW[2 * n];
            time[2 * n + 1] = re[63 - n] * WINDOW[2 * n + 1];
            time[128 + 2 * n] = -re[n] * WINDOW[128 + 2 * n];
            time[129 + 2 * n] = im[63 - n] * WINDOW[129 + 2 * n];
            time[256 + 2 * n] = -re2[n] * WINDOW[255 - 2 * n];
            time[257 + 2 * n] = im2[63 - n] * WINDOW[254 - 2 * n];
            time[384 + 2 * n] = im2[n] * WINDOW[127 - 2 * n];
            time[385 + 2 * n] = -re2[63 - n] * WINDOW[126 - 2 * n];
        }
    } else {
        inverse(coeff, 1, 0, &mut re, &mut im);
        for n in 0..64 {
            time[2 * n] = -im[64 + n] * WINDOW[2 * n];
            time[2 * n + 1] = re[63 - n] * WINDOW[2 * n + 1];
            time[128 + 2 * n] = -re[n] * WINDOW[128 + 2 * n];
            time[129 + 2 * n] = im[127 - n] * WINDOW[129 + 2 * n];
            time[256 + 2 * n] = -re[64 + n] * WINDOW[255 - 2 * n];
            time[257 + 2 * n] = im[63 - n] * WINDOW[254 - 2 * n];
            time[384 + 2 * n] = im[n] * WINDOW[127 - 2 * n];
            time[385 + 2 * n] = -re[127 - n] * WINDOW[126 - 2 * n];
        }
    }
    for n in 0..256 {
        // Output is bounded floating-point PCM. The overlap remains unclipped.
        #[allow(clippy::cast_possible_truncation)]
        {
            output[n] = (2.0 * (time[n] + delay[n])).clamp(-1.0, 1.0) as f32;
        }
        delay[n] = time[256 + n];
    }
}
